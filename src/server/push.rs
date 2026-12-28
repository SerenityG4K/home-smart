//! Alertes sur le téléphone, app fermée : notifications Web Push de l'app web (`/app/`).
//!
//! Le navigateur s'abonne auprès de son propre service (Apple, Google, Mozilla, Microsoft) et donne
//! au serveur une adresse et deux clés. Chaque alerte y est envoyée **chiffrée pour cet appareil
//! seul** (RFC 8291) et signée par la clé de ce serveur (VAPID, RFC 8292) : le service la
//! transporte sans pouvoir la lire. Le serveur n'a donc pas besoin d'être joignable d'Internet pour
//! prévenir : c'est lui qui appelle.
//!
//! Abonnements et clé de signature vivent dans `accounts.json` (chiffré, `auth`) : fermer ou
//! révoquer une session retire les alertes de son appareil, comme une session courte qui expire
//! (« rester connecté » décoché). Une session gardée qui expire toute seule, non : les alertes ne
//! doivent pas s'arrêter sans prévenir personne.

use super::auth::Granted;
use super::Server;
use crate::hub::Event;
use crate::journal::{Entry, Level, Source};
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64URL, Engine};
use chrono::{DateTime, Utc};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use ring::{aead, hmac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::Semaphore;
use tokio::time::Instant;

/// Appareils prévenus par compte (les plus anciens partent).
const MAX_PER_USER: usize = 20;
/// Alertes rapprochées : envoyées ensemble.
const GATHER: Duration = Duration::from_secs(2);
/// Pendant une avalanche (`FLOOD` envois en 10 min), les avertissements attendent plus longtemps, les
/// urgences presque pas.
const GATHER_FLOOD: Duration = Duration::from_secs(60);
const GATHER_FLOOD_CRITICAL: Duration = Duration::from_secs(10);
const FLOOD: usize = 10;
const FLOOD_WINDOW: Duration = Duration::from_secs(600);
/// Au-delà, une seule notification résume la rafale.
const ONE_BY_ONE: usize = 3;
/// Nouveaux essais quand le service (ou Internet) ne répond pas.
const RETRIES: [Duration; 5] = [Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(120), Duration::from_secs(600), Duration::from_secs(1800)];
/// Notifications en attente d'un nouvel essai ; les urgences ont leurs places à elles.
static WAITING: Semaphore = Semaphore::const_new(64);
static WAITING_CRITICAL: Semaphore = Semaphore::const_new(128);
/// Envois au même moment ; là aussi, les urgences à part.
static SENDING: Semaphore = Semaphore::const_new(4);
static SENDING_CRITICAL: Semaphore = Semaphore::const_new(4);
/// Alertes d'essai : une à la fois, elles ne retardent pas les vraies.
static TESTING: Semaphore = Semaphore::const_new(1);
/// Texte d'une notification : le message chiffré tient dans la taille admise par tous les services.
const MAX_BODY: usize = 400;
/// Tous les messages font la même taille : sa longueur ne dit rien de l'alerte.
const PADDED: usize = 2048;
/// Qui envoie, pour le service de notifications en cas de souci (jamais l'adresse de la maison).
const CONTACT: &str = "https://github.com/SerenityG4K/home-smart";

// ---- Abonnements ----------------------------------------------------------------------------

/// Ce qu'un appareil veut recevoir.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Wanted {
    /// Les alertes critiques seulement.
    Critical,
    /// Et les avertissements.
    Warning,
}

impl Wanted {
    fn takes(self, level: Level) -> bool {
        level == Level::Critical || (self == Wanted::Warning && level == Level::Warning)
    }

    fn label(self) -> &'static str {
        match self {
            Wanted::Critical => "urgences seulement",
            Wanted::Warning => "urgences et avertissements",
        }
    }
}

/// L'abonnement donné par un navigateur (`PushSubscription`).
#[derive(Deserialize, Clone, Debug)]
pub struct Keys {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// Un appareil prévenu.
#[derive(Serialize, Deserialize, Clone)]
pub struct Sub {
    pub id: String,
    pub user: String,
    /// Empreinte de la session qui l'a abonné (elle le retire en se fermant).
    pub session: String,
    pub client: String,
    pub endpoint: String,
    p256dh: String,
    auth: String,
    pub level: Wanted,
    pub created: DateTime<Utc>,
    /// Dernière alerte acceptée par son service.
    #[serde(default)]
    pub last: Option<DateTime<Utc>>,
}

/// Ce que `accounts.json` garde des alertes.
#[derive(Serialize, Deserialize, Default)]
pub struct Book {
    /// Clé de signature du serveur (PKCS#8, base64), créée au premier besoin.
    #[serde(default)]
    key: String,
    #[serde(default)]
    pub subs: Vec<Sub>,
}

impl Book {
    /// La clé de signature, créée si elle manque. `true` : à enregistrer.
    fn key(&mut self) -> Result<(EcdsaKeyPair, bool)> {
        let rng = SystemRandom::new();
        let fresh = self.key.is_empty();
        if fresh {
            let k = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).map_err(|_| anyhow!("clé des alertes impossible à créer"))?;
            self.key = B64URL.encode(k.as_ref());
        }
        let der = B64URL.decode(&self.key).context("clé des alertes illisible")?;
        let k = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng).map_err(|_| anyhow!("clé des alertes illisible"))?;
        Ok((k, fresh))
    }

    fn put(&mut self, sub: Sub) {
        self.subs.retain(|x| x.endpoint != sub.endpoint);
        let user = sub.user.clone();
        self.subs.push(sub);
        while self.subs.iter().filter(|x| x.user == user).count() > MAX_PER_USER {
            let oldest = self.subs.iter().position(|x| x.user == user).unwrap_or(0);
            self.subs.remove(oldest);
        }
    }

    /// Retire les appareils voulus ; rend leurs noms.
    pub fn drop_where(&mut self, gone: impl Fn(&Sub) -> bool) -> Vec<String> {
        let (out, kept) = std::mem::take(&mut self.subs).into_iter().partition(|x| gone(x));
        self.subs = kept;
        let out: Vec<Sub> = out;
        out.into_iter().map(|x| x.client).collect()
    }
}

