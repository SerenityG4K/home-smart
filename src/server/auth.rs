//! Comptes, mots de passe et sessions du serveur.
//!
//! - Mots de passe hachés en **Argon2id** (19 Mio, 2 passes : réglages OWASP), jamais gardés en
//!   clair ; au plus deux calculs à la fois (un essai coûte de la mémoire : pas de saturation).
//! - Sessions : jeton aléatoire de 256 bits remis au client ; le serveur n'en garde que
//!   l'empreinte SHA-256. Inactivité maximale : 30 jours (« se souvenir de moi »), 12 h sinon ;
//!   90 jours au plus dans tous les cas.
//! - Essais en série : au-delà de 5 échecs en 15 min (par adresse, et par compte), chaque essai
//!   attend 2, 4, 8… s ; 20 échecs dans l'heure bloquent l'adresse une heure.
//! - Identifiants par défaut (admin/admin) : signalés à chaque connexion (avertissement permanent
//!   chez le client) et refusés depuis Internet.
//! - Double authentification (codes à 6 chiffres, `totp`) : demandée à chaque connexion par mot
//!   de passe des comptes qui l'ont activée (pas à la reprise par jeton). Un compte qui ne l'a pas
//!   activée est refusé depuis Internet, comme admin/admin.
//!
//! Comptes et sessions vivent dans `accounts.json`, chiffré au repos par `protect` (clé du
//! service sous Linux, DPAPI sous Windows).

use super::connlog::{ConnEvent, ConnLog, ConnRecord};
use super::push;
use super::totp;
pub use crate::server_types::SessionView;
use crate::api::{Perm, DEFAULT_PASSWORD, DEFAULT_USER};
use anyhow::{anyhow, bail, Context, Result};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64URL, Engine};
use chrono::{DateTime, Duration as Span, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WHAT: &str = "accounts";
const IDLE_REMEMBER: i64 = 30 * 24 * 3600;
const IDLE_SHORT: i64 = 12 * 3600;
pub(super) const ABSOLUTE: i64 = 90 * 24 * 3600;
/// Sessions gardées par compte (les plus anciennes partent).
const MAX_SESSIONS: usize = 50;
const MIN_PASSWORD: usize = 10;
/// `last_seen` écrit sur le disque au plus toutes les 5 min.
const TOUCH_SAVE: Duration = Duration::from_secs(300);

/// Un compte.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Account {
    pub name: String,
    /// Empreinte Argon2id au format PHC.
    pub hash: String,
    pub perms: Vec<Perm>,
    /// Encore les identifiants par défaut (admin/admin).
    #[serde(default)]
    pub default_credentials: bool,
    pub created: DateTime<Utc>,
    #[serde(default)]
    pub changed: Option<DateTime<Utc>>,
    /// Double authentification, si elle est activée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfa: Option<Mfa>,
}

/// Double authentification d'un compte.
#[derive(Serialize, Deserialize, Clone)]
pub struct Mfa {
    /// Secret TOTP, en base32.
    secret: String,
    /// Dernier pas de 30 s accepté : ce code et les plus anciens ne servent plus.
    #[serde(default)]
    last_step: u64,
    /// Empreintes des codes de secours encore valables.
    #[serde(default)]
    recovery: Vec<String>,
    enabled: DateTime<Utc>,
}

impl std::fmt::Debug for Mfa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mfa").field("secret", &"••••").field("recovery_left", &self.recovery.len()).field("enabled", &self.enabled).finish()
    }
}

/// État de la double authentification d'un compte, pour les pages.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct MfaStatus {
    pub enabled: bool,
    /// Codes de secours encore valables.
    pub recovery_left: usize,
    pub since: Option<DateTime<Utc>>,
}

/// Activation en cours : secret montré dans le QR code, pas encore confirmé par un code.
struct Pending {
    user: String,
    secret: String,
    at: Instant,
}

/// Quel second facteur a servi.
enum Factor {
    Code,
    /// Code de secours ; il en reste tant.
    Recovery(usize),
}

/// Une session ouverte.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Session {
    /// SHA-256 du jeton, en hexadécimal.
    hash: String,
    user: String,
    client: String,
    ip: String,
    created: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    remember: bool,
    #[serde(default)]
    web: bool,
}

impl Session {
    fn short(&self) -> String {
        self.hash[..8].to_string()
    }

    fn expired(&self, now: DateTime<Utc>) -> bool {
        let idle = if self.remember { IDLE_REMEMBER } else { IDLE_SHORT };
        now - self.last_seen > Span::seconds(idle) || now - self.created > Span::seconds(ABSOLUTE)
    }
}


#[derive(Serialize, Deserialize, Default)]
struct Store {
    accounts: Vec<Account>,
    #[serde(default)]
    sessions: Vec<Session>,
    /// Appareils prévenus app fermée.
    #[serde(default)]
    push: push::Book,
}

/// Pourquoi les alertes d'une session courte s'arrêtent.
const EXPIRED: &str = "session expirée (« rester connecté » était décoché)";

impl Store {
    /// Une session courte, sur un appareil prêté, emporte ses alertes en expirant ; celles d'un appareil
    /// où l'on reste connecté continuent (elles ne doivent pas s'arrêter sans prévenir personne). Rend
    /// les appareils qui ne seront plus prévenus. À appeler avant d'oublier les sessions expirées.
    fn end_short(&mut self, now: DateTime<Utc>) -> Vec<String> {
        let Store { sessions, push, .. } = self;
        push.drop_where(|x| sessions.iter().any(|s| s.hash == x.session && !s.remember && s.expired(now)))
    }

    /// Trop de sessions pour ce compte : les expirées d'abord, puis celle qui n'a pas servi depuis le plus
    /// longtemps (un téléphone utilisé chaque jour n'est pas mis dehors par la page d'administration,
    /// ouverte cinquante fois). Rend les appareils qui ne seront plus prévenus.
    fn evict(&mut self, user: &str, now: DateTime<Utc>) -> Vec<String> {
        let count = |s: &Store| s.sessions.iter().filter(|x| x.user == user).count();
        if count(self) <= MAX_SESSIONS {
            return Vec::new();
        }
        let mut ended = self.end_short(now);
        self.sessions.retain(|x| !x.expired(now));
        while count(self) > MAX_SESSIONS {
            let Some(i) = (0..self.sessions.len()).filter(|i| self.sessions[*i].user == user).min_by_key(|i| self.sessions[*i].last_seen) else { break };
            let gone = self.sessions.remove(i);
            ended.extend(self.push.drop_where(|x| x.session == gone.hash));
        }
        ended
    }
}

/// Client inconnu : son proxy ne le nomme pas (`http::client_of`). Ce n'est pas une adresse de la
/// maison, et ses essais ratés ne bloquent personne d'autre.
pub const UNKNOWN: IpAddr = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);

/// D'où vient une demande.
#[derive(Clone, Debug)]
pub struct Origin {
    /// Adresse réelle du client (`UNKNOWN` si son proxy ne la donne pas).
    pub ip: IpAddr,
    /// Proxy de confiance par lequel il est passé.
    pub via: Option<IpAddr>,
    /// Nom du client (« HomeSmart (Bureau) ») ou du navigateur.
    pub client: String,
    /// Réseau de la maison (`lan::is_home`) : sinon, Internet. Seule la maison accepte admin/admin
    /// et les comptes sans double authentification.
    pub home: bool,
}

impl Origin {
    pub fn local(client: &str) -> Origin {
        Origin { ip: IpAddr::from([127, 0, 0, 1]), via: None, client: client.to_string(), home: true }
    }

    pub fn known(&self) -> bool {
        self.ip != UNKNOWN
    }

    /// L'adresse, pour une phrase.
    pub fn place(&self) -> String {
        if self.known() {
            self.ip.to_string()
        } else {
            "une adresse inconnue".into()
        }
    }

    fn record(&self, ev: ConnEvent) -> ConnRecord {
        ConnRecord::new(ev, self.ip).client(&self.client).via(self.via)
    }
}

/// Session acceptée.
#[derive(Clone, Debug)]
pub struct Granted {
    pub user: String,
    pub perms: Vec<Perm>,
    pub default_credentials: bool,
    /// Double authentification activée sur le compte.
    pub mfa: bool,
    /// Jeton (seulement à la connexion par mot de passe).
    pub token: String,
    /// Empreinte du jeton : identifie la session côté serveur.
    pub session_hash: String,
}

impl Granted {
    /// Utilisable depuis Internet ? Même règle partout (connexion, reprise, page web, canal en
    /// cours) : double authentification activée, et jamais les identifiants par défaut.
    pub fn allowed_outside(&self) -> bool {
        self.mfa && !self.default_credentials
    }

    pub fn short(&self) -> String {
        self.session_hash[..8.min(self.session_hash.len())].to_string()
    }

    pub fn can(&self, p: Perm) -> bool {
        self.perms.contains(&p)
    }
}

/// Refus, avec le délai avant le prochain essai s'il y en a un.
#[derive(Clone, Debug, PartialEq)]
pub struct Denied {
    pub reason: String,
    pub retry_after: Option<Duration>,
    /// Mot de passe juste : il manque le code de double authentification (ou il est faux).
    pub need_code: bool,
}

impl Denied {
    pub(super) fn new(reason: impl Into<String>) -> Denied {
        Denied { reason: reason.into(), retry_after: None, need_code: false }
    }

    fn code(reason: impl Into<String>) -> Denied {
        Denied { reason: reason.into(), retry_after: None, need_code: true }
    }
}

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

pub struct Auth {
    path: PathBuf,
    store: Mutex<Store>,
    /// Ordre des écritures de `path` : un ancien mot de passe ne revient pas après un changement.
    saves: crate::protect::SaveOrder,
    throttle: Mutex<Throttle>,
    hashing: tokio::sync::Semaphore,
    log: std::sync::Arc<ConnLog>,
    last_touch_save: Mutex<Instant>,
    /// Message pour le journal habituel du hub (essais en série, blocages, mot de passe changé).
    alert: Box<dyn Fn(crate::journal::Level, String) + Send + Sync>,
    /// Réglages d'Argon2 (allégés dans les essais).
    params: Params,
    /// Activations de la double authentification en cours, par session.
    pending_mfa: Mutex<HashMap<String, Pending>>,
    /// Sessions fermées ou droits changés : les canaux ouverts se revérifient tout de suite.
    changes: tokio::sync::watch::Sender<()>,
    /// Dernière alerte de chaque sorte qu'un inconnu peut provoquer (`alert_sparing`).
    alerted: Mutex<HashMap<&'static str, Instant>>,
}

/// Entre deux alertes de même sorte provoquées par des inconnus.
const SPARING: Duration = Duration::from_secs(15 * 60);

/// Une activation non confirmée est oubliée au bout de 15 min.
const PENDING_FOR: Duration = Duration::from_secs(15 * 60);

/// Mot de passe faux (depuis la maison).
const WRONG: &str = "identifiant ou mot de passe incorrect";
/// Tout refus depuis Internet : mot de passe faux, compte inconnu, admin/admin ou compte sans
/// double authentification (rien ne permet de les distinguer).
pub const REFUSED_OUTSIDE: &str = "identifiant ou mot de passe incorrect (depuis Internet, seuls les comptes protégés par la double authentification sont acceptés ; admin/admin jamais)";