/// Services de notifications des navigateurs. Le serveur n'écrit à aucune autre adresse : un
/// abonnement inventé ne lui fait pas appeler n'importe qui (ni un appareil de la maison). Rend
/// l'adresse telle qu'elle sera appelée ; `None` : service inconnu, ou adresse inutilisable.
fn known_service(endpoint: &str) -> Option<String> {
    #[cfg(test)]
    if endpoint.starts_with("http://127.0.0.1:") {
        return Some(endpoint.to_string());
    }
    let u = url::Url::parse(endpoint).ok()?;
    let plain = u.scheme() == "https" && u.port().is_none() && u.username().is_empty() && u.password().is_none();
    let Some(url::Host::Domain(host)) = u.host() else { return None };
    let known = host == "fcm.googleapis.com" || [".push.apple.com", ".push.services.mozilla.com", ".notify.windows.com"].iter().any(|s| host.ends_with(s));
    // Une adresse que l'envoi refuserait serait réessayée en vain, à la place d'autres alertes.
    (plain && known && u.as_str().parse::<ureq::http::Uri>().is_ok()).then(|| u.to_string())
}

/// Clé publique (point P-256 non compressé) et secret d'un abonnement.
fn device_keys(p256dh: &str, auth: &str) -> Result<([u8; 65], [u8; 16])> {
    let point: [u8; 65] = B64URL.decode(p256dh.trim_end_matches('=')).ok().and_then(|b| b.try_into().ok()).context("clé de l'appareil illisible")?;
    let secret: [u8; 16] = B64URL.decode(auth.trim_end_matches('=')).ok().and_then(|b| b.try_into().ok()).context("secret de l'appareil illisible")?;
    Ok((point, secret))
}

// ---- Appels de l'app ------------------------------------------------------------------------

/// Clé du serveur et appareils prévenus du compte. `endpoint` : l'abonnement de l'appareil qui
/// demande, s'il en a un.
pub fn state(server: &Server, g: &Granted, endpoint: Option<&str>) -> Result<Value> {
    let endpoint = endpoint.and_then(known_service);
    let (public, devices, save) = server.auth.push_as(&g.session_hash, |b, user| -> Result<_> {
        let (key, mut save) = b.key()?;
        let mut devices = Vec::new();
        for s in b.subs.iter_mut().filter(|s| s.user == user) {
            let current = Some(&s.endpoint) == endpoint.as_ref();
            // Session rouverte sur le même appareil : c'est elle, désormais, qui le retire.
            if current && s.session != g.session_hash {
                s.session = g.session_hash.clone();
                save = true;
            }
            devices.push(json!({ "id": s.id, "client": s.client, "level": s.level, "current": current, "since": s.created, "last": s.last }));
        }
        Ok((B64URL.encode(key.public_key()), devices, save))
    })??;
    if save {
        server.auth.save()?;
    }
    Ok(json!({ "key": public, "devices": devices }))
}

/// Abonne l'appareil, ou change ce qu'il reçoit.
pub fn subscribe(server: &Server, g: &Granted, client: &str, k: Keys, level: Wanted) -> Result<Value> {
    let Some(endpoint) = Some(&k.endpoint).filter(|e| e.len() <= 1024).and_then(|e| known_service(e)) else {
        bail!("service de notifications inconnu : ce navigateur n'est pas pris en charge");
    };
    let (point, secret) = device_keys(&k.p256dh, &k.auth)?;
    // Une clé invalide se verrait seulement à la première alerte : autant le dire maintenant.
    encrypt(&point, &secret, b"{}")?;
    let known = server.auth.push_as(&g.session_hash, |b, user| {
        let old = b.subs.iter().find(|s| s.endpoint == endpoint && s.user == user).cloned();
        b.put(Sub {
            id: old.as_ref().map(|s| s.id.clone()).unwrap_or_else(|| hex::encode(rand::random::<[u8; 6]>())),
            user: user.to_string(),
            session: g.session_hash.clone(),
            client: client.to_string(),
            endpoint: endpoint.clone(),
            p256dh: B64URL.encode(point),
            auth: B64URL.encode(secret),
            level,
            created: old.as_ref().map(|s| s.created).unwrap_or_else(Utc::now),
            last: old.as_ref().and_then(|s| s.last),
        });
        old.is_some()
    })?;
    server.auth.save()?;
    let what = if known { "Alertes réglées" } else { "Alertes activées, app fermée comprise," };
    server.hub.log(Level::Info, Source::Security, "", format!("{what} sur « {client} » : {}", level.label()));
    state(server, g, Some(&endpoint))
}