fn unix_now() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

/// Réglages OWASP d'Argon2id : 19 Mio, 2 passes, 1 fil.
fn owasp() -> Params {
    Params::new(19 * 1024, 2, 1, None).expect("réglages Argon2")
}

fn hasher(params: &Params) -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone())
}

fn hash_password(params: &Params, password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    Ok(hasher(params).hash_password(password.as_bytes(), &salt).map_err(|e| anyhow!("Argon2 : {e}"))?.to_string())
}

fn verify_password(params: &Params, hash: &str, password: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(h) => hasher(params).verify_password(password.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn new_token() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    B64URL.encode(b)
}

/// Adresse privée (réseau local ou machine). Nécessaire pour être « à la maison », mais pas
/// suffisante : voir `lan::is_home` (la box, un proxy non déclaré).
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Qui compter pour une adresse : un abonné IPv6 en a un /64 entier, qui vaut une seule adresse.
pub fn subscriber(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() && !is_local(ip) => {
            let s = v6.segments();
            IpAddr::from([s[0], s[1], s[2], s[3], 0, 0, 0, 0])
        }
        _ => ip,
    }
}

/// Nom de compte : 1 à 32 caractères simples.
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.chars().count()) && name.chars().all(|c| c.is_alphanumeric() || "._-@".contains(c))
}

/// Règles d'un nouveau mot de passe (`None` : accepté).
pub fn password_problem(name: &str, password: &str) -> Option<String> {
    if password.chars().count() < MIN_PASSWORD {
        return Some(format!("au moins {MIN_PASSWORD} caractères"));
    }
    if password.eq_ignore_ascii_case(name) || password.eq_ignore_ascii_case(DEFAULT_PASSWORD) {
        return Some("trop facile à deviner (identique à l'identifiant ou à « admin »)".into());
    }
    if password.chars().all(|c| c == password.chars().next().unwrap_or(' ')) {
        return Some("un seul caractère répété".into());
    }
    None
}

impl Auth {
    /// Ouvre le fichier des comptes ; le crée avec admin/admin s'il n'existe pas. Un fichier
    /// illisible (abîmé, ou chiffré sur une autre machine) est une erreur : jamais écrasé.
    pub fn open(path: PathBuf, log: std::sync::Arc<ConnLog>, alert: Box<dyn Fn(crate::journal::Level, String) + Send + Sync>) -> Result<Auth> {
        Self::open_with(path, log, alert, owasp())
    }

    fn open_with(path: PathBuf, log: std::sync::Arc<ConnLog>, alert: Box<dyn Fn(crate::journal::Level, String) + Send + Sync>, params: Params) -> Result<Auth> {
        let store = match crate::protect::read_file(&path, WHAT)? {
            // Avec la clé du service, le serveur n'écrit jamais ses comptes en clair : un fichier en
            // clair a été posé par quelqu'un d'autre (il pourrait y avoir mis son propre compte).
            Some((_, crate::protect::Stored::Clear)) if crate::protect::service_key::get()?.is_some() => bail!(
                "{} est en clair alors que la clé du service existe : il n'a pas été écrit par ce serveur. Vérifie d'où il vient ; pour repartir de admin / admin : sudo homesmart-admin reset-admin",
                path.display()
            ),
            Some((bytes, _)) => serde_json::from_slice::<Store>(&bytes).context("comptes du serveur illisibles")?,
            None => Store::default(),
        };
        let auth = Auth {
            path,
            store: Mutex::new(store),
            saves: Default::default(),
            throttle: Mutex::default(),
            hashing: tokio::sync::Semaphore::new(2),
            log,
            last_touch_save: Mutex::new(Instant::now()),
            alert,
            params,
            pending_mfa: Mutex::default(),
            changes: tokio::sync::watch::Sender::new(()),
            alerted: Mutex::default(),
        };
        let (created, ended) = {
            let mut s = auth.store.lock().unwrap();
            let now = Utc::now();
            let ended = s.end_short(now);
            s.sessions.retain(|x| !x.expired(now));
            if s.accounts.is_empty() {
                s.accounts.push(Account {
                    name: DEFAULT_USER.into(),
                    hash: hash_password(&auth.params, DEFAULT_PASSWORD)?,
                    perms: Perm::ALL.to_vec(),
                    default_credentials: true,
                    created: now,
                    changed: None,
                    mfa: None,
                });
                (true, ended)
            } else {
                (false, ended)
            }
        };
        auth.save()?;
        auth.alerts_stopped(&ended, EXPIRED);
        if created {
            (auth.alert)(crate::journal::Level::Warning, "Compte administrateur créé avec les identifiants par défaut admin / admin : change-les".into());
        }
        Ok(auth)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn save(&self) -> Result<()> {
        let (bytes, ticket) = {
            let store = self.store.lock().unwrap();
            (serde_json::to_vec(&*store)?, self.saves.ticket())
        };
        match self.saves.write(ticket, || crate::protect::write_file(&self.path, WHAT, &bytes))? {
            None | Some(crate::protect::Stored::Sealed(_)) => {}
            _ => tracing::warn!("comptes du serveur écrits SANS chiffrement : aucune clé du service ni trousseau sur ce système"),
        }
        Ok(())
    }

    /// Appareils prévenus app fermée (`push`), lus ou changés ; à enregistrer ensuite.
    pub(super) fn push<R>(&self, f: impl FnOnce(&mut push::Book) -> R) -> R {
        f(&mut self.store.lock().unwrap().push)
    }

    /// Comme `push`, au nom d'une session, avec le compte qu'elle a maintenant. Vérifiée sous le même
    /// verrou : révoquée ou expirée, elle n'abonne plus aucun appareil, même par un canal encore ouvert.
    pub(super) fn push_as<R>(&self, session_hash: &str, f: impl FnOnce(&mut push::Book, &str) -> R) -> Result<R> {
        let mut s = self.store.lock().unwrap();
        let now = Utc::now();
        let user = s.sessions.iter().find(|x| x.hash == session_hash && !x.expired(now)).map(|x| x.user.clone()).context("session fermée : reconnecte-toi")?;
        Ok(f(&mut s.push, &user))
    }

    /// Ceux à prévenir : leur compte existe et a le droit de voir la maison.
    pub(super) fn push_targets(&self) -> Vec<push::Sub> {
        let (targets, ended) = {
            let mut s = self.store.lock().unwrap();
            let ended = s.end_short(Utc::now());
            (s.push.subs.iter().filter(|x| s.accounts.iter().any(|a| a.name == x.user && a.perms.contains(&Perm::View))).cloned().collect(), ended)
        };
        if !ended.is_empty() {
            if let Err(e) = self.save() {
                tracing::error!("comptes du serveur : {e:#}");
            }
            self.alerts_stopped(&ended, EXPIRED);
        }
        targets
    }

    /// Prévient quand des sessions se ferment ou que des droits changent.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Alerte que des inconnus peuvent provoquer à volonté : une par quart d'heure et par sorte, les
    /// autres restent au journal en simples lignes. Sinon, une attaque noierait une vraie urgence.
    fn alert_sparing(&self, kind: &'static str, level: crate::journal::Level, msg: String) {
        let now = Instant::now();
        let first = {
            let mut last = self.alerted.lock().unwrap();
            let first = last.get(kind).is_none_or(|t| now.duration_since(*t) >= SPARING);
            if first {
                last.insert(kind, now);
            }
            first
        };
        if first {
            (self.alert)(level, format!("{msg} (les suivantes du quart d'heure : au journal seulement)"));
        } else {
            (self.alert)(crate::journal::Level::Info, msg);
        }
    }

    /// Les identifiants par défaut sont-ils encore en service ?
    pub fn default_credentials(&self) -> bool {
        self.store.lock().unwrap().accounts.iter().any(|a| a.default_credentials)
    }

    /// Connexion par mot de passe, et code de double authentification si le compte l'a activée
    /// (`code` absent : refus avec `need_code`, le client le demande puis recommence).
    pub async fn login(&self, user: &str, password: &str, code: Option<&str>, from: &Origin, remember: bool, web: bool) -> std::result::Result<Granted, Denied> {
        let user = user.trim();
        // Avant tout (même le freinage, qui garde le nom) : rien de démesuré n'est retenu.
        if password.len() > 1024 || user.len() > 64 {
            return Err(Denied::new("identifiant ou mot de passe trop long"));
        }
        let rec = |ev: ConnEvent| from.record(ev).user(user);
        let account = self.store.lock().unwrap().accounts.iter().find(|a| a.name.eq_ignore_ascii_case(user)).cloned();
        // Depuis Internet, un seul message pour tout refus : il ne dit ni si le mot de passe était
        // juste, ni si le compte existe, ni s'il a la double authentification.
        let wrong = if from.home { WRONG } else { REFUSED_OUTSIDE };
        // L'essai est compté dès maintenant, dans le même verrou que la vérification : des essais
        // lancés en parallèle ne passent pas tous avant que le premier échec soit noté.
        let (newly_blocked, locked_outside) = {
            let mut t = self.throttle.lock().unwrap();
            // Compte bloqué après des codes faux en série : refusé quel que soit le mot de passe (la
            // réponse ne dépend donc pas de lui). À la maison, le titulaire apprend pourquoi ;
            // depuis Internet, la réponse et sa durée sont celles d'un mot de passe faux (le blocage
            // ne trahit pas que le compte existe). Le journal, lui, dit la vérité.
            let locked = account.as_ref().and_then(|a| t.mfa_locked(&a.name, Instant::now()));
            if let Some(left) = locked {
                let reason = format!("trop de codes de double authentification faux sur ce compte : bloqué encore {} min", left.as_secs().div_ceil(60).max(1));
                self.log.record(rec(ConnEvent::Blocked).detail(reason.clone()));
                if from.home {
                    return Err(Denied { reason, retry_after: Some(left), need_code: false });
                }
            }
            match t.attempt(from.ip, user, account.is_some(), Instant::now()) {
                Ok(b) => (b, locked.is_some()),
                Err(d) => {
                    let ev = if d.reason.contains("bloquée") { ConnEvent::Blocked } else { ConnEvent::Throttled };
                    self.log.record(rec(ev).detail(d.reason.clone()));
                    return Err(d);
                }
            }
        };
        // Compte inconnu : on vérifie quand même un mot de passe (même durée de réponse).
        let hash = account.as_ref().map(|a| a.hash.clone()).unwrap_or_else(|| DUMMY.get_or_init(|| hash_password(&self.params, "inconnu-inconnu").unwrap_or_default()).clone());
        let ok = {
            let _slot = self.hashing.acquire().await.map_err(|_| Denied::new("serveur en cours d'arrêt"))?;
            let (params, hash, password) = (self.params.clone(), hash.clone(), password.to_string());
            tokio::task::spawn_blocking(move || verify_password(&params, &hash, &password)).await.unwrap_or(false)
        };
        if locked_outside {
            return Err(Denied::new(REFUSED_OUTSIDE));
        }
        let Some(account) = account.filter(|_| ok) else {
            // Échec déjà compté par `attempt`.
            self.log.record(rec(ConnEvent::LoginFailed).detail("identifiant ou mot de passe incorrect"));
            if newly_blocked {
                self.log.record(rec(ConnEvent::Blocked).detail("20 échecs dans l'heure : adresse bloquée 1 h"));
                self.alert_sparing("bloquée", crate::journal::Level::Critical, format!("Connexions refusées en série depuis {} : adresse bloquée 1 h", from.place()));
            }
            return Err(Denied::new(wrong));
        };
        // Mot de passe juste, mais refusé depuis Internet : même réponse qu'un mot de passe faux
        // (le journal, lui, dit la vérité).
        if account.default_credentials && !from.home {
            self.log.record(rec(ConnEvent::DefaultRefused).detail("identifiants par défaut depuis Internet"));
            self.alert_sparing("admin/admin", crate::journal::Level::Warning, format!("Connexion avec admin/admin refusée depuis Internet ({}) : change les identifiants par défaut", from.place()));
            return Err(Denied::new(REFUSED_OUTSIDE));
        }
        if account.mfa.is_none() && !from.home {
            self.log.record(rec(ConnEvent::MfaRequired).detail("compte sans double authentification, depuis Internet"));
            (self.alert)(crate::journal::Level::Warning, format!("Connexion de « {} » refusée depuis Internet ({}) : mot de passe juste, mais ce compte n'a pas activé la double authentification", account.name, from.place()));
            return Err(Denied::new(REFUSED_OUTSIDE));
        }
        if account.mfa.is_some() {
            let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
                return Err(Denied::code("code de double authentification requis"));
            };
            match self.second_factor(&account.name, code) {
                Some(Factor::Code) => {}
                Some(Factor::Recovery(left)) => {
                    self.log.record(rec(ConnEvent::MfaRecovery).detail(format!("{left} code(s) de secours restant(s)")));
                    (self.alert)(crate::journal::Level::Warning, format!("Code de secours utilisé pour « {} » depuis {} ; il en reste {left}", account.name, from.place()));
                }
                None => {
                    // Le mot de passe était juste : s'il ne vient pas du titulaire, il a fuité.
                    let (count, locked) = self.throttle.lock().unwrap().mfa_failed(&account.name, Instant::now());
                    self.log.record(rec(ConnEvent::MfaFailed).detail(format!("code incorrect ({count} en 24 h)")));
                    let level = if from.home { crate::journal::Level::Warning } else { crate::journal::Level::Critical };
                    (self.alert)(level, format!("Mot de passe de « {} » juste mais code de double authentification faux, depuis {} : si ce n'est pas toi, change ce mot de passe", account.name, from.place()));
                    if let Some(lock) = locked {
                        let mins = lock.as_secs() / 60;
                        self.log.record(rec(ConnEvent::Blocked).detail(format!("{count} codes faux en 24 h : compte bloqué {mins} min")));
                        (self.alert)(crate::journal::Level::Critical, format!("Compte « {} » bloqué {mins} min après {count} codes de double authentification faux en 24 h : son mot de passe est connu de quelqu'un, change-le", account.name));
                    }
                    if newly_blocked {
                        self.log.record(rec(ConnEvent::Blocked).detail("20 échecs dans l'heure : adresse bloquée 1 h"));
                        (self.alert)(crate::journal::Level::Critical, format!("Codes faux en série depuis {} : adresse bloquée 1 h", from.place()));
                    }
                    return Err(Denied::code("code incorrect (ou déjà utilisé) : vérifie que l'heure du téléphone est juste"));
                }
            }
        }
        {
            let mut t = self.throttle.lock().unwrap();
            t.success(from.ip, &account.name);
            t.mfa_ok(&account.name);
        }
        let token = new_token();
        let hash = token_hash(&token);
        let now = Utc::now();
        let evicted = {
            let mut s = self.store.lock().unwrap();
            s.sessions.push(Session { hash: hash.clone(), user: account.name.clone(), client: from.client.clone(), ip: from.place(), created: now, last_seen: now, remember, web });
            s.evict(&account.name, now)
        };
        if !evicted.is_empty() {
            self.changes.send_replace(());
        }
        if let Err(e) = self.save() {
            tracing::error!("comptes du serveur : {e:#}");
        }
        self.alerts_stopped(&evicted, "session expirée, ou fermée parce qu'il y en a trop d'ouvertes");
        let g = Granted { user: account.name.clone(), perms: account.perms.clone(), default_credentials: account.default_credentials, mfa: account.mfa.is_some(), token, session_hash: hash };
        self.log.record(from.record(ConnEvent::LoginOk).user(&g.user).session(&g.short()).detail(if web { "page web" } else if remember { "se souvenir" } else { "" }));
        Ok(g)
    }

    /// Reprise d'une session par son jeton.
    pub fn resume(&self, token: &str, from: &Origin) -> std::result::Result<Granted, Denied> {
        if let Err(d) = self.throttle.lock().unwrap().check(from.ip, "", Instant::now()) {
            self.log.record(from.record(ConnEvent::Blocked).detail(d.reason.clone()));
            return Err(d);
        }
        let hash = token_hash(token);
        let now = Utc::now();
        let mut ended = Vec::new();
        let found = {
            let mut s = self.store.lock().unwrap();
            // Le jeton de la page d'administration ne sert qu'à elle (`by_token`).
            let pos = s.sessions.iter().position(|x| x.hash == hash && !x.web);
            match pos {
                Some(i) if s.sessions[i].expired(now) => {
                    ended = s.end_short(now);
                    let gone = s.sessions.remove(i);
                    let short = gone.short();
                    Err((ConnEvent::SessionExpired, gone.user, short))
                }
                Some(i) => {
                    let sess = &mut s.sessions[i];
                    sess.last_seen = now;
                    sess.ip = from.place();
                    sess.client = from.client.clone();
                    let user = sess.user.clone();
                    match s.accounts.iter().find(|a| a.name == user) {
                        // Comme à la connexion par mot de passe : sans double authentification, ou
                        // avec admin/admin, pas depuis Internet (une session ouverte à la maison ne
                        // sert pas dehors).
                        Some(a) if (a.mfa.is_none() || a.default_credentials) && !from.home => Err((ConnEvent::MfaRequired, user, hash[..8].to_string())),
                        Some(a) => Ok(Granted { user, perms: a.perms.clone(), default_credentials: a.default_credentials, mfa: a.mfa.is_some(), token: String::new(), session_hash: hash.clone() }),
                        None => Err((ConnEvent::TokenRefused, user, String::new())),
                    }
                }
                None => Err((ConnEvent::TokenRefused, String::new(), String::new())),
            }
        };
        match found {
            Ok(g) => {
                self.save_touch();
                self.log.record(from.record(ConnEvent::Resumed).user(&g.user).session(&g.short()));
                Ok(g)
            }
            Err((ev, user, short)) => {
                match ev {
                    ConnEvent::SessionExpired => {
                        let _ = self.save();
                        self.alerts_stopped(&ended, EXPIRED);
                    }
                    ConnEvent::MfaRequired => {}
                    _ => {
                        self.throttle.lock().unwrap().fail(from.ip, "", false, Instant::now());
                    }
                }
                self.log.record(from.record(ev).user(&user).session(&short));
                Err(Denied::new(match ev {
                    ConnEvent::SessionExpired => "session expirée : reconnecte-toi",
                    ConnEvent::MfaRequired => "depuis Internet, ce compte doit d'abord activer la double authentification et ne plus être admin/admin (page d'administration, depuis le réseau local)",
                    _ => "session inconnue ou révoquée : reconnecte-toi",
                }))
            }
        }
    }

    /// La session est-elle toujours valable ? (vérifiée régulièrement pendant une connexion)
    pub fn still_valid(&self, session_hash: &str) -> bool {
        let now = Utc::now();
        let mut s = self.store.lock().unwrap();
        match s.sessions.iter_mut().find(|x| x.hash == session_hash) {
            Some(x) if !x.expired(now) => {
                x.last_seen = now;
                drop(s);
                self.save_touch();
                true
            }
            _ => false,
        }
    }

    /// Session tenue par un cookie, sans rien noter : chaque requête passe ici. `web` : celle de la page
    /// d'administration ; sinon celle de l'app. Le jeton de l'une n'ouvre pas l'autre.
    pub fn by_token(&self, token: &str, web: bool) -> Option<Granted> {
        let hash = token_hash(token);
        if !self.store.lock().unwrap().sessions.iter().any(|x| x.hash == hash && x.web == web) || !self.still_valid(&hash) {
            return None;
        }
        self.refresh(&hash)
    }

    /// Droits et avertissement à jour d'une session (après un changement d'identifiants).
    pub fn refresh(&self, session_hash: &str) -> Option<Granted> {
        let s = self.store.lock().unwrap();
        let sess = s.sessions.iter().find(|x| x.hash == session_hash)?;
        let a = s.accounts.iter().find(|a| a.name == sess.user)?;
        Some(Granted { user: a.name.clone(), perms: a.perms.clone(), default_credentials: a.default_credentials, mfa: a.mfa.is_some(), token: String::new(), session_hash: session_hash.to_string() })
    }

    fn save_touch(&self) {
        let mut last = self.last_touch_save.lock().unwrap();
        if last.elapsed() >= TOUCH_SAVE {
            *last = Instant::now();
            drop(last);
            if let Err(e) = self.save() {
                tracing::error!("comptes du serveur : {e:#}");
            }
        }
    }

    pub fn logout(&self, session_hash: &str, from: &Origin) {
        let gone = {
            let mut s = self.store.lock().unwrap();
            let pos = s.sessions.iter().position(|x| x.hash == session_hash);
            pos.map(|i| (s.sessions.remove(i), s.push.drop_where(|x| x.session == session_hash)))
        };
        if let Some((g, alerts)) = gone {
            self.changes.send_replace(());
            let _ = self.save();
            self.log.record(from.record(ConnEvent::Logout).user(&g.user).session(&g.short()));
            self.alerts_stopped(&alerts, "session fermée");
        }
    }

    /// Appareils qui ne seront plus prévenus, avec leur session.
    fn alerts_stopped(&self, devices: &[String], why: &str) {
        for d in devices {
            (self.alert)(crate::journal::Level::Info, format!("Alertes arrêtées sur « {d} » : {why}"));
        }
    }

    /// Sessions d'un compte.
    pub fn sessions(&self, user: &str, current: &str) -> Vec<SessionView> {
        let now = Utc::now();
        let mut v: Vec<SessionView> = self
            .store
            .lock()
            .unwrap()
            .sessions
            .iter()
            .filter(|x| x.user == user && !x.expired(now))
            .map(|x| SessionView { id: x.short(), user: x.user.clone(), client: x.client.clone(), ip: x.ip.clone(), created: x.created, last_seen: x.last_seen, remember: x.remember, web: x.web, current: x.hash == current })
            .collect();
        v.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
        v
    }

    /// Révoque une session du compte (par son identifiant abrégé).
    pub fn revoke(&self, user: &str, id: &str, from: &Origin) -> Result<()> {
        let gone = {
            let mut s = self.store.lock().unwrap();
            let pos = s.sessions.iter().position(|x| x.user == user && x.short() == id).ok_or_else(|| anyhow!("session introuvable"))?;
            let gone = s.sessions.remove(pos);
            let alerts = s.push.drop_where(|x| x.session == gone.hash);
            (gone, alerts)
        };
        let (gone, alerts) = gone;
        self.changes.send_replace(());
        self.save()?;
        self.log.record(from.record(ConnEvent::SessionRevoked).user(user).session(&gone.short()).detail(format!("{} depuis {}", gone.client, gone.ip)));
        self.alerts_stopped(&alerts, "session révoquée");
        Ok(())
    }