/// Ne prévient plus un appareil du compte.
pub fn remove(server: &Server, g: &Granted, id: &str) -> Result<()> {
    let gone = server.auth.push_as(&g.session_hash, |b, user| b.drop_where(|s| s.user == user && s.id == id))?;
    let Some(name) = gone.first() else { bail!("cet appareil n'est plus dans la liste") };
    server.auth.save()?;
    server.hub.log(Level::Info, Source::Security, "", format!("Alertes arrêtées sur « {name} »"));
    Ok(())
}

/// Alerte d'essai : réussit quand le service de l'appareil l'a acceptée.
pub async fn test(server: &Arc<Server>, g: &Granted, id: &str) -> Result<()> {
    let Ok(_one) = TESTING.try_acquire() else { bail!("une alerte d'essai est déjà en route : réessaie dans quelques secondes") };
    let sub = server.auth.push_as(&g.session_hash, |b, user| b.subs.iter().find(|s| s.user == user && s.id == id).cloned())?.context("cet appareil n'est plus dans la liste")?;
    let note = Note { title: "Alerte d'essai".into(), body: "Cet appareil sera prévenu, même HomeSmart fermé.".into(), level: Level::Critical, at: Utc::now().timestamp_millis(), tag: "essai".into() };
    let (name, outcome) = (sub.client.clone(), send(server, &sub, &note).await);
    let said = match outcome {
        Outcome::Sent => {
            server.hub.log(Level::Info, Source::Security, "", format!("Alerte d'essai envoyée à « {name} »"));
            return Ok(());
        }
        Outcome::Gone | Outcome::Removed => "cet appareil n'est plus abonné : réactive les alertes".to_string(),
        Outcome::Refused(why) | Outcome::Later(why, _) => why,
    };
    server.hub.log(Level::Info, Source::Security, "", format!("Alerte d'essai pas partie vers « {name} » : {said}"));
    bail!("{said}")
}

// ---- Du journal aux appareils ---------------------------------------------------------------

/// Une notification.
#[derive(Clone, Debug, PartialEq)]
struct Note {
    title: String,
    body: String,
    level: Level,
    /// Heure de l'alerte, en millisecondes.
    at: i64,
    /// Deux notifications de même étiquette se remplacent.
    tag: String,
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut s: String = text.chars().take(max.saturating_sub(1)).collect();
    s.push('…');
    s
}

fn place(e: &Entry) -> &str {
    if e.device_name.is_empty() {
        e.source.label()
    } else {
        &e.device_name
    }
}

/// Notifications d'une rafale (la plus récente d'abord, comme le journal la rend) pour un appareil.
fn notes(batch: &[Entry], wanted: Wanted) -> Vec<Note> {
    let mut mine: Vec<&Entry> = batch.iter().filter(|e| wanted.takes(e.level)).collect();
    if mine.len() <= ONE_BY_ONE {
        return mine
            .iter()
            .rev()
            .map(|e| Note {
                title: cut(&if e.level == Level::Critical { format!("Urgence : {}", place(e)) } else { place(e).to_string() }, 80),
                body: cut(&e.message, MAX_BODY),
                level: e.level,
                at: e.at.timestamp_millis(),
                tag: format!("alerte-{}", e.id),
            })
            .collect();
    }
    let urgent = mine.iter().filter(|e| e.level == Level::Critical).count();
    let (count, newest) = (mine.len(), mine[0]);
    let (at, tag) = (newest.at.timestamp_millis(), format!("alerte-{}", newest.id));
    // Les urgences d'abord, et ce qui se passe dans la maison avant les connexions refusées (un inconnu
    // peut en provoquer autant qu'il veut) ; l'ordre du journal ensuite (le tri le garde).
    mine.sort_by_key(|e| (e.level != Level::Critical, e.source == Source::Security));
    let lines: Vec<String> = mine.iter().take(ONE_BY_ONE).map(|e| cut(&format!("{} : {}", place(e), e.message), MAX_BODY / ONE_BY_ONE)).collect();
    vec![Note {
        title: match urgent {
            0 => format!("{count} alertes"),
            1 => format!("{count} alertes, dont 1 urgence"),
            n => format!("{count} alertes, dont {n} urgences"),
        },
        body: lines.join("\n"),
        level: if urgent > 0 { Level::Critical } else { Level::Warning },
        at,
        tag,
    }]
}

/// Suit le journal et prévient les appareils, tant que le serveur tourne.
pub async fn run(server: Arc<Server>) {
    let mut rx = server.hub.events.subscribe();
    let mut last = server.hub.alert_stats(0).0;
    let mut sent: VecDeque<Instant> = VecDeque::new();
    loop {
        match rx.recv().await {
            Ok(Event::Alert(_)) | Err(RecvError::Lagged(_)) => {}
            Ok(_) => continue,
            Err(RecvError::Closed) => return,
        }
        let started = Instant::now();
        while sent.front().is_some_and(|t| started.duration_since(*t) > FLOOD_WINDOW) {
            sent.pop_front();
        }
        let flood = sent.len() >= FLOOD;
        // Laisse arriver le reste de la rafale ; une urgence abrège l'attente.
        let batch = loop {
            let fresh = server.hub.alerts_after(last);
            let worst = fresh.iter().map(|e| e.level).filter(|l| *l != Level::Info).max_by_key(|l| *l == Level::Critical);
            let wait = match worst {
                None => Duration::ZERO,
                Some(Level::Critical) if flood => GATHER_FLOOD_CRITICAL,
                Some(_) if flood => GATHER_FLOOD,
                Some(_) => GATHER,
            };
            if started.elapsed() >= wait {
                break fresh;
            }
            tokio::select! {
                _ = tokio::time::sleep_until(started + wait) => {}
                e = rx.recv() => if matches!(e, Err(RecvError::Closed)) { return },
            }
        };
        last = batch.iter().map(|e| e.id).max().unwrap_or(last).max(last);
        let mail: Vec<(Sub, Note)> = server.auth.push_targets().into_iter().flat_map(|s| notes(&batch, s.level).into_iter().map(move |n| (s.clone(), n))).collect();
        if !mail.is_empty() {
            sent.push_back(Instant::now());
            tokio::spawn(deliver(server.clone(), mail));
        }
    }
}