    /// Change l'identifiant et/ou le mot de passe. Vérifie l'ancien mot de passe ; ferme toutes
    /// les autres sessions du compte.
    pub async fn change_credentials(&self, user: &str, current: &str, new_name: &str, new_password: &str, keep: &str, from: &Origin) -> Result<String> {
        let new_name = new_name.trim();
        if !valid_name(new_name) {
            bail!("identifiant invalide : 1 à 32 lettres, chiffres ou « . _ - @ »");
        }
        if let Some(p) = password_problem(new_name, new_password) {
            bail!("mot de passe refusé : {p}");
        }
        let account = self.store.lock().unwrap().accounts.iter().find(|a| a.name == user).cloned().ok_or_else(|| anyhow!("compte introuvable"))?;
        // Même freinage qu'à la connexion : une session volée ne sert pas à deviner le mot de passe.
        let newly_blocked = match self.throttle.lock().unwrap().attempt(from.ip, user, true, Instant::now()) {
            Ok(b) => b,
            Err(d) => {
                self.log.record(from.record(ConnEvent::Throttled).user(user).detail(format!("changement d'identifiants : {}", d.reason)));
                bail!("{}", d.reason);
            }
        };
        let (params, hash, cur, newp) = (self.params.clone(), account.hash.clone(), current.to_string(), new_password.to_string());
        let new_hash = {
            let _slot = self.hashing.acquire().await?;
            tokio::task::spawn_blocking(move || -> Result<Option<String>> {
                if !verify_password(&params, &hash, &cur) {
                    return Ok(None);
                }
                hash_password(&params, &newp).map(Some)
            })
            .await??
        };
        let Some(new_hash) = new_hash else {
            // Échec déjà compté par `attempt`.
            self.log.record(from.record(ConnEvent::LoginFailed).user(user).detail("mot de passe actuel incorrect (changement d'identifiants)"));
            if newly_blocked {
                self.log.record(from.record(ConnEvent::Blocked).user(user).detail("20 échecs dans l'heure : adresse bloquée 1 h"));
                (self.alert)(crate::journal::Level::Critical, format!("Mots de passe faux en série depuis {} (session de « {user} ») : adresse bloquée 1 h", from.place()));
            }
            bail!("mot de passe actuel incorrect");
        };
        self.throttle.lock().unwrap().success(from.ip, user);
        let (closed, alerts) = {
            let mut s = self.store.lock().unwrap();
            if !new_name.eq_ignore_ascii_case(user) && s.accounts.iter().any(|a| a.name.eq_ignore_ascii_case(new_name)) {
                bail!("l'identifiant « {new_name} » est déjà pris");
            }
            let a = s.accounts.iter_mut().find(|a| a.name == user).ok_or_else(|| anyhow!("compte introuvable"))?;
            a.name = new_name.to_string();
            a.hash = new_hash;
            a.default_credentials = false;
            a.changed = Some(Utc::now());
            let before = s.sessions.len();
            s.sessions.retain(|x| x.user != user || x.hash == keep);
            for x in s.sessions.iter_mut().filter(|x| x.user == user) {
                x.user = new_name.to_string();
            }
            let alerts = s.push.drop_where(|x| x.user == user && x.session != keep);
            for x in s.push.subs.iter_mut().filter(|x| x.user == user) {
                x.user = new_name.to_string();
            }
            (before - s.sessions.len(), alerts)
        };
        self.changes.send_replace(());
        self.save()?;
        self.alerts_stopped(&alerts, "identifiants changés, reconnecte cet appareil");
        let renamed = if new_name != user { format!(" (identifiant « {user} » devenu « {new_name} »)") } else { String::new() };
        self.log.record(from.record(ConnEvent::PasswordChanged).user(new_name).detail(format!("{closed} autre(s) session(s) fermée(s){renamed}")));
        (self.alert)(crate::journal::Level::Info, format!("Identifiants du compte « {new_name} » changés{renamed} ; {closed} autre(s) session(s) fermée(s)"));
        Ok(new_name.to_string())
    }

    /// Reconfirme l'identité avant un réglage critique (`what` : accès depuis Internet, écoute,
    /// certificat) : mot de passe, et code de double authentification si le compte l'a activée.
    /// Une session laissée ouverte, ou volée, ne suffit pas. Freiné comme une connexion.
    pub async fn confirm(&self, user: &str, password: &str, code: Option<&str>, what: &str, from: &Origin) -> Result<()> {
        let account = self.store.lock().unwrap().accounts.iter().find(|a| a.name == user).cloned().ok_or_else(|| anyhow!("compte introuvable"))?;
        if password.is_empty() {
            bail!("confirme avec ton mot de passe");
        }
        if password.len() > 1024 {
            bail!("mot de passe trop long");
        }
        let code = code.map(str::trim).filter(|c| !c.is_empty());
        if account.mfa.is_some() && code.is_none() {
            bail!("confirme avec ton mot de passe et le code de double authentification");
        }
        let newly_blocked = self.throttle.lock().unwrap().attempt(from.ip, user, true, Instant::now()).map_err(|d| anyhow!("{}", d.reason))?;
        let password_ok = {
            let _slot = self.hashing.acquire().await?;
            let (params, hash, password) = (self.params.clone(), account.hash.clone(), password.to_string());
            tokio::task::spawn_blocking(move || verify_password(&params, &hash, &password)).await.unwrap_or(false)
        };
        // Le code n'est consommé que si le mot de passe est juste.
        let ok = password_ok && (account.mfa.is_none() || code.is_some_and(|c| self.second_factor(user, c).is_some()));
        if !ok {
            let (ev, why) = if password_ok { (ConnEvent::MfaFailed, "code incorrect") } else { (ConnEvent::LoginFailed, "mot de passe incorrect") };
            self.log.record(from.record(ev).user(user).detail(format!("confirmation ({what}) : {why}")));
            if newly_blocked {
                self.log.record(from.record(ConnEvent::Blocked).user(user).detail("20 échecs dans l'heure : adresse bloquée 1 h"));
                (self.alert)(crate::journal::Level::Critical, format!("Confirmations ratées en série depuis {} (session de « {user} ») : adresse bloquée 1 h", from.place()));
            }
            bail!("{} incorrect", if account.mfa.is_some() { "mot de passe ou code" } else { "mot de passe" });
        }
        self.throttle.lock().unwrap().success(from.ip, user);
        Ok(())
    }

    // ---------- Double authentification ----------

    /// Vérifie le second facteur : code de l'application (son pas est retenu : il ne resservira
    /// pas) ou code de secours (effacé aussitôt).
    fn second_factor(&self, user: &str, code: &str) -> Option<Factor> {
        let factor = {
            let mut s = self.store.lock().unwrap();
            let mfa = s.accounts.iter_mut().find(|a| a.name == user)?.mfa.as_mut()?;
            if totp::looks_like_recovery(code) {
                let h = totp::recovery_hash(code);
                let i = mfa.recovery.iter().position(|x| *x == h)?;
                mfa.recovery.remove(i);
                Factor::Recovery(mfa.recovery.len())
            } else {
                mfa.last_step = totp::verify(&mfa.secret, code, unix_now(), mfa.last_step)?;
                Factor::Code
            }
        };
        if let Err(e) = self.save() {
            tracing::error!("comptes du serveur : {e:#}");
        }
        Some(factor)
    }

    pub fn mfa_status(&self, user: &str) -> MfaStatus {
        let s = self.store.lock().unwrap();
        let m = s.accounts.iter().find(|a| a.name == user).and_then(|a| a.mfa.as_ref());
        MfaStatus { enabled: m.is_some(), recovery_left: m.map_or(0, |m| m.recovery.len()), since: m.map(|m| m.enabled) }
    }

    /// Commence l'activation, sur le mot de passe du compte (une session laissée ouverte ne suffit
    /// pas à t'imposer le téléphone de quelqu'un d'autre) : nouveau secret, gardé pour cette session
    /// jusqu'à sa confirmation par un code. Renvoie le secret (base32) et le lien `otpauth://`.
    pub async fn mfa_start(&self, user: &str, password: &str, session_hash: &str, from: &Origin) -> Result<(String, String)> {
        let account = self.store.lock().unwrap().accounts.iter().find(|a| a.name == user).cloned().ok_or_else(|| anyhow!("compte introuvable"))?;
        if account.mfa.is_some() {
            bail!("la double authentification est déjà activée sur ce compte");
        }
        if password.len() > 1024 {
            bail!("mot de passe trop long");
        }
        let newly_blocked = self.throttle.lock().unwrap().attempt(from.ip, user, true, Instant::now()).map_err(|d| anyhow!("{}", d.reason))?;
        let ok = {
            let _slot = self.hashing.acquire().await?;
            let (params, hash, password) = (self.params.clone(), account.hash.clone(), password.to_string());
            tokio::task::spawn_blocking(move || verify_password(&params, &hash, &password)).await.unwrap_or(false)
        };
        if !ok {
            self.log.record(from.record(ConnEvent::LoginFailed).user(user).detail("activation de la double authentification : mot de passe incorrect"));
            if newly_blocked {
                self.log.record(from.record(ConnEvent::Blocked).user(user).detail("20 échecs dans l'heure : adresse bloquée 1 h"));
            }
            bail!("mot de passe incorrect");
        }
        self.throttle.lock().unwrap().success(from.ip, user);
        let secret = totp::new_secret();
        let mut p = self.pending_mfa.lock().unwrap();
        p.retain(|_, x| x.at.elapsed() < PENDING_FOR);
        p.insert(session_hash.to_string(), Pending { user: user.to_string(), secret: secret.clone(), at: Instant::now() });
        Ok((secret.clone(), totp::uri("HomeSmart", user, &secret)))
    }

    /// Confirme l'activation par un premier code ; renvoie les codes de secours, à montrer une
    /// seule fois (le serveur n'en garde que l'empreinte).
    pub fn mfa_confirm(&self, user: &str, session_hash: &str, code: &str, from: &Origin) -> Result<Vec<String>> {
        let secret = match self.pending_mfa.lock().unwrap().get(session_hash) {
            Some(x) if x.user == user && x.at.elapsed() < PENDING_FOR => x.secret.clone(),
            _ => bail!("activation expirée : recommence (nouveau QR code)"),
        };
        let step = totp::verify(&secret, code, unix_now(), 0).ok_or_else(|| anyhow!("code incorrect : vérifie que l'heure du téléphone est juste, puis tape le code affiché"))?;
        let codes = totp::recovery_codes();
        {
            let mut s = self.store.lock().unwrap();
            let a = s.accounts.iter_mut().find(|a| a.name == user).ok_or_else(|| anyhow!("compte introuvable"))?;
            if a.mfa.is_some() {
                bail!("la double authentification est déjà activée sur ce compte");
            }
            a.mfa = Some(Mfa { secret, last_step: step, recovery: codes.iter().map(|c| totp::recovery_hash(c)).collect(), enabled: Utc::now() });
        }
        self.pending_mfa.lock().unwrap().remove(session_hash);
        self.save()?;
        self.log.record(from.record(ConnEvent::MfaEnabled).user(user).detail(format!("{} codes de secours remis", codes.len())));
        (self.alert)(crate::journal::Level::Info, format!("Double authentification activée pour « {user} »"));
        Ok(codes)
    }

    /// Nouveaux codes de secours (les anciens ne valent plus), contre un code de l'application.
    pub fn mfa_new_recovery(&self, user: &str, code: &str, from: &Origin) -> Result<Vec<String>> {
        // Un code de secours tapé ici serait consommé pour rien : refusé avant.
        if totp::looks_like_recovery(code) {
            bail!("tape le code à 6 chiffres affiché par l'application (pas un code de secours)");
        }
        self.throttle.lock().unwrap().attempt(from.ip, user, true, Instant::now()).map_err(|d| anyhow!("{}", d.reason))?;
        if !matches!(self.second_factor(user, code), Some(Factor::Code)) {
            self.log.record(from.record(ConnEvent::MfaFailed).user(user).detail("nouveaux codes de secours : code incorrect"));
            bail!("code incorrect : tape le code affiché par l'application");
        }
        self.throttle.lock().unwrap().success(from.ip, user);
        let codes = totp::recovery_codes();
        {
            let mut s = self.store.lock().unwrap();
            let mfa = s.accounts.iter_mut().find(|a| a.name == user).and_then(|a| a.mfa.as_mut()).ok_or_else(|| anyhow!("double authentification pas activée"))?;
            mfa.recovery = codes.iter().map(|c| totp::recovery_hash(c)).collect();
        }
        self.save()?;
        self.log.record(from.record(ConnEvent::MfaEnabled).user(user).detail("nouveaux codes de secours ; les anciens ne valent plus"));
        Ok(codes)
    }

    /// Désactive la double authentification : mot de passe et code (ou code de secours) exigés.
    pub async fn mfa_disable(&self, user: &str, password: &str, code: &str, from: &Origin) -> Result<()> {
        let account = self.store.lock().unwrap().accounts.iter().find(|a| a.name == user).cloned().ok_or_else(|| anyhow!("compte introuvable"))?;
        if account.mfa.is_none() {
            bail!("la double authentification n'est pas activée");
        }
        let newly_blocked = self.throttle.lock().unwrap().attempt(from.ip, user, true, Instant::now()).map_err(|d| anyhow!("{}", d.reason))?;
        let password_ok = {
            let _slot = self.hashing.acquire().await?;
            let (params, hash, password) = (self.params.clone(), account.hash.clone(), password.to_string());
            tokio::task::spawn_blocking(move || verify_password(&params, &hash, &password)).await.unwrap_or(false)
        };
        // Le code n'est consommé que si le mot de passe est juste.
        if !password_ok || self.second_factor(user, code).is_none() {
            self.log.record(from.record(ConnEvent::MfaFailed).user(user).detail("désactivation : mot de passe ou code incorrect"));
            if newly_blocked {
                self.log.record(from.record(ConnEvent::Blocked).user(user).detail("20 échecs dans l'heure : adresse bloquée 1 h"));
            }
            bail!("mot de passe ou code incorrect");
        }
        self.throttle.lock().unwrap().success(from.ip, user);
        if let Some(a) = self.store.lock().unwrap().accounts.iter_mut().find(|a| a.name == user) {
            a.mfa = None;
        }
        self.changes.send_replace(());
        self.save()?;
        self.log.record(from.record(ConnEvent::MfaDisabled).user(user));
        (self.alert)(crate::journal::Level::Warning, format!("Double authentification désactivée pour « {user} » : ce compte est maintenant refusé depuis Internet"));
        Ok(())
    }
}

static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Remet le compte administrateur à admin/admin et ferme toutes ses sessions, depuis la machine
/// du serveur (`homesmart-server reset-admin`).
pub fn reset_admin(path: &Path, log: &ConnLog) -> Result<()> {
    let mut store = match crate::protect::read_file(path, WHAT)? {
        Some((bytes, _)) => serde_json::from_slice::<Store>(&bytes).context("comptes du serveur illisibles")?,
        None => Store::default(),
    };
    let hash = hash_password(&owasp(), DEFAULT_PASSWORD)?;
    let now = Utc::now();
    match store.accounts.iter_mut().find(|a| a.perms.contains(&Perm::Security)) {
        Some(a) => {
            store.sessions.retain(|x| x.user != a.name);
            store.push.drop_where(|x| x.user == a.name);
            a.name = DEFAULT_USER.into();
            a.hash = hash;
            a.default_credentials = true;
            a.changed = Some(now);
            // L'accès root à la machine est la voie de secours : le téléphone perdu ne bloque pas.
            a.mfa = None;
        }
        None => store.accounts.push(Account { name: DEFAULT_USER.into(), hash, perms: Perm::ALL.to_vec(), default_credentials: true, created: now, changed: None, mfa: None }),
    }
    crate::protect::write_file(path, WHAT, &serde_json::to_vec(&store)?)?;
    log.record(ConnRecord::new(ConnEvent::AdminReset, IpAddr::from([127, 0, 0, 1])).user(DEFAULT_USER).client("homesmart-server reset-admin"));
    Ok(())
}

/// Freinage des essais ratés.
#[derive(Default)]
struct Throttle {
    by_ip: HashMap<IpAddr, Failures>,
    by_user: HashMap<String, Failures>,
    /// Codes de double authentification faux par compte (après un mot de passe juste : seuls les
    /// vrais comptes y figurent). Répartir les essais sur des milliers d'adresses ne les efface pas.
    mfa: HashMap<String, VecDeque<Instant>>,
}

/// Codes faux tolérés en 24 h avant de bloquer le compte.
const MFA_LOCK_AFTER: usize = 10;
const MFA_WINDOW: Duration = Duration::from_secs(24 * 3600);
/// Blocage : 1 h, doublé à chaque nouveau code faux, 24 h au plus.
const MFA_LOCK_FIRST: Duration = Duration::from_secs(3600);
const MFA_LOCK_MAX: Duration = Duration::from_secs(24 * 3600);

fn mfa_lock_for(failures: usize) -> Duration {
    let doublings = failures.saturating_sub(MFA_LOCK_AFTER).min(5) as u32;
    (MFA_LOCK_FIRST * 2u32.pow(doublings)).min(MFA_LOCK_MAX)
}

#[derive(Default)]
struct Failures {
    recent: VecDeque<Instant>,
    blocked_until: Option<Instant>,
    /// Nom d'un compte qui existe : jamais oublié pour faire de la place (ils sont peu nombreux).
    known: bool,
}

const WINDOW: Duration = Duration::from_secs(15 * 60);
const BLOCK_WINDOW: Duration = Duration::from_secs(3600);
const FREE_TRIES: usize = 5;
const BLOCK_AFTER: usize = 20;
const BLOCK_FOR: Duration = Duration::from_secs(3600);
const MAX_DELAY_IP: u64 = 15 * 60;
const MAX_DELAY_USER: u64 = 60;
const MAX_TRACKED: usize = 10_000;

impl Failures {
    fn prune(&mut self, now: Instant) {
        while self.recent.front().is_some_and(|t| now.duration_since(*t) > BLOCK_WINDOW) {
            self.recent.pop_front();
        }
        if self.blocked_until.is_some_and(|b| b <= now) {
            self.blocked_until = None;
        }
    }

    /// Délai encore à attendre avant le prochain essai.
    fn wait(&self, now: Instant, cap: u64) -> Option<Duration> {
        if let Some(b) = self.blocked_until {
            return Some(b - now);
        }
        let n = self.recent.iter().filter(|t| now.duration_since(**t) <= WINDOW).count();
        if n < FREE_TRIES {
            return None;
        }
        let delay = Duration::from_secs((1u64 << (n - FREE_TRIES + 1).min(20)).min(cap));
        let last = *self.recent.back()?;
        let ready = last + delay;
        (ready > now).then(|| ready - now)
    }
}

/// Nom d'un compte tel que le freinage le retient : en minuscules, 64 caractères au plus (un nom
/// démesuré ne remplit pas la mémoire, même si un appelant oubliait de le refuser avant).
fn user_key(user: &str) -> String {
    user.to_lowercase().chars().take(64).collect()
}

/// Entrée suivie pour `key`. Table pleine : d'abord les entrées sans échec récent sont oubliées,
/// puis, s'il le faut, la plus ancienne (une adresse bloquée en dernier), jamais le nom d'un compte
/// qui existe. Jamais toute la table : des milliers de noms inventés n'effacent pas le freinage
/// d'un vrai compte attaqué. (Les noms inconnus restent suivis comme les vrais : le freinage ne
/// dit pas quels comptes existent.)
fn tracked<K: std::hash::Hash + Eq + Clone>(map: &mut HashMap<K, Failures>, key: K, now: Instant) -> &mut Failures {
    if !map.contains_key(&key) && map.len() >= MAX_TRACKED {
        map.retain(|_, f| f.known || f.recent.back().is_some_and(|t| now.duration_since(*t) <= BLOCK_WINDOW) || f.blocked_until.is_some_and(|b| b > now));
        if map.len() >= MAX_TRACKED {
            let oldest = map.iter().filter(|(_, f)| !f.known).min_by_key(|(_, f)| (f.blocked_until.is_some(), f.recent.back().copied())).map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                map.remove(&k);
            }
        }
    }
    map.entry(key).or_default()
}

impl Throttle {
    fn check(&mut self, ip: IpAddr, user: &str, now: Instant) -> std::result::Result<(), Denied> {
        let ip = subscriber(ip);
        if let Some(f) = self.by_ip.get_mut(&ip) {
            f.prune(now);
            if f.blocked_until.is_some() {
                let left = f.wait(now, MAX_DELAY_IP).unwrap_or_default();
                return Err(Denied { reason: format!("adresse bloquée après trop d'essais ratés : réessaie dans {} min", left.as_secs().div_ceil(60).max(1)), retry_after: Some(left), need_code: false });
            }
            if let Some(left) = f.wait(now, MAX_DELAY_IP) {
                return Err(Denied { reason: format!("trop d'essais ratés : réessaie dans {} s", left.as_secs().max(1)), retry_after: Some(left), need_code: false });
            }
        }
        if !user.is_empty() {
            if let Some(f) = self.by_user.get_mut(&user_key(user)) {
                f.prune(now);
                if let Some(left) = f.wait(now, MAX_DELAY_USER) {
                    return Err(Denied { reason: format!("trop d'essais ratés sur ce compte : réessaie dans {} s", left.as_secs().max(1)), retry_after: Some(left), need_code: false });
                }
            }
        }
        Ok(())
    }

    /// Vérifie puis compte l'essai comme un échec, sous le même verrou (un succès l'efface) : des
    /// essais lancés en parallèle sont freinés comme s'ils arrivaient l'un après l'autre. `true` si
    /// l'adresse vient d'être bloquée.
    fn attempt(&mut self, ip: IpAddr, user: &str, known: bool, now: Instant) -> std::result::Result<bool, Denied> {
        self.check(ip, user, now)?;
        Ok(self.fail(ip, user, known, now))
    }