/// Premier envoi à tous ; ceux qui n'ont pas pu partir sont réessayés à part.
async fn deliver(server: Arc<Server>, mail: Vec<(Sub, Note)>) {
    let done = futures::future::join_all(mail.into_iter().map(|(sub, note)| {
        let server = server.clone();
        async move {
            let r = send(&server, &sub, &note).await;
            (sub, note, r)
        }
    }))
    .await;
    let mut names: Vec<String> = Vec::new();
    for (sub, note, outcome) in done {
        match outcome {
            Outcome::Sent => {
                let name = format!("« {} »", sub.client);
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            Outcome::Later(why, wait) => {
                let server = server.clone();
                match if note.level == Level::Critical { &WAITING_CRITICAL } else { &WAITING }.try_acquire() {
                    Ok(slot) => drop(tokio::spawn(async move {
                        retry(&server, sub, note, why, wait).await;
                        drop(slot);
                    })),
                    Err(_) => lost(&server, &sub, &note, &format!("{why} ; trop d'alertes déjà en attente")),
                }
            }
            other => finish(&server, &sub, &note, other),
        }
    }
    if !names.is_empty() {
        server.hub.log(Level::Info, Source::System, "", format!("Alerte envoyée à {}", names.join(", ")));
    }
}

async fn retry(server: &Arc<Server>, sub: Sub, note: Note, mut why: String, mut asked: Option<Duration>) {
    for pause in RETRIES {
        tokio::time::sleep(asked.unwrap_or(pause).clamp(pause, Duration::from_secs(3600))).await;
        match send(server, &sub, &note).await {
            Outcome::Later(w, a) => (why, asked) = (w, a),
            Outcome::Sent => {
                server.hub.log(Level::Info, Source::System, "", format!("Alerte envoyée en retard à « {} » (« {} »)", sub.client, note.title));
                return;
            }
            other => return finish(server, &sub, &note, other),
        }
    }
    lost(server, &sub, &note, &why);
}

fn finish(server: &Server, sub: &Sub, note: &Note, outcome: Outcome) {
    match outcome {
        Outcome::Gone => server.hub.log(Level::Info, Source::System, "", format!("« {} » n'est plus abonné aux alertes (app retirée, ou notifications coupées sur l'appareil) : retiré de la liste", sub.client)),
        Outcome::Refused(why) => lost(server, sub, note, &why),
        Outcome::Sent | Outcome::Removed | Outcome::Later(..) => {}
    }
}

/// Toujours en `Info` : un avertissement repartirait lui-même en alerte.
fn lost(server: &Server, sub: &Sub, note: &Note, why: &str) {
    server.hub.log(Level::Info, Source::System, "", format!("Alerte pas partie vers « {} » (« {} ») : {why}", sub.client, note.title));
}

// ---- Envoi ----------------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Outcome {
    Sent,
    /// L'abonnement n'existe plus : retiré.
    Gone,
    /// Retiré ici entre-temps (session fermée, alertes coupées) : rien n'est parti.
    Removed,
    /// Refus que rien ne changera.
    Refused(String),
    /// À réessayer, après le délai demandé s'il y en a un.
    Later(String, Option<Duration>),
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(!cfg!(test))
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent("HomeSmart")
            .build()
            .into()
    })
}

/// Un envoi, chiffré et signé pour cet appareil. Retire l'abonnement s'il n'existe plus.
async fn send(server: &Arc<Server>, sub: &Sub, note: &Note) -> Outcome {
    let Ok(_slot) = if note.level == Level::Critical { &SENDING_CRITICAL } else { &SENDING }.acquire().await else { return Outcome::Refused("serveur en cours d'arrêt".into()) };
    // Regardé maintenant, et pas à l'arrivée de l'alerte : la file peut avoir duré des minutes.
    if !server.auth.push_targets().iter().any(|s| s.id == sub.id && s.endpoint == sub.endpoint) {
        return Outcome::Removed;
    }
    let ready = (|| {
        let (key, fresh) = server.auth.push(|b| b.key())?;
        if fresh {
            server.auth.save()?;
        }
        prepare(&key, sub, note, Utc::now().timestamp())
    })();
    let (authorization, body) = match ready {
        Ok(r) => r,
        Err(e) => return Outcome::Refused(format!("{e:#}")),
    };
    let (endpoint, critical) = (sub.endpoint.clone(), note.level == Level::Critical);
    let outcome = tokio::task::spawn_blocking(move || post(&endpoint, &authorization, critical, &body)).await.unwrap_or_else(|_| Outcome::Refused("envoi interrompu".into()));
    match outcome {
        Outcome::Sent => {
            // Heure affichée dans l'app ; écrite avec le reste au prochain enregistrement.
            server.auth.push(|b| b.subs.iter_mut().filter(|s| s.id == sub.id).for_each(|s| s.last = Some(Utc::now())));
        }
        Outcome::Gone => {
            server.auth.push(|b| b.drop_where(|s| s.id == sub.id && s.endpoint == sub.endpoint));
            if let Err(e) = server.auth.save() {
                tracing::error!("comptes du serveur : {e:#}");
            }
        }
        _ => {}
    }
    outcome
}

fn post(endpoint: &str, authorization: &str, critical: bool, body: &[u8]) -> Outcome {
    // Appareil éteint : le service garde l'alerte un jour (une urgence), quatre heures (le reste).
    let (urgency, ttl) = if critical { ("high", "86400") } else { ("normal", "14400") };
    let sent = agent()
        .post(endpoint)
        .header("Authorization", authorization)
        .header("Content-Encoding", "aes128gcm")
        .header("Content-Type", "application/octet-stream")
        .header("TTL", ttl)
        .header("Urgency", urgency)
        .send(body);
    let mut r = match sent {
        Ok(r) => r,
        Err(_) => return Outcome::Later("service de notifications injoignable (Internet coupé ?)".into(), None),
    };
    let status = r.status().as_u16();
    match status {
        200..=299 => Outcome::Sent,
        404 | 410 => Outcome::Gone,
        429 | 500..=599 => {
            let asked = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
            Outcome::Later(format!("le service de notifications est occupé (réponse {status})"), asked.map(|s| Duration::from_secs(s.min(3600))))
        }
        _ => {
            let said = r.body_mut().with_config().limit(2048).read_to_vec().unwrap_or_default();
            let said: String = String::from_utf8_lossy(&said).chars().filter(|c| !c.is_control()).take(120).collect();
            Outcome::Refused(format!("refusée par le service de notifications (réponse {status}) {said}").trim_end().to_string())
        }
    }
}

/// En-tête d'autorisation et message chiffré.
fn prepare(key: &EcdsaKeyPair, sub: &Sub, note: &Note, now: i64) -> Result<(String, Vec<u8>)> {
    let (point, secret) = device_keys(&sub.p256dh, &sub.auth)?;
    let level = if note.level == Level::Critical { "critical" } else { "warning" };
    let text = json!({ "title": note.title, "body": note.body, "level": level, "at": note.at, "tag": note.tag }).to_string();
    let origin = url::Url::parse(&sub.endpoint).context("adresse de l'abonnement")?.origin().ascii_serialization();
    Ok((vapid(key, &origin, now)?, encrypt(&point, &secret, text.as_bytes())?))
}

/// Signature du serveur (RFC 8292), valable 12 h pour ce seul service.
fn vapid(key: &EcdsaKeyPair, origin: &str, now: i64) -> Result<String> {
    let part = |v: Value| B64URL.encode(v.to_string());
    let claim = format!("{}.{}", part(json!({ "typ": "JWT", "alg": "ES256" })), part(json!({ "aud": origin, "exp": now + 12 * 3600, "sub": CONTACT })));
    let sig = key.sign(&SystemRandom::new(), claim.as_bytes()).map_err(|_| anyhow!("signature de l'alerte impossible"))?;
    Ok(format!("vapid t={claim}.{}, k={}", B64URL.encode(sig), B64URL.encode(key.public_key())))
}

/// Chiffre pour un appareil (RFC 8291) : une clé neuve par message.
fn encrypt(device: &[u8; 65], secret: &[u8; 16], text: &[u8]) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let failed = |_| anyhow!("chiffrement de l'alerte impossible");
    let mine = EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(failed)?;
    let public = mine.compute_public_key().map_err(failed)?;
    let mut salt = [0u8; 16];
    rng.fill(&mut salt).map_err(failed)?;
    let mut padded = text.to_vec();
    padded.push(2); // fin du texte, puis remplissage
    padded.resize(padded.len().max(PADDED), 0);
    agree_ephemeral(mine, &UnparsedPublicKey::new(&ECDH_P256, device), |shared| seal(shared, device, public.as_ref(), secret, &salt, padded)).map_err(|_| anyhow!("clé de l'appareil invalide"))?
}

fn hkdf(salt: &[u8], input: &[u8], info: &[u8]) -> [u8; 32] {
    let prk = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, salt), input);
    let mut out = [0u8; 32];
    out.copy_from_slice(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, prk.as_ref()), &[info, &[1]].concat()).as_ref());
    out
}