    /// Note un échec (`known` : le compte existe) ; `true` si l'adresse vient d'être bloquée.
    fn fail(&mut self, ip: IpAddr, user: &str, known: bool, now: Instant) -> bool {
        let ip = subscriber(ip);
        let f = tracked(&mut self.by_ip, ip, now);
        f.prune(now);
        f.recent.push_back(now);
        let blocked = f.blocked_until.is_none() && f.recent.len() >= BLOCK_AFTER;
        if blocked {
            f.blocked_until = Some(now + BLOCK_FOR);
        }
        if !user.is_empty() {
            let u = tracked(&mut self.by_user, user_key(user), now);
            u.prune(now);
            u.recent.push_back(now);
            u.known |= known;
        }
        blocked
    }

    fn success(&mut self, ip: IpAddr, user: &str) {
        self.by_ip.remove(&subscriber(ip));
        self.by_user.remove(&user_key(user));
    }

    /// Le compte est-il bloqué après trop de codes faux ? Renvoie le temps restant.
    fn mfa_locked(&mut self, user: &str, now: Instant) -> Option<Duration> {
        let list = self.mfa.get_mut(&user_key(user))?;
        while list.front().is_some_and(|t| now.duration_since(*t) > MFA_WINDOW) {
            list.pop_front();
        }
        if list.len() < MFA_LOCK_AFTER {
            return None;
        }
        let until = *list.back()? + mfa_lock_for(list.len());
        (until > now).then(|| until - now)
    }

    /// Note un code faux ; renvoie le nombre de codes faux en 24 h, et la durée du blocage s'il
    /// commence.
    fn mfa_failed(&mut self, user: &str, now: Instant) -> (usize, Option<Duration>) {
        let list = self.mfa.entry(user_key(user)).or_default();
        while list.front().is_some_and(|t| now.duration_since(*t) > MFA_WINDOW) {
            list.pop_front();
        }
        list.push_back(now);
        let n = list.len();
        (n, (n >= MFA_LOCK_AFTER).then(|| mfa_lock_for(n)))
    }