/// Le message complet (RFC 8188, un seul bloc). `padded` finit par 2 et son remplissage.
fn seal(shared: &[u8], device: &[u8], public: &[u8], secret: &[u8], salt: &[u8; 16], mut padded: Vec<u8>) -> Result<Vec<u8>> {
    let input = hkdf(secret, shared, &[b"WebPush: info\0", device, public].concat());
    let key = hkdf(salt, &input, b"Content-Encoding: aes128gcm\0");
    let nonce = hkdf(salt, &input, b"Content-Encoding: nonce\0");
    let sealing = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key[..16]).map_err(|_| anyhow!("clé du message"))?);
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce[..12]).map_err(|_| anyhow!("message"))?;
    sealing.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut padded).map_err(|_| anyhow!("message trop long"))?;
    let mut out = Vec::with_capacity(86 + padded.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&4096u32.to_be_bytes());
    out.push(public.len() as u8);
    out.extend_from_slice(public);
    out.extend_from_slice(&padded);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::noise::Dice;

    fn b(s: &str) -> Vec<u8> {
        B64URL.decode(s).unwrap()
    }

    const DEVICE: &str = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const SECRET: &str = "BTBZMqHH6r4Tts7J_aSIgg";

    /// L'exemple complet de la RFC 8291 (annexe A) : mêmes clés, même message chiffré.
    #[test]
    fn rfc_8291_example() {
        let mut text = b"When I grow up, I want to be a watermelon".to_vec();
        text.push(2);
        let public = b("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8");
        let salt: [u8; 16] = b("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let out = seal(&b("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs"), &b(DEVICE), &public, &b(SECRET), &salt, text).unwrap();
        assert_eq!(
            B64URL.encode(out),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn every_message_has_the_same_size_and_its_own_key() {
        let (point, secret) = device_keys(DEVICE, SECRET).unwrap();
        let one = encrypt(&point, &secret, b"{}").unwrap();
        let two = encrypt(&point, &secret, "é".repeat(700).as_bytes()).unwrap();
        assert_eq!((one.len(), two.len()), (86 + PADDED + 16, 86 + PADDED + 16));
        assert!(one.len() < 4096);
        assert_ne!(one[..86], encrypt(&point, &secret, b"{}").unwrap()[..86]);
        // Un point qui n'est pas sur la courbe est refusé.
        let mut bad = point;
        bad[64] ^= 1;
        assert!(encrypt(&bad, &secret, b"{}").is_err());
    }

    #[test]
    fn vapid_is_signed_for_one_service() {
        let (key, fresh) = Book::default().key().unwrap();
        assert!(fresh);
        let h = vapid(&key, "https://web.push.apple.com", 1_700_000_000).unwrap();
        let (t, k) = h.strip_prefix("vapid t=").unwrap().split_once(", k=").unwrap();
        let (claim, sig) = t.rsplit_once('.').unwrap();
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, b(k)).verify(claim.as_bytes(), &b(sig)).unwrap();
        let c: Value = serde_json::from_slice(&b(claim.split_once('.').unwrap().1)).unwrap();
        assert_eq!((c["aud"].as_str(), c["exp"].as_i64()), (Some("https://web.push.apple.com"), Some(1_700_043_200)));
        assert!(!c["sub"].as_str().unwrap().contains('@'));
    }

    /// Le serveur n'écrit qu'aux services des navigateurs.
    #[test]
    fn only_browser_services() {
        for ok in ["https://web.push.apple.com/abc", "https://fcm.googleapis.com/fcm/send/x", "https://updates.push.services.mozilla.com/wpush/v2/x", "https://wns2-par02p.notify.windows.com/w/?token=x"] {
            assert_eq!(known_service(ok).as_deref(), Some(ok));
        }
        for bad in [
            "http://web.push.apple.com/abc",
            "https://192.168.1.1/",
            "https://evil.example/",
            "https://push.apple.com.evil.example/",
            "https://evilpush.apple.com/",
            "https://web.push.apple.com:8443/",
            "https://a@web.push.apple.com/",
            "https://fcm.googleapis.com@evil.example/",
            "https://fcm.googleapis.com.evil.example/",
            "https://[::1]/",
            "ftp://fcm.googleapis.com/",
            "",
        ] {
            assert_eq!(known_service(bad), None, "{bad}");
        }
        // Gardée telle qu'elle sera appelée : jamais une adresse que l'envoi refuserait ensuite.
        for odd in ["https://fcm.googleapis.com/a b", "https://FCM.googleapis.com/a`b", "https://fcm.googleapis.com/\"é\\|"] {
            if let Some(kept) = known_service(odd) {
                assert!(kept.parse::<ureq::http::Uri>().is_ok() && known_service(&kept).as_ref() == Some(&kept), "{kept}");
            }
        }
        assert_eq!(known_service("https://fcm.googleapis.com/a b").as_deref(), Some("https://fcm.googleapis.com/a%20b"));
    }

    /// Clés et adresses abîmées : refusées, sans arrêter le serveur.
    #[test]
    fn damaged_subscriptions_are_refused() {
        let mut dice = Dice::new();
        for _ in 0..2000 {
            let (p, a) = (dice.bytes(90), dice.bytes(30));
            if let Ok((point, secret)) = device_keys(&B64URL.encode(&p), &B64URL.encode(&a)) {
                let _ = encrypt(&point, &secret, b"{}");
            }
            let _ = device_keys(&String::from_utf8_lossy(&p), &String::from_utf8_lossy(&a));
            let _ = known_service(&format!("https://{}", String::from_utf8_lossy(&p)));
        }
        for first in 0..=255u8 {
            let mut point = [7u8; 65];
            point[0] = first;
            assert!(encrypt(&point, &[0; 16], b"{}").is_err());
        }
    }

    fn entry(id: u64, level: Level, name: &str, message: &str) -> Entry {
        let mut e = Entry::new(level, Source::Vision, "x", name, message);
        e.id = id;
        e
    }

    #[test]
    fn a_few_alerts_one_by_one_a_burst_in_one() {
        let crit = entry(2, Level::Critical, "Caméra Salon", "Chute détectée");
        let warn = entry(3, Level::Warning, "", "Consommation anormale");
        let info = entry(4, Level::Info, "Lampe", "Allumée");
        let few = [info, warn.clone(), crit.clone()];
        let all = notes(&few, Wanted::Warning);
        assert_eq!(all.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(), ["Urgence : Caméra Salon", "Vision IA"], "dans l'ordre où c'est arrivé, sans les simples actions");
        assert_eq!(notes(&few, Wanted::Critical).len(), 1);
        let burst: Vec<Entry> = (10..20).rev().map(|i| entry(i, Level::Warning, "Prise", &format!("hors ligne {i}"))).chain([crit]).collect();
        let one = notes(&burst, Wanted::Warning);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].title, "11 alertes, dont 1 urgence");
        assert!(one[0].body.starts_with("Caméra Salon : Chute détectée\nPrise : hors ligne 19\n"), "{}", one[0].body);
        assert_eq!((one[0].level, one[0].tag.as_str()), (Level::Critical, "alerte-19"));
        // Une attaque sur les connexions ne cache pas ce qui se passe dans la maison.
        let attack = (30..40).rev().map(|i| Entry { source: Source::Security, ..entry(i, Level::Critical, "", "adresse bloquée") });
        let burst: Vec<Entry> = attack.chain([entry(2, Level::Critical, "Caméra Salon", "Chute détectée")]).collect();
        assert!(notes(&burst, Wanted::Critical)[0].body.starts_with("Caméra Salon : Chute détectée\n"));
        assert!(notes(&[], Wanted::Warning).is_empty());
    }

    /// La plus longue notification tient dans le message chiffré, même tout en caractères rares.
    #[test]
    fn the_longest_note_fits() {
        let long = "\u{1F6A8}\"".repeat(2000);
        let batch: Vec<Entry> = (0..9).map(|i| entry(i, Level::Critical, &long, &long)).collect();
        let (key, _) = Book::default().key().unwrap();
        let sub = sub("a", "https://web.push.apple.com/x");
        for n in notes(&batch, Wanted::Critical).iter().chain(&notes(&batch[..1], Wanted::Critical)) {
            let (_, body) = prepare(&key, &sub, n, 0).unwrap();
            assert!(body.len() <= 4096, "{}", body.len());
        }
    }

    fn sub(id: &str, endpoint: &str) -> Sub {
        Sub { id: id.into(), user: "admin".into(), session: "s".into(), client: id.into(), endpoint: endpoint.into(), p256dh: DEVICE.into(), auth: SECRET.into(), level: Wanted::Critical, created: Utc::now(), last: None }
    }

    #[test]
    fn the_list_stays_short() {
        let mut book = Book::default();
        for i in 0..30 {
            book.put(sub(&i.to_string(), &format!("https://web.push.apple.com/{i}")));
        }
        assert_eq!((book.subs.len(), book.subs[0].id.as_str()), (MAX_PER_USER, "10"));
        // Même appareil : remplacé, pas ajouté.
        book.put(sub("neuf", "https://web.push.apple.com/29"));
        assert_eq!(book.subs.len(), MAX_PER_USER);
        assert_eq!(book.drop_where(|s| s.id == "neuf"), ["neuf"]);
    }

    /// Faux service : une réponse par connexion ; rend ce qu'il a reçu.
    fn service(answers: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<Vec<u8>>>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://127.0.0.1:{}/envoi", l.local_addr().unwrap().port());
        let t = std::thread::spawn(move || {
            answers
                .into_iter()
                .map(|a| {
                    let (mut c, _) = l.accept().unwrap();
                    let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                    while got.len() < 86 + PADDED + 16 || !got.windows(4).any(|w| w == b"\r\n\r\n") || got.len() - got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() - 4 < 86 + PADDED + 16 {
                        let n = c.read(&mut buf).unwrap();
                        assert!(n > 0, "coupé");
                        got.extend_from_slice(&buf[..n]);
                    }
                    c.write_all(format!("HTTP/1.1 {a}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
                    got
                })
                .collect()
        });
        (at, t)
    }

    #[test]
    fn answers_of_the_service() {
        let (at, t) = service(vec!["201 Created", "410 Gone", "404 Not Found", "403 Forbidden", "503 Busy\r\nRetry-After: 40", "429 Slow\r\nRetry-After: 999999", "302 Found\r\nLocation: http://127.0.0.1:1/"]);
        let body = vec![1u8; 86 + PADDED + 16];
        let said = || post(&at, "vapid t=a, k=b", true, &body);
        assert_eq!(said(), Outcome::Sent);
        assert_eq!(said(), Outcome::Gone);
        assert_eq!(said(), Outcome::Gone);
        assert!(matches!(said(), Outcome::Refused(w) if w.contains("403")));
        assert!(matches!(said(), Outcome::Later(_, Some(d)) if d.as_secs() == 40));
        assert!(matches!(said(), Outcome::Later(_, Some(d)) if d.as_secs() == 3600), "délai borné");
        assert!(matches!(said(), Outcome::Refused(_)), "une redirection n'est pas suivie");
        let got = t.join().unwrap();
        let head = String::from_utf8_lossy(&got[0][..got[0].windows(4).position(|w| w == b"\r\n\r\n").unwrap()]).to_lowercase();
        for h in ["post /envoi", "authorization: vapid t=a, k=b", "content-encoding: aes128gcm", "ttl: 86400", "urgency: high"] {
            assert!(head.contains(h), "{h} dans {head}");
        }
        assert!(matches!(post("http://127.0.0.1:1/", "x", false, &body), Outcome::Later(_, None)));
    }

    /// Du journal à l'appareil : une alerte arrive chiffrée, lisible par lui seul ; les alertes d'un
    /// appareil s'arrêtent avec sa session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_alert_reaches_the_device() {
        use crate::server::{auth::Origin, ServerPaths, ServerSettings};
        let dir = std::env::temp_dir().join(format!("hs-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hub = crate::hub::Hub::new(dir.join("homesmart.json")).unwrap();
        let paths = ServerPaths { data: dir.clone(), settings: dir.join("server.json"), logs: dir.clone() };
        let server = Server::new(hub.clone(), ServerSettings::default(), paths, false).unwrap();
        tokio::spawn(run(server.clone()));

        let phone = server.auth.login("admin", "admin", None, &Origin::local("HomeSmart Web (iPhone)"), true, false).await.unwrap();
        let tablet = server.auth.login("admin", "admin", None, &Origin::local("HomeSmart Web (iPad)"), true, false).await.unwrap();
        let mine = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = mine.compute_public_key().unwrap();
        let (at, received) = service(vec!["201 Created"]);
        let keys = |endpoint: &str| Keys { endpoint: endpoint.into(), p256dh: B64URL.encode(public.as_ref()), auth: SECRET.into() };
        let said = subscribe(&server, &phone, "HomeSmart Web (iPhone)", keys(&at), Wanted::Critical).unwrap();
        assert_eq!((said["devices"].as_array().unwrap().len(), said["devices"][0]["current"].as_bool()), (1, Some(true)));
        assert_eq!(B64URL.decode(said["key"].as_str().unwrap()).unwrap().len(), 65);
        assert!(subscribe(&server, &phone, "x", keys("https://192.168.1.1/x"), Wanted::Critical).is_err());

        // Une action et un avertissement : rien pour cet appareil. Une urgence : prévenu.
        tokio::time::sleep(Duration::from_millis(100)).await;
        hub.log(Level::Info, Source::User, "", "Lampe allumée");
        hub.log(Level::Warning, Source::System, "", "Caméra hors ligne");
        hub.log(Level::Critical, Source::Vision, "", "Chute détectée dans le salon");
        let got = tokio::task::spawn_blocking(move || received.join().unwrap()).await.unwrap().remove(0);
        let body = &got[got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4..];
        let shared = agree_ephemeral(mine, &UnparsedPublicKey::new(&ECDH_P256, &body[21..86]), |s| s.to_vec()).unwrap();
        let input = hkdf(&b(SECRET), &shared, &[b"WebPush: info\0", public.as_ref(), &body[21..86]].concat());
        let (key, nonce) = (hkdf(&body[..16], &input, b"Content-Encoding: aes128gcm\0"), hkdf(&body[..16], &input, b"Content-Encoding: nonce\0"));
        let mut text = body[86..].to_vec();
        let open = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key[..16]).unwrap());
        let text = open.open_in_place(aead::Nonce::try_assume_unique_for_key(&nonce[..12]).unwrap(), aead::Aad::empty(), &mut text).unwrap();
        let end = text.iter().rposition(|c| *c == 2).unwrap();
        let note: Value = serde_json::from_slice(&text[..end]).unwrap();
        assert_eq!((note["title"].as_str(), note["body"].as_str(), note["level"].as_str()), (Some("Urgence : Vision IA"), Some("Chute détectée dans le salon"), Some("critical")));
        let t0 = std::time::Instant::now();
        while !hub.alerts_after(0).iter().any(|e| e.message == "Alerte envoyée à « HomeSmart Web (iPhone) »") {
            assert!(t0.elapsed() < Duration::from_secs(10), "envoi noté au journal");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Enregistré avec les comptes, relu à l'identique ; l'heure du dernier envoi est là.
        assert!(state(&server, &phone, Some(&at)).unwrap()["devices"][0]["last"].is_string());
        // Identifiants changés depuis le téléphone : la tablette n'est plus prévenue, lui si.
        subscribe(&server, &tablet, "HomeSmart Web (iPad)", keys("https://web.push.apple.com/ipad"), Wanted::Warning).unwrap();
        server.auth.change_credentials("admin", "admin", "maison", "Cheval-Batterie-42", &phone.session_hash, &Origin::local("x")).await.unwrap();
        assert_eq!(server.auth.push_targets().iter().map(|s| (s.user.as_str(), s.client.as_str())).collect::<Vec<_>>(), [("maison", "HomeSmart Web (iPhone)")]);
        // Même appareil, nouvelle session : c'est elle qui compte ; l'ancienne, révoquée, n'arrête rien.
        let again = server.auth.login("maison", "Cheval-Batterie-42", None, &Origin::local("HomeSmart Web (iPhone)"), true, false).await.unwrap();
        assert_eq!(state(&server, &again, Some(&at)).unwrap()["devices"][0]["current"], true);
        server.auth.revoke("maison", &phone.short(), &Origin::local("x")).unwrap();
        assert_eq!(server.auth.push_targets().len(), 1);
        let (kept, told) = (server.auth.push_targets()[0].clone(), Note { title: "x".into(), body: "x".into(), level: Level::Critical, at: 0, tag: "x".into() });
        server.auth.logout(&again.session_hash, &Origin::local("x"));
        assert!(server.auth.push_targets().is_empty());
        // Encore dans la file quand la session s'est fermée : rien ne part.
        assert_eq!(send(&server, &kept, &told).await, Outcome::Removed);
        // Son canal est peut-être encore ouvert : il n'abonne, ne lit et ne retire plus rien.
        assert!(subscribe(&server, &again, "x", keys(&at), Wanted::Warning).is_err());
        assert!(state(&server, &again, None).is_err() && remove(&server, &again, "x").is_err() && test(&server, &again, "x").await.is_err());
        assert!(server.auth.push(|b| b.subs.is_empty()));
        assert!(hub.alerts_after(0).iter().any(|e| e.message == "Alertes arrêtées sur « HomeSmart Web (iPhone) » : session fermée"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