    fn mfa_ok(&mut self, user: &str) {
        self.mfa.remove(&user_key(user));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Argon2 allégé pour les essais (même algorithme).
    fn light() -> Params {
        Params::new(256, 1, 1, None).unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hs-auth-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn open(dir: &Path) -> (Auth, Arc<ConnLog>, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(ConnLog::open(None));
        let alerts = Arc::new(Mutex::new(Vec::new()));
        let a = alerts.clone();
        let auth = Auth::open_with(dir.join("accounts.json"), log.clone(), Box::new(move |_, m| a.lock().unwrap().push(m)), light()).unwrap();
        (auth, log, alerts)
    }

    fn lan(client: &str) -> Origin {
        Origin { ip: "192.168.1.20".parse().unwrap(), via: None, client: client.into(), home: true }
    }

    /// Deux changements au même moment sont tous les deux gardés.
    #[test]
    fn accounts_saved_together_are_all_kept() {
        let dir = temp("croises");
        let (auth, ..) = open(&dir);
        std::thread::scope(|s| {
            for t in 0..6 {
                let auth = &auth;
                s.spawn(move || {
                    for n in 0..10 {
                        {
                            let mut st = auth.store.lock().unwrap();
                            let model = serde_json::to_value(&st.accounts[0]).unwrap();
                            let mut a: Account = serde_json::from_value(model).unwrap();
                            a.name = format!("compte-{t}-{n}");
                            st.accounts.push(a);
                        }
                        auth.save().unwrap();
                    }
                });
            }
        });
        let (again, ..) = open(&dir);
        assert_eq!(again.store.lock().unwrap().accounts.len(), 61);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn default_admin_then_change_and_revocation() {
        let dir = temp("change");
        let (auth, log, alerts) = open(&dir);
        assert!(auth.default_credentials());
        assert!(alerts.lock().unwrap()[0].contains("admin / admin"));
        let g = auth.login("admin", "admin", None, &lan("Bureau"), true, false).await.unwrap();
        assert!(g.default_credentials && g.can(Perm::Security));
        assert_eq!(g.token.len(), 43, "256 bits en base64url");
        let other = auth.login("ADMIN", "admin", None, &lan("Portable"), true, false).await.unwrap();
        // Pas de mot de passe trop faible.
        let e = auth.change_credentials("admin", "admin", "admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap_err();
        assert!(format!("{e}").contains("10 caractères"), "{e}");
        let e = auth.change_credentials("admin", "mauvais", "admin", "Un-vrai-mot-de-passe", &g.session_hash, &lan("Bureau")).await.unwrap_err();
        assert!(format!("{e}").contains("actuel incorrect"));
        let name = auth.change_credentials("admin", "admin", "maison", "Un-vrai-mot-de-passe", &g.session_hash, &lan("Bureau")).await.unwrap();
        assert_eq!(name, "maison");
        assert!(!auth.default_credentials());
        // Ma session reste, l'autre est fermée ; l'ancien mot de passe ne marche plus.
        assert!(auth.still_valid(&g.session_hash));
        assert!(!auth.still_valid(&other.session_hash));
        assert!(auth.resume(&other.token, &lan("Portable")).is_err());
        assert_eq!(auth.refresh(&g.session_hash).unwrap().user, "maison");
        assert!(auth.login("admin", "admin", None, &lan("Bureau"), false, false).await.is_err());
        let g2 = auth.login("maison", "Un-vrai-mot-de-passe", None, &lan("Bureau"), false, false).await.unwrap();
        // Rechargé depuis le disque (chiffré) : tout est là.
        drop(auth);
        let (auth, _, _) = open(&dir);
        assert!(auth.resume(&g2.token, &lan("Bureau")).is_ok());
        let list = auth.sessions("maison", &g2.session_hash);
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|s| s.current));
        auth.revoke("maison", &g.short(), &lan("Bureau")).unwrap();
        assert!(!auth.still_valid(&g.session_hash));
        let events: Vec<ConnEvent> = log.query(&Default::default()).iter().map(|r| r.event).collect();
        assert!(events.contains(&ConnEvent::PasswordChanged) && events.contains(&ConnEvent::LoginFailed));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Une session courte emporte ses alertes en expirant ; une session gardée, non. Le jeton de l'app
    /// n'ouvre pas la page d'administration, ni l'inverse.
    #[tokio::test]
    async fn sessions_end_with_their_alerts_and_stay_in_their_place() {
        let dir = temp("fin");
        let (auth, _, alerts) = open(&dir);
        let page = auth.login("admin", "admin", None, &lan("Page web"), false, true).await.unwrap();
        let lent = auth.login("admin", "admin", None, &lan("PC prêté"), false, false).await.unwrap();
        let phone = auth.login("admin", "admin", None, &lan("Téléphone"), true, false).await.unwrap();
        assert!(auth.by_token(&page.token, true).is_some() && auth.by_token(&page.token, false).is_none());
        assert!(auth.by_token(&lent.token, false).is_some() && auth.by_token(&lent.token, true).is_none());
        assert!(auth.resume(&page.token, &lan("x")).is_err() && auth.resume(&lent.token, &lan("PC prêté")).is_ok());
        let subs = |list: &[(&str, &str)]| serde_json::from_value::<Vec<push::Sub>>(serde_json::Value::Array(
            list.iter().map(|(name, session)| serde_json::json!({ "id": name, "user": "admin", "session": session, "client": name, "endpoint": format!("https://web.push.apple.com/{name}"), "p256dh": "", "auth": "", "level": "critical", "created": Utc::now() })).collect(),
        )).unwrap();
        auth.push(|b| b.subs = subs(&[("PC prêté", &lent.session_hash), ("Téléphone", &phone.session_hash)]));
        assert_eq!(auth.push_targets().len(), 2);
        let long_ago = Utc::now() - Span::days(80);
        auth.store.lock().unwrap().sessions.iter_mut().for_each(|s| s.last_seen = long_ago);
        assert_eq!(auth.push_targets().iter().map(|s| s.client.as_str()).collect::<Vec<_>>(), ["Téléphone"]);
        assert!(alerts.lock().unwrap().iter().any(|m| m.contains("« PC prêté »") && m.contains("expirée")));
        assert!(auth.push_as(&phone.session_hash, |_, _| ()).is_err(), "une session expirée n'abonne plus rien");
        // Rouvert plus tard : la même règle, avant d'oublier les sessions expirées.
        auth.push(|b| b.subs = subs(&[("PC prêté", &lent.session_hash), ("Téléphone", &phone.session_hash)]));
        auth.save().unwrap();
        drop(auth);
        let (auth, _, _) = open(&dir);
        assert_eq!(auth.push_targets().iter().map(|s| s.client.as_str()).collect::<Vec<_>>(), ["Téléphone"]);
        // Trop de sessions : les expirées partent d'abord, puis la moins utilisée, avec ses alertes. Le
        // téléphone, ouvert en premier mais utilisé chaque jour, reste.
        let first = auth.login("admin", "admin", None, &lan("Téléphone"), true, false).await.unwrap();
        let idle = auth.login("admin", "admin", None, &lan("Tablette"), true, false).await.unwrap();
        auth.push(|b| b.subs = subs(&[("Téléphone", &first.session_hash), ("Tablette", &idle.session_hash)]));
        let open_pages = |n: usize| {
            let mut s = auth.store.lock().unwrap();
            let model = s.sessions.last().unwrap().clone();
            for i in 0..n {
                s.sessions.push(Session { hash: format!("{i:064}"), remember: false, web: true, last_seen: long_ago, ..model.clone() });
            }
        };
        open_pages(MAX_SESSIONS);
        auth.login("admin", "admin", None, &lan("Page web"), false, true).await.unwrap();
        assert_eq!(auth.push_targets().len(), 2, "cinquante pages expirées ne mettent personne dehors");
        assert_eq!(auth.store.lock().unwrap().sessions.len(), 3);
        for x in auth.store.lock().unwrap().sessions.iter_mut().filter(|x| x.hash == idle.session_hash) {
            x.last_seen = Utc::now() - Span::days(3);
        }
        for i in 0..MAX_SESSIONS - 2 {
            auth.login("admin", "admin", None, &lan(&i.to_string()), true, false).await.unwrap();
        }
        assert!(auth.still_valid(&first.session_hash) && !auth.still_valid(&idle.session_hash));
        assert_eq!(auth.push_targets().iter().map(|s| s.client.as_str()).collect::<Vec<_>>(), ["Téléphone"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Des centaines d'adresses bloquées : une alerte, le reste au journal.
    #[test]
    fn strangers_cannot_flood_the_alerts() {
        use crate::journal::Level;
        let dir = temp("flot");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let auth = Auth::open_with(dir.join("accounts.json"), Arc::new(ConnLog::open(None)), Box::new(move |l, m| s.lock().unwrap().push((l, m))), light()).unwrap();
        seen.lock().unwrap().clear();
        for i in 0..300 {
            auth.alert_sparing("bloquée", Level::Critical, format!("adresse {i}"));
        }
        auth.alert_sparing("admin/admin", Level::Warning, "autre sorte".into());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 301, "tout est au journal");
        assert_eq!(seen.iter().filter(|(l, _)| *l == Level::Critical).count(), 1);
        assert_eq!(seen.iter().filter(|(l, _)| *l == Level::Warning).count(), 1);
        drop(auth);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// En IPv6, changer d'adresse chez soi ne redonne pas d'essais.
    #[test]
    fn ipv6_subscribers_share_the_throttle() {
        let mut t = Throttle::default();
        let now = Instant::now();
        for i in 0..FREE_TRIES {
            assert!(t.attempt(format!("2001:db8:1:2::{i}").parse().unwrap(), "", false, now).is_ok());
        }
        assert!(t.attempt("2001:db8:1:2:abcd::1".parse().unwrap(), "", false, now).is_err());
        assert!(t.attempt("2001:db8:1:3::1".parse().unwrap(), "", false, now).is_ok());
    }

    #[tokio::test]
    async fn default_credentials_refused_from_internet() {
        let dir = temp("internet");
        let (auth, log, _) = open(&dir);
        let net = Origin { ip: "203.0.113.9".parse().unwrap(), via: Some("127.0.0.1".parse().unwrap()), client: "x".into(), home: false };
        let d = auth.login("admin", "admin", None, &net, false, false).await.unwrap_err();
        assert_eq!(d.reason, REFUSED_OUTSIDE);
        assert_eq!(log.query(&Default::default())[0].event, ConnEvent::DefaultRefused);
        assert_eq!(log.query(&Default::default())[0].via, "127.0.0.1");
        // Rien ne distingue le bon mot de passe d'un faux, ni un compte inconnu.
        let other = Origin { ip: "198.51.100.3".parse().unwrap(), ..net.clone() };
        assert_eq!(auth.login("admin", "faux", None, &other, false, false).await.unwrap_err().reason, REFUSED_OUTSIDE);
        let third = Origin { ip: "198.51.100.4".parse().unwrap(), ..net.clone() };
        assert_eq!(auth.login("personne", "faux", None, &third, false, false).await.unwrap_err().reason, REFUSED_OUTSIDE);
        assert!(auth.login("admin", "admin", None, &Origin::local("x"), false, false).await.is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_addresses() {
        for ip in ["127.0.0.1", "10.0.0.2", "192.168.1.90", "172.20.0.1", "169.254.1.1", "::1", "fd00::1", "fe80::1", "::ffff:192.168.1.2"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["203.0.113.9", "8.8.8.8", "100.64.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn throttle_delays_then_blocks() {
        let mut t = Throttle::default();
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..5 {
            assert!(t.check(ip, "admin", t0).is_ok(), "essai {i} libre");
            t.fail(ip, "admin", true, t0);
        }
        let d = t.check(ip, "", t0).unwrap_err();
        assert_eq!(d.retry_after, Some(Duration::from_secs(2)));
        assert!(t.check(ip, "", t0 + Duration::from_secs(3)).is_ok());
        // Une autre adresse sur le même compte est freinée aussi (attaque répartie).
        let other: IpAddr = "198.51.100.1".parse().unwrap();
        assert!(t.check(other, "admin", t0).is_err());
        assert!(t.check(other, "bob", t0).is_ok());
        // 20 échecs : bloquée une heure.
        let mut blocked = false;
        for _ in 5..20 {
            blocked |= t.fail(ip, "", false, t0);
        }
        assert!(blocked);
        let d = t.check(ip, "", t0 + Duration::from_secs(1800)).unwrap_err();
        assert!(d.reason.contains("bloquée"), "{d}");
        assert!(t.check(ip, "", t0 + Duration::from_secs(3601)).is_ok() || t.check(ip, "", t0 + Duration::from_secs(4000)).is_ok());
        t.success(ip, "admin");
        assert!(t.check(ip, "admin", t0).is_ok());
    }

    #[tokio::test]
    async fn login_is_throttled_and_logged() {
        let dir = temp("throttle");
        let (auth, log, _) = open(&dir);
        let from = lan("x");
        for _ in 0..5 {
            assert!(auth.login("admin", "faux", None, &from, false, false).await.is_err());
        }
        // Même le bon mot de passe attend son tour : rien n'est vérifié pendant le délai.
        let d = auth.login("admin", "admin", None, &from, false, false).await.unwrap_err();
        assert!(d.retry_after.is_some(), "{d}");
        assert_eq!(log.query(&Default::default())[0].event, ConnEvent::Throttled);
        assert!(auth.login("inconnu", "x", None, &Origin { ip: "10.0.0.9".parse().unwrap(), via: None, client: "x".into(), home: true }, false, false).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Des essais lancés tous ensemble sont freinés comme s'ils arrivaient l'un après l'autre :
    /// seuls les essais libres sont vérifiés.
    #[tokio::test]
    async fn parallel_logins_do_not_bypass_the_throttle() {
        let dir = temp("parallel");
        let (auth, log, _) = open(&dir);
        let from = Origin { ip: "203.0.113.7".parse().unwrap(), via: None, client: "robot".into(), home: false };
        let tries = (0..12).map(|_| auth.login("admin", "faux", None, &from, false, false));
        let results = futures::future::join_all(tries).await;
        assert!(results.iter().all(|r| r.is_err()));
        let events = log.query(&Default::default());
        let checked = events.iter().filter(|r| r.event == ConnEvent::LoginFailed).count();
        let throttled = events.iter().filter(|r| r.event == ConnEvent::Throttled).count();
        assert_eq!((checked, throttled), (FREE_TRIES, 12 - FREE_TRIES), "seuls les essais libres sont vérifiés");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Une session volée ne sert pas à deviner le mot de passe : changer les identifiants est freiné.
    #[tokio::test]
    async fn change_credentials_is_throttled() {
        let dir = temp("change-throttle");
        let (auth, _, _) = open(&dir);
        let from = lan("voleur");
        let g = auth.login("admin", "admin", None, &from, false, false).await.unwrap();
        for _ in 0..FREE_TRIES {
            let e = auth.change_credentials("admin", "devine", "admin", "Un-vrai-mot-de-passe", &g.session_hash, &from).await.unwrap_err();
            assert!(format!("{e}").contains("actuel incorrect"), "{e}");
        }
        // Même le bon mot de passe attend son tour.
        let e = auth.change_credentials("admin", "admin", "admin", "Un-vrai-mot-de-passe", &g.session_hash, &from).await.unwrap_err();
        assert!(format!("{e}").contains("réessaie"), "{e}");
        assert!(auth.default_credentials());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Des milliers de noms inventés ne font pas oublier le freinage d'un vrai compte attaqué.
    #[test]
    fn junk_names_do_not_reset_a_real_account() {
        let mut t = Throttle::default();
        let t0 = Instant::now();
        for i in 0..FREE_TRIES {
            t.fail(IpAddr::from([198, 51, 100, i as u8]), "admin", true, t0);
        }
        let later = t0 + Duration::from_secs(1);
        for i in 0..(MAX_TRACKED + 50) {
            let ip = IpAddr::from([10, (i >> 16) as u8, (i >> 8) as u8, i as u8]);
            t.fail(ip, &format!("robot{i}"), false, later);
        }
        assert!(t.by_user.len() <= MAX_TRACKED);
        let fresh: IpAddr = "203.0.113.200".parse().unwrap();
        assert!(t.check(fresh, "admin", later).is_err(), "le compte reste freiné");
        // Un nom démesuré n'est retenu que sur 64 caractères.
        t.fail(fresh, &"x".repeat(100_000), false, later);
        assert!(t.by_user.keys().all(|k| k.chars().count() <= 64));
    }

    /// Un nom démesuré est refusé avant tout, sans être retenu par le freinage.
    #[tokio::test]
    async fn oversized_name_is_refused_before_throttling() {
        let dir = temp("oversized");
        let (auth, _, _) = open(&dir);
        let d = auth.login(&"y".repeat(10_000), "x", None, &lan("robot"), false, false).await.unwrap_err();
        assert!(d.reason.contains("trop long"), "{d}");
        assert!(auth.throttle.lock().unwrap().by_user.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_admin_restores_defaults() {
        let dir = temp("reset");
        let path = dir.join("accounts.json");
        let log = ConnLog::open(None);
        reset_admin(&path, &log).unwrap();
        let bytes = crate::protect::read_file(&path, WHAT).unwrap().unwrap().0;
        let s: Store = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(s.accounts[0].name, "admin");
        assert!(s.accounts[0].default_credentials);
        assert_eq!(log.query(&Default::default())[0].event, ConnEvent::AdminReset);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn password_rules() {
        assert!(password_problem("admin", "court").is_some());
        assert!(password_problem("admin", "aaaaaaaaaaaa").is_some());
        assert!(password_problem("maisonmaison", "MaisonMaison").is_some());
        assert!(password_problem("admin", "Cheval-Batterie-42").is_none());
        assert!(valid_name("admin") && valid_name("jean.dupont@maison") && !valid_name("") && !valid_name("a b"));
    }

    /// Code de l'application pour un secret, au pas `now + delta`.
    fn code_for(secret: &str, delta: i64) -> String {
        let step = (totp::step_of(unix_now()) as i64 + delta) as u64;
        totp::code_at(&totp::base32_decode(secret).unwrap(), step)
    }

    fn net(client: &str) -> Origin {
        Origin { ip: "203.0.113.30".parse().unwrap(), via: Some("127.0.0.1".parse().unwrap()), client: client.into(), home: false }
    }

    /// Activation, connexion avec code, code rejoué refusé, code de secours à usage unique.
    #[tokio::test]
    async fn mfa_enrol_then_login_with_code() {
        let dir = temp("mfa");
        let (auth, log, alerts) = open(&dir);
        let g = auth.login("admin", "admin", None, &lan("Bureau"), false, true).await.unwrap();
        assert!(!g.mfa && !auth.mfa_status("admin").enabled);
        let (secret, uri) = auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap();
        assert!(uri.starts_with("otpauth://totp/HomeSmart:admin?secret="));
        // Un autre onglet (autre session) ne peut pas confirmer cette activation.
        assert!(auth.mfa_confirm("admin", "autre", &code_for(&secret, 0), &lan("x")).is_err());
        assert!(auth.mfa_confirm("admin", &g.session_hash, "000000", &lan("x")).is_err() || code_for(&secret, 0) == "000000");
        let codes = auth.mfa_confirm("admin", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        assert_eq!(codes.len(), totp::RECOVERY_CODES);
        assert_eq!(auth.mfa_status("admin").recovery_left, 10);
        assert!(auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.is_err(), "déjà activée");
        assert!(alerts.lock().unwrap().iter().any(|a| a.contains("Double authentification activée")));
        // Sans code : demandé.
        let d = auth.login("admin", "admin", None, &lan("Bureau"), false, false).await.unwrap_err();
        assert!(d.need_code, "{d}");
        // Mauvais mot de passe : jamais « code requis » (rien n'est révélé).
        let d = auth.login("admin", "faux", None, &lan("Bureau"), false, false).await.unwrap_err();
        assert!(!d.need_code);
        // Le code déjà utilisé à l'activation ne resert pas ; le suivant passe, une seule fois.
        let d = auth.login("admin", "admin", Some(&code_for(&secret, 0)), &lan("Bureau"), false, false).await.unwrap_err();
        assert!(d.need_code && d.reason.contains("incorrect"), "{d}");
        let next = code_for(&secret, 1);
        let g2 = auth.login("admin", "admin", Some(&next), &lan("Bureau"), false, false).await.unwrap();
        assert!(g2.mfa);
        assert!(auth.login("admin", "admin", Some(&next), &lan("Bureau"), false, false).await.is_err(), "rejoué");
        // Code de secours : une fois.
        let g3 = auth.login("admin", "admin", Some(&codes[3].to_uppercase()), &lan("Bureau"), false, false).await.unwrap();
        assert!(g3.mfa);
        assert_eq!(auth.mfa_status("admin").recovery_left, 9);
        assert!(auth.login("admin", "admin", Some(&codes[3]), &lan("Bureau"), false, false).await.is_err());
        let events: Vec<ConnEvent> = log.query(&Default::default()).iter().map(|r| r.event).collect();
        assert!(events.contains(&ConnEvent::MfaEnabled) && events.contains(&ConnEvent::MfaFailed) && events.contains(&ConnEvent::MfaRecovery));
        // Reprise par jeton : pas de code.
        assert!(auth.resume(&g2.token, &lan("Bureau")).is_ok());
        // Rechargé du disque (chiffré) : toujours activée, codes de secours comptés.
        drop(auth);
        let (auth, _, _) = open(&dir);
        assert_eq!(auth.mfa_status("admin"), MfaStatus { enabled: true, recovery_left: 9, since: auth.mfa_status("admin").since });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Depuis Internet : refusé sans double authentification, accepté avec.
    #[tokio::test]
    async fn internet_requires_mfa() {
        let dir = temp("mfa-net");
        let (auth, log, _) = open(&dir);
        let g = auth.login("admin", "admin", None, &lan("Bureau"), false, true).await.unwrap();
        auth.change_credentials("admin", "admin", "maison", "Un-vrai-mot-de-passe", &g.session_hash, &lan("Bureau")).await.unwrap();
        let d = auth.login("maison", "Un-vrai-mot-de-passe", None, &net("Téléphone"), false, false).await.unwrap_err();
        assert!(d.reason.contains("double authentification") && !d.need_code, "{d}");
        assert_eq!(log.query(&Default::default())[0].event, ConnEvent::MfaRequired);
        // Même réponse qu'un mot de passe faux : rien ne dit que celui-ci était juste.
        let faux = auth.login("maison", "pas-le-bon-mot", None, &Origin { ip: "203.0.113.31".parse().unwrap(), ..net("Téléphone") }, false, false).await.unwrap_err();
        assert_eq!(d, faux);
        // Une session ouverte à la maison ne sert pas dehors non plus.
        let home = auth.login("maison", "Un-vrai-mot-de-passe", None, &lan("Téléphone"), true, false).await.unwrap();
        let d = auth.resume(&home.token, &net("Téléphone")).unwrap_err();
        assert!(d.reason.contains("double authentification"), "{d}");
        assert!(auth.resume(&home.token, &lan("Téléphone")).is_ok(), "toujours valable à la maison");
        // Activer demande le mot de passe (pas seulement une session ouverte).
        assert!(auth.mfa_start("maison", "faux", &g.session_hash, &lan("Bureau")).await.is_err());
        let (secret, _) = auth.mfa_start("maison", "Un-vrai-mot-de-passe", &g.session_hash, &lan("Bureau")).await.unwrap();
        auth.mfa_confirm("maison", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        let d = auth.login("maison", "Un-vrai-mot-de-passe", None, &net("Téléphone"), false, false).await.unwrap_err();
        assert!(d.need_code);
        assert!(auth.login("maison", "Un-vrai-mot-de-passe", Some(&code_for(&secret, 1)), &net("Téléphone"), false, false).await.is_ok());
        assert!(auth.resume(&home.token, &net("Téléphone")).is_ok(), "avec la double authentification : accepté dehors");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Désactiver : mot de passe et code ; nouveaux codes de secours ; reset-admin la retire.
    #[tokio::test]
    async fn mfa_disable_recovery_and_reset() {
        let dir = temp("mfa-off");
        let (auth, log, _) = open(&dir);
        let g = auth.login("admin", "admin", None, &lan("Bureau"), false, true).await.unwrap();
        let (secret, _) = auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap();
        let old = auth.mfa_confirm("admin", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        let new = auth.mfa_new_recovery("admin", &code_for(&secret, 1), &lan("Bureau")).unwrap();
        assert_ne!(old, new);
        assert!(auth.mfa_disable("admin", "admin", &old[0], &lan("Bureau")).await.is_err(), "anciens codes de secours : plus valables");
        assert!(auth.mfa_disable("admin", "faux", &new[0], &lan("Bureau")).await.is_err());
        assert_eq!(auth.mfa_status("admin").recovery_left, 10, "mot de passe faux : le code n'est pas consommé");
        auth.mfa_disable("admin", "admin", &new[0], &lan("Bureau")).await.unwrap();
        assert!(!auth.mfa_status("admin").enabled);
        assert!(log.query(&Default::default()).iter().any(|r| r.event == ConnEvent::MfaDisabled));
        // reset-admin (voie de secours depuis la machine) retire la double authentification.
        let (secret, _) = auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap();
        auth.mfa_confirm("admin", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        drop(auth);
        reset_admin(&dir.join("accounts.json"), &ConnLog::open(None)).unwrap();
        let (auth, _, _) = open(&dir);
        assert!(!auth.mfa_status("admin").enabled);
        assert!(auth.login("admin", "admin", None, &lan("Bureau"), false, false).await.is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Codes faux après un mot de passe juste : alerte à chaque fois, puis compte bloqué même si
    /// les essais viennent de milliers d'adresses ; la reprise par jeton reste possible.
    #[tokio::test]
    async fn wrong_codes_alert_then_lock_the_account() {
        let dir = temp("mfa-lock");
        let (auth, _, alerts) = open(&dir);
        let g = auth.login("admin", "admin", None, &lan("Bureau"), true, false).await.unwrap();
        let (secret, _) = auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap();
        auth.mfa_confirm("admin", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        let good = code_for(&secret, 1);
        let bad = if good == "000000" { "111111" } else { "000000" };
        for i in 0..MFA_LOCK_AFTER {
            // Une adresse neuve à chaque essai, et le freinage par compte remis à zéro : seul le
            // compteur des codes faux joue.
            auth.throttle.lock().unwrap().by_user.clear();
            // (Depuis la maison : ce compte est encore en admin/admin, refusé depuis Internet.)
            let from = Origin { ip: IpAddr::from([192, 168, 1, 100 + i as u8]), via: None, client: "robot".into(), home: true };
            let d = auth.login("admin", "admin", Some(bad), &from, false, false).await.unwrap_err();
            assert!(d.need_code, "{d}");
        }
        let a = alerts.lock().unwrap().clone();
        assert!(a.iter().filter(|m| m.contains("code de double authentification faux")).count() >= MFA_LOCK_AFTER, "{a:?}");
        assert!(a.iter().any(|m| m.contains("bloqué 60 min")), "{a:?}");
        // Bloqué : même le bon code est refusé, sans regarder le mot de passe.
        auth.throttle.lock().unwrap().by_user.clear();
        let d = auth.login("admin", "faux", Some(&good), &lan("Bureau"), false, false).await.unwrap_err();
        assert!(d.reason.contains("bloqué") && d.retry_after.is_some(), "{d}");
        // Depuis Internet, le blocage ne se voit pas : même réponse qu'un compte inconnu (rien ne
        // dit que ce compte existe), même avec le bon mot de passe.
        auth.throttle.lock().unwrap().by_user.clear();
        let outside = auth.login("admin", "admin", Some(&good), &Origin { ip: "203.0.113.76".parse().unwrap(), ..net("robot") }, false, false).await.unwrap_err();
        let unknown = auth.login("personne", "faux", None, &Origin { ip: "203.0.113.77".parse().unwrap(), ..net("robot") }, false, false).await.unwrap_err();
        assert_eq!(outside, unknown);
        assert!(outside.retry_after.is_none() && outside.reason == REFUSED_OUTSIDE, "{outside}");
        assert!(auth.resume(&g.token, &lan("Bureau")).is_ok(), "les sessions ouvertes restent");
        assert_eq!(mfa_lock_for(MFA_LOCK_AFTER), Duration::from_secs(3600));
        assert_eq!(mfa_lock_for(MFA_LOCK_AFTER + 2), Duration::from_secs(4 * 3600));
        assert_eq!(mfa_lock_for(MFA_LOCK_AFTER + 30), MFA_LOCK_MAX);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// admin/admin, même avec la double authentification : jamais depuis Internet, ni par la
    /// connexion ni par la reprise d'une session ouverte à la maison.
    #[tokio::test]
    async fn default_credentials_never_outside_even_with_mfa() {
        let dir = temp("mfa-default");
        let (auth, _, _) = open(&dir);
        let g = auth.login("admin", "admin", None, &lan("Bureau"), true, false).await.unwrap();
        let (secret, _) = auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap();
        auth.mfa_confirm("admin", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        let d = auth.login("admin", "admin", Some(&code_for(&secret, 1)), &net("Téléphone"), false, false).await.unwrap_err();
        assert_eq!(d.reason, REFUSED_OUTSIDE);
        assert!(auth.resume(&g.token, &net("Téléphone")).is_err(), "session ouverte à la maison, reprise dehors");
        assert!(auth.resume(&g.token, &lan("Bureau")).is_ok());
        let fresh = auth.refresh(&g.session_hash).unwrap();
        assert!(fresh.mfa && !fresh.allowed_outside());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Réglage critique : mot de passe et code exigés, même avec une session ouverte.
    #[tokio::test]
    async fn critical_settings_need_password_and_code() {
        let dir = temp("confirm");
        let (auth, _, _) = open(&dir);
        auth.login("admin", "admin", None, &lan("Bureau"), false, true).await.unwrap();
        assert!(auth.confirm("admin", "", None, "essai", &lan("Bureau")).await.is_err());
        assert!(auth.confirm("admin", "faux", None, "essai", &lan("Bureau")).await.is_err());
        auth.confirm("admin", "admin", None, "essai", &lan("Bureau")).await.unwrap();
        let g = auth.login("admin", "admin", None, &lan("Bureau"), false, true).await.unwrap();
        let (secret, _) = auth.mfa_start("admin", "admin", &g.session_hash, &lan("Bureau")).await.unwrap();
        auth.mfa_confirm("admin", &g.session_hash, &code_for(&secret, 0), &lan("Bureau")).unwrap();
        let e = auth.confirm("admin", "admin", None, "essai", &lan("Bureau")).await.unwrap_err();
        assert!(format!("{e}").contains("code"), "{e}");
        assert!(auth.confirm("admin", "faux", Some(&code_for(&secret, 1)), "essai", &lan("Bureau")).await.is_err());
        auth.confirm("admin", "admin", Some(&code_for(&secret, 1)), "essai", &lan("Bureau")).await.unwrap();
        // Un code de secours ne se gaspille pas dans « nouveaux codes de secours ».
        let left = auth.mfa_status("admin").recovery_left;
        let e = auth.mfa_new_recovery("admin", "abcd-efgh", &lan("Bureau")).unwrap_err();
        assert!(format!("{e}").contains("pas un code de secours"), "{e}");
        assert_eq!(auth.mfa_status("admin").recovery_left, left);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
