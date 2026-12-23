//! Freebox (box Internet de Free) : API locale officielle, Freebox OS (https://dev.freebox.fr/sdk/os/).
//!
//! Ce module a été écrit d'après cette documentation. Les appels sont bloquants (à lancer hors du
//! moteur tokio) ; `crate::hub` s'occupe du rythme des lectures et du journal.
//!
//! **Accès.** L'application demande un jeton (`login/authorize`), à accepter sur l'écran de la
//! Freebox. Ce jeton ne circule plus ensuite : chaque session s'ouvre avec
//! `HMAC-SHA1(jeton, défi de la box)`. Lire est toujours permis ; couper le Wi-Fi ou redémarrer la
//! box demande en plus la permission « Modification des réglages de la Freebox », à donner dans
//! Freebox OS.
//!
//! **Où va le jeton.** Uniquement vers `https://mafreebox.freebox.fr`, dont le certificat doit être
//! signé par les autorités racines de Free (`racines.pem`) : une autre machine qui répondrait à ce
//! nom est refusée. La seule exception est la Freebox simulée, sur `127.0.0.1` (démo et essais).

pub mod sim;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Nom de la box sur le réseau de ses abonnés (fixe, et porté par son certificat).
const HOST: &str = "mafreebox.freebox.fr";
/// Autorités racines de Free (publiques, données par la documentation).
const ROOTS: &str = include_str!("racines.pem");
/// Identité de HomeSmart auprès de la box (Freebox OS › Gestion des accès › Applications).
const APP_ID: &str = "org.homesmart.hub";
const APP_NAME: &str = "HomeSmart";
/// Version de l'API pour laquelle ce module est écrit ; une box plus ancienne donne la sienne.
const API_MAX: u32 = 16;
/// Où donner la permission de modifier les réglages.
pub const WHERE_RIGHTS: &str = "Freebox OS › Paramètres de la Freebox › Gestion des accès › Applications › HomeSmart";

/// La Freebox associée (une seule par maison).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct FreeboxConfig {
    /// Modèle annoncé, pour l'afficher avant la première lecture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Freebox simulée sur ce port de `127.0.0.1` ; absent : la vraie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sim_port: Option<u16>,
    /// Jeton d'application. Rangé dans les secrets, pas dans `homesmart.json`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
}

// ---- Ce que l'on lit ---------------------------------------------------------------------------------

/// Connexion à Internet.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Connection {
    pub up: bool,
    /// `up`, `going_up`, `going_down`, `down`.
    pub state: String,
    /// `ftth`, `xdsl`, `ethernet`, `backup_4g`, `kit_5g`…
    pub media: String,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Option<String>,
    /// Débit en cours, en octets par seconde.
    pub rate_down: u64,
    pub rate_up: u64,
    /// Débit possible de la ligne, en bits par seconde.
    pub bandwidth_down: u64,
    pub bandwidth_up: u64,
    /// Octets échangés depuis la dernière connexion.
    pub bytes_down: u64,
    pub bytes_up: u64,
}

impl Connection {
    /// Type d'accès, en clair.
    pub fn media_label(&self) -> &str {
        match self.media.as_str() {
            "ftth" => "Fibre",
            "xdsl" => "ADSL / VDSL",
            "ethernet" => "Ethernet",
            "backup_4g" => "Secours 4G",
            "kit_5g" => "5G",
            _ => "Connexion",
        }
    }
}

/// Mesure nommée par la box (température en °C, ventilateur en tours par minute).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Reading {
    pub name: String,
    pub value: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct System {
    pub model: String,
    pub firmware: String,
    pub uptime_s: u64,
    pub temps: Vec<Reading>,
    pub fans: Vec<Reading>,
}

/// Wi-Fi de la box, dans son ensemble.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Wifi {
    pub enabled: bool,
    /// Coupé en ce moment par sa programmation horaire (Freebox OS).
    #[serde(default)]
    pub planned_off: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Partition {
    pub label: String,
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Disk {
    pub id: i64,
    pub name: String,
    pub total: u64,
    #[serde(default)]
    pub temp: Option<i64>,
    pub partitions: Vec<Partition>,
}

/// Appareil vu par la box sur le réseau de la maison (câble ou Wi-Fi).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LanDevice {
    pub id: String,
    pub name: String,
    /// `smartphone`, `workstation`, `television`… (vocabulaire de la box).
    pub kind: String,
    pub vendor: String,
    #[serde(default)]
    pub ip: Option<String>,
    pub mac: String,
    pub active: bool,
    /// Dernier signe de vie (secondes Unix) ; absent tant que l'appareil est connecté.
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// Première fois vu par la box (secondes Unix), si elle le sait.
    #[serde(default)]
    pub first_seen: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    Missed,
    Accepted,
    Outgoing,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PhoneCall {
    pub id: i64,
    pub kind: CallKind,
    /// Secondes Unix.
    pub at: i64,
    pub number: String,
    pub name: String,
    pub duration_s: u64,
    /// Pas encore consulté.
    pub new: bool,
}

/// Permissions données à HomeSmart dans Freebox OS.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct Rights {
    /// Modifier les réglages : Wi-Fi, redémarrage.
    pub settings: bool,
    /// Lire le journal d'appels.
    pub calls: bool,
}

/// Réponse à la demande d'association.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Pending,
    Granted,
    Denied,
    Timeout,
    /// Demande inconnue de la box (jeton déjà retiré).
    Unknown,
}

// ---- Erreurs ------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Pas de réponse, ou pas d'une vraie Freebox.
    Unreachable(String),
    /// La box répond, mais refuse (`error_code` de son API, message en français).
    Refused { code: String, msg: String },
}

impl Error {
    fn refused(code: &str) -> Error {
        Error::Refused { code: code.into(), msg: String::new() }
    }

    pub fn code(&self) -> &str {
        match self {
            Error::Refused { code, .. } => code,
            Error::Unreachable(_) => "",
        }
    }

    /// Le jeton ne vaut plus rien : il faut associer de nouveau.
    pub fn revoked(&self) -> bool {
        self.code() == "invalid_token"
    }

    /// Refus qui concerne tout l'accès, pas seulement la lecture demandée.
    pub fn whole_access(&self) -> bool {
        matches!(self, Error::Unreachable(_)) || matches!(self.code(), "auth_required" | "invalid_token" | "pending_token" | "ratelimited" | "apps_denied" | "denied_from_external_ip")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Error::Refused { code, msg } = self else {
            let Error::Unreachable(why) = self else { unreachable!() };
            return f.write_str(why);
        };
        match code.as_str() {
            "auth_required" => f.write_str("la Freebox a refusé la session"),
            "invalid_token" => f.write_str("l'accès de HomeSmart a été retiré dans Freebox OS : associe de nouveau la Freebox"),
            "pending_token" => f.write_str("la demande n'a pas encore été acceptée sur l'écran de la Freebox"),
            "insufficient_rights" => write!(f, "permission manquante : à donner dans {WHERE_RIGHTS}"),
            "denied_from_external_ip" => f.write_str("le serveur HomeSmart n'est pas sur le réseau de la Freebox"),
            "ratelimited" => f.write_str("trop d'essais refusés : la Freebox demande d'attendre un peu"),
            "new_apps_denied" => f.write_str("la Freebox refuse les nouvelles applications : à permettre dans Freebox OS › Paramètres de la Freebox › Gestion des accès"),
            "apps_denied" => f.write_str("la Freebox refuse l'accès des applications : à permettre dans Freebox OS › Paramètres de la Freebox › Gestion des accès"),
            "nodev" => f.write_str("Freebox en mode bridge : c'est ton routeur qui connaît les appareils du réseau, pas elle"),
            _ if !msg.is_empty() => write!(f, "la Freebox répond : {msg}"),
            _ => write!(f, "la Freebox refuse ({code})"),
        }
    }
}

impl std::error::Error for Error {}

type Res<T> = Result<T, Error>;

// ---- Client -------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Verb {
    Get,
    Post,
    Put,
}

/// Accès à la box. Une session à la fois, renouvelée quand elle expire.
pub struct Client {
    base: String,
    agent: ureq::Agent,
    token: String,
    /// Préfixe des appels (`…/api/v16`), lu une fois sur `/api_version`.
    api: OnceLock<String>,
    session: Mutex<Option<String>>,
    rights: Mutex<Rights>,
}

impl Client {
    /// `sim_port` : Freebox simulée de `127.0.0.1` ; sinon la vraie.
    pub fn new(sim_port: Option<u16>, token: &str) -> Client {
        match sim_port {
            Some(p) => Client::at(format!("http://127.0.0.1:{p}"), token),
            None => Client::at(format!("https://{HOST}"), token),
        }
    }

    fn at(base: String, token: &str) -> Client {
        use ureq::tls::{parse_pem, PemItem, RootCerts, TlsConfig};
        let roots: Vec<_> = parse_pem(ROOTS.as_bytes()).filter_map(|i| if let Ok(PemItem::Certificate(c)) = i { Some(c) } else { None }).collect();
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(4)))
            .timeout_global(Some(Duration::from_secs(8)))
            .http_status_as_error(false)
            // Ni proxy de l'environnement ni redirection : la box répond elle-même.
            .proxy(None)
            .max_redirects(0)
            .https_only(base.starts_with("https:"))
            .user_agent(concat!("HomeSmart/", env!("CARGO_PKG_VERSION")))
            .tls_config(TlsConfig::builder().root_certs(RootCerts::from(roots)).build())
            .build()
            .into();
        Client { base, agent, token: token.to_string(), api: OnceLock::new(), session: Mutex::default(), rights: Mutex::default() }
    }

    fn send(&self, verb: Verb, url: &str, body: Option<&Value>, session: Option<&str>) -> Res<Value> {
        const APP_AUTH: &str = "X-Fbx-App-Auth";
        let answer = match verb {
            Verb::Get => {
                let mut r = self.agent.get(url);
                if let Some(s) = session {
                    r = r.header(APP_AUTH, s);
                }
                r.call()
            }
            Verb::Post | Verb::Put => {
                let mut r = if matches!(verb, Verb::Post) { self.agent.post(url) } else { self.agent.put(url) };
                if let Some(s) = session {
                    r = r.header(APP_AUTH, s);
                }
                match body {
                    Some(b) => r.send_json(b),
                    None => r.send_empty(),
                }
            }
        };
        let mut resp = answer.map_err(unreachable_because)?;
        let status = resp.status().as_u16();
        resp.body_mut().read_json().map_err(|_| Error::Unreachable(format!("réponse illisible (HTTP {status}) : ce n'est peut-être pas une Freebox")))
    }

    /// Un appel de l'API : `result` de la réponse, ou l'erreur donnée par la box.
    fn result(v: Value) -> Res<Value> {
        if v["success"].as_bool() == Some(true) {
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
        Err(Error::Refused { code: text(&v, "error_code"), msg: text(&v, "msg") })
    }

    fn url(&self, path: &str) -> Res<String> {
        if self.api.get().is_none() {
            let v = self.send(Verb::Get, &format!("{}/api_version", self.base), None, None)?;
            let major = text(&v, "api_version").split('.').next().and_then(|m| m.parse::<u32>().ok()).ok_or_else(|| Error::Unreachable("la machine qui répond n'est pas une Freebox".into()))?;
            let root = text(&v, "api_base_url");
            let root = if root.starts_with('/') && root.ends_with('/') { root } else { "/api/".into() };
            let _ = self.api.set(format!("{}{root}v{}", self.base, major.min(API_MAX)));
        }
        Ok(format!("{}{path}", self.api.get().map(String::as_str).unwrap_or_default()))
    }

    /// Session en cours, ouverte au besoin.
    fn session(&self) -> Res<String> {
        if let Some(s) = self.session.lock().unwrap().clone() {
            return Ok(s);
        }
        let login = Self::result(self.send(Verb::Get, &self.url("/login/")?, None, None)?)?;
        let body = json!({ "app_id": APP_ID, "app_version": env!("CARGO_PKG_VERSION"), "password": answer_to(&self.token, &text(&login, "challenge")) });
        let r = Self::result(self.send(Verb::Post, &self.url("/login/session/")?, Some(&body), None)?)?;
        let s = text(&r, "session_token");
        if s.is_empty() {
            return Err(Error::refused("auth_required"));
        }
        let allowed = |what: &str| r["permissions"][what].as_bool().unwrap_or(false);
        *self.rights.lock().unwrap() = Rights { settings: allowed("settings"), calls: allowed("calls") };
        *self.session.lock().unwrap() = Some(s.clone());
        Ok(s)
    }

    /// Un appel avec la session, renouvelée une fois si la box ne la reconnaît plus.
    fn call(&self, verb: Verb, path: &str, body: Option<Value>) -> Res<Value> {
        let once = |s: String| self.send(verb, &self.url(path)?, body.as_ref(), Some(&s)).and_then(Self::result);
        match once(self.session()?) {
            Err(e) if e.code() == "auth_required" => {
                *self.session.lock().unwrap() = None;
                once(self.session()?)
            }
            r => r,
        }
    }

    fn get(&self, path: &str) -> Res<Value> {
        self.call(Verb::Get, path, None)
    }

    /// Ferme la session (la box n'en garde qu'un nombre limité). Sans effet si elle ne répond pas.
    pub fn close(&self) {
        let open = self.session.lock().unwrap().take();
        if let (Some(s), Ok(url)) = (open, self.url("/login/logout/")) {
            let _ = self.send(Verb::Post, &url, None, Some(&s));
        }
    }

    /// Rouvre une session, pour relire les permissions (elles changent dans Freebox OS).
    pub fn reopen(&self) -> Res<Rights> {
        self.close();
        self.session()?;
        Ok(self.rights())
    }

    pub fn rights(&self) -> Rights {
        *self.rights.lock().unwrap()
    }

    // ---- Association ---------------------------------------------------------------------------------

    /// Demande un accès : la question s'affiche sur l'écran de la box. Renvoie le jeton (sans valeur
    /// tant qu'il n'est pas accepté) et le numéro de la demande.
    pub fn authorize(&self, device_name: &str) -> Res<(String, i64)> {
        let body = json!({ "app_id": APP_ID, "app_name": APP_NAME, "app_version": env!("CARGO_PKG_VERSION"), "device_name": device_name });
        let r = Self::result(self.send(Verb::Post, &self.url("/login/authorize/")?, Some(&body), None)?)?;
        let token = text(&r, "app_token");
        match r["track_id"].as_i64() {
            Some(track) if !token.is_empty() => Ok((token, track)),
            _ => Err(Error::Unreachable("réponse inattendue à la demande d'association".into())),
        }
    }

    pub fn answer(&self, track: i64) -> Res<Answer> {
        let r = Self::result(self.send(Verb::Get, &self.url(&format!("/login/authorize/{track}"))?, None, None)?)?;
        Ok(match r["status"].as_str().unwrap_or("") {
            "pending" => Answer::Pending,
            "granted" => Answer::Granted,
            "denied" => Answer::Denied,
            "timeout" => Answer::Timeout,
            _ => Answer::Unknown,
        })
    }

    // ---- Lectures ------------------------------------------------------------------------------------

    pub fn connection(&self) -> Res<Connection> {
        let v = self.get("/connection/")?;
        let state = text(&v, "state");
        Ok(Connection {
            up: state == "up",
            state,
            media: text(&v, "media"),
            ipv4: some_text(&v, "ipv4"),
            ipv6: some_text(&v, "ipv6"),
            rate_down: number(&v, "rate_down"),
            rate_up: number(&v, "rate_up"),
            bandwidth_down: number(&v, "bandwidth_down"),
            bandwidth_up: number(&v, "bandwidth_up"),
            bytes_down: number(&v, "bytes_down"),
            bytes_up: number(&v, "bytes_up"),
        })
    }

    pub fn system(&self) -> Res<System> {
        let v = self.get("/system/")?;
        let readings = |what: &str| list(&v[what]).iter().filter_map(|r| Some(Reading { name: text(r, "name"), value: r["value"].as_i64()? })).collect();
        let model = some_text(&v["model_info"], "pretty_name").unwrap_or_else(|| "Freebox".into());
        Ok(System { model, firmware: text(&v, "firmware_version"), uptime_s: number(&v, "uptime_val"), temps: readings("sensors"), fans: readings("fans") })
    }

    pub fn wifi(&self) -> Res<Wifi> {
        let enabled = self.get("/wifi/config/")?["enabled"].as_bool().unwrap_or(false);
        // Programmation horaire : absente des anciennes box, ce n'est pas une erreur.
        let planned_off = enabled
            && self.get("/wifi/state/").is_ok_and(|v| {
                let first = v.as_array().and_then(|a| a.first()).cloned().unwrap_or(v);
                first["state"].as_str() == Some("disabled_planning")
            });
        Ok(Wifi { enabled, planned_off })
    }

    pub fn disks(&self) -> Res<Vec<Disk>> {
        let v = self.get("/storage/disk/")?;
        Ok(list(&v)
            .iter()
            .map(|d| Disk {
                id: d["id"].as_i64().unwrap_or(0),
                name: some_text(d, "model").unwrap_or_else(|| "Disque".into()),
                total: number(d, "total_bytes"),
                temp: d["temp"].as_i64().filter(|t| *t > 0),
                partitions: list(&d["partitions"])
                    .iter()
                    .filter(|p| number(p, "total_bytes") > 0)
                    .map(|p| Partition { label: text(p, "label"), total: number(p, "total_bytes"), used: number(p, "used_bytes"), free: number(p, "free_bytes") })
                    .collect(),
            })
            .collect())
    }

    /// Appareils du réseau, toutes interfaces réunies : les connectés d'abord, puis par nom.
    pub fn devices(&self) -> Res<Vec<LanDevice>> {
        let mut out = Vec::new();
        for i in list(&self.get("/lan/browser/interfaces/")?) {
            let name = text(i, "name");
            // Ce nom sert de chemin : rien d'autre qu'un identifiant simple.
            if number(i, "host_count") == 0 || name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                continue;
            }
            out.extend(list(&self.get(&format!("/lan/browser/{name}/"))?).iter().map(lan_device));
        }
        out.sort_by(|a: &LanDevice, b| b.active.cmp(&a.active).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Journal d'appels, du plus récent au plus ancien.
    pub fn calls(&self) -> Res<Vec<PhoneCall>> {
        let v = self.get("/call/log/")?;
        let mut out: Vec<PhoneCall> = list(&v)
            .iter()
            .filter_map(|c| {
                let kind = match c["type"].as_str()? {
                    "missed" => CallKind::Missed,
                    "accepted" => CallKind::Accepted,
                    "outgoing" => CallKind::Outgoing,
                    _ => return None,
                };
                Some(PhoneCall {
                    id: c["id"].as_i64()?,
                    kind,
                    at: c["datetime"].as_i64().unwrap_or(0),
                    number: text(c, "number"),
                    name: text(c, "name"),
                    duration_s: number(c, "duration"),
                    new: c["new"].as_bool().unwrap_or(false),
                })
            })
            .collect();
        out.sort_by_key(|c| std::cmp::Reverse((c.at, c.id)));
        Ok(out)
    }

    // ---- Commandes -----------------------------------------------------------------------------------

    /// Vérifie la permission de modifier les réglages, relue si elle manquait encore.
    fn need_settings(&self) -> Res<()> {
        self.session()?;
        if self.rights().settings || self.reopen()?.settings {
            Ok(())
        } else {
            Err(Error::refused("insufficient_rights"))
        }
    }

    pub fn set_wifi(&self, on: bool) -> Res<()> {
        self.need_settings()?;
        self.call(Verb::Put, "/wifi/config/", Some(json!({ "enabled": on }))).map(drop)
    }

    pub fn reboot(&self) -> Res<()> {
        self.need_settings()?;
        self.call(Verb::Post, "/system/reboot/", None).map(drop)
    }

    pub fn mark_calls_read(&self) -> Res<()> {
        self.call(Verb::Post, "/call/log/mark_all_as_read/", None).map(drop)
    }
}

/// Réponse au défi de la box : HMAC-SHA1 du défi, avec le jeton pour clé.
fn answer_to(token: &str, challenge: &str) -> String {
    let mut m = Hmac::<sha1::Sha1>::new_from_slice(token.as_bytes()).expect("HMAC accepte toute longueur de clé");
    m.update(challenge.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

fn unreachable_because(e: ureq::Error) -> Error {
    let text = e.to_string();
    let why = if text.to_lowercase().contains("certificate") || text.to_lowercase().contains("unknownissuer") {
        "la machine qui répond n'a pas un certificat de Free : ce n'est pas ta Freebox, accès refusé".into()
    } else if matches!(e, ureq::Error::HostNotFound) {
        format!("{HOST} introuvable : le serveur HomeSmart est-il branché derrière une Freebox ?")
    } else {
        format!("la Freebox ne répond pas ({text})")
    };
    Error::Unreachable(why)
}

/// Nom de la machine du serveur, affiché dans Freebox OS à côté de « HomeSmart ».
pub fn machine_name() -> String {
    let env = |k: &str| std::env::var(k).ok();
    env("COMPUTERNAME")
        .or_else(|| env("HOSTNAME"))
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Serveur HomeSmart".into())
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").trim().to_string()
}

fn some_text(v: &Value, key: &str) -> Option<String> {
    Some(text(v, key)).filter(|s| !s.is_empty())
}

fn number(v: &Value, key: &str) -> u64 {
    v[key].as_u64().or_else(|| v[key].as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0)
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn lan_device(h: &Value) -> LanDevice {
    let mac = text(&h["l2ident"], "id");
    let vendor = text(h, "vendor_name");
    let active = h["active"].as_bool().unwrap_or(false);
    // Adresse IPv4 en service, sinon la dernière connue.
    let v4 = || list(&h["l3connectivities"]).iter().filter(|c| c["af"].as_str() == Some("ipv4"));
    let ip = v4().find(|c| c["active"].as_bool() == Some(true)).or_else(|| v4().max_by_key(|c| c["last_activity"].as_i64().unwrap_or(0))).and_then(|c| some_text(c, "addr"));
    let name = some_text(h, "primary_name").unwrap_or_else(|| if vendor.is_empty() { mac.clone() } else { format!("Appareil {vendor}") });
    let when = |k: &str| h[k].as_i64().filter(|t| *t > 0);
    LanDevice {
        id: text(h, "id"),
        name,
        kind: text(h, "host_type"),
        vendor,
        ip,
        mac,
        active,
        last_seen: if active { None } else { when("last_activity").max(when("last_time_reachable")) },
        first_seen: when("first_activity"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_answer_is_hmac_sha1() {
        // Vecteur 2 de la RFC 2202.
        assert_eq!(answer_to("Jefe", "what do ya want for nothing?"), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[test]
    fn embedded_roots_are_the_two_of_free() {
        use ureq::tls::{parse_pem, PemItem};
        let mut prints: Vec<String> = parse_pem(ROOTS.as_bytes())
            .filter_map(|i| if let Ok(PemItem::Certificate(c)) = i { Some(ring::digest::digest(&ring::digest::SHA256, c.der())) } else { None })
            .map(|d| hex::encode(d.as_ref()))
            .collect();
        prints.sort();
        assert_eq!(prints, ["23cfb72636be665dbbf2fe3e0527904771a8dff1bace461d8bd69f34812c2444", "2bd8b5be1a990e42ad1bd79c306eb519b637ee2475c0d931f257535610e9c3e7"]);
    }

    #[test]
    fn host_of_the_documentation_is_read() {
        let h = json!({
            "l2ident": { "id": "d0:23:db:36:15:aa", "type": "mac_address" }, "active": true, "id": "ether-d0:23:db:36:15:aa", "last_time_reachable": 1360669498,
            "host_type": "smartphone", "vendor_name": "Apple, Inc.", "primary_name": "iPhone r0ro", "last_activity": 1360669498, "first_activity": 0,
            "l3connectivities": [
                { "addr": "fe80::1", "active": true, "af": "ipv6" },
                { "addr": "192.168.69.19", "active": false, "af": "ipv4", "last_activity": 1360660000 },
                { "addr": "192.168.69.20", "active": true, "af": "ipv4", "last_activity": 1360669498 }
            ]
        });
        let d = lan_device(&h);
        assert_eq!((d.name.as_str(), d.ip.as_deref(), d.active, d.last_seen, d.first_seen), ("iPhone r0ro", Some("192.168.69.20"), true, None, None));
        // Sans nom, et parti : le fabricant en tient lieu, avec le dernier signe de vie.
        let h = json!({ "l2ident": { "id": "aa" }, "active": false, "id": "x", "vendor_name": "Espressif", "last_activity": 50, "last_time_reachable": 60, "l3connectivities": [] });
        let d = lan_device(&h);
        assert_eq!((d.name.as_str(), d.ip, d.last_seen), ("Appareil Espressif", None, Some(60)));
    }

    #[tokio::test]
    async fn pairing_then_reading_then_commands() {
        let s = sim::start(sim::Options { grant_after: None, ..Default::default() }).await.unwrap();
        let port = s.port;
        let run = |f: Box<dyn FnOnce() + Send>| async move { tokio::task::spawn_blocking(f).await.unwrap() };
        run(Box::new(move || {
            let c = Client::new(Some(port), "");
            let (token, track) = c.authorize("PC de test").unwrap();
            assert_eq!(c.answer(track).unwrap(), Answer::Pending);
            // Pas encore accepté : le jeton n'ouvre rien.
            let c = Client::new(Some(port), &token);
            assert_eq!(c.connection().unwrap_err().code(), "pending_token");
            s.press(true);
            assert_eq!(c.answer(track).unwrap(), Answer::Granted);
            let link = c.connection().unwrap();
            assert!(link.up && link.media_label() == "Fibre" && link.ipv4.is_some() && link.bandwidth_down > 0, "{link:?}");
            let sys = c.system().unwrap();
            assert!(!sys.temps.is_empty() && !sys.fans.is_empty() && sys.model.starts_with("Freebox"), "{sys:?}");
            assert!(c.wifi().unwrap().enabled && !c.disks().unwrap()[0].partitions.is_empty());
            let devices = c.devices().unwrap();
            assert!(devices.len() > 5 && devices[0].active && !devices.last().unwrap().active);
            assert!(c.calls().unwrap().windows(2).all(|w| w[0].at >= w[1].at));

            // Lire suffit à l'association ; modifier demande la permission donnée dans Freebox OS.
            assert_eq!(c.rights(), Rights { settings: false, calls: true });
            assert_eq!(c.set_wifi(false).unwrap_err().code(), "insufficient_rights");
            assert_eq!(c.reboot().unwrap_err().code(), "insufficient_rights");
            assert!(s.state().wifi && s.state().reboots == 0);
            s.state().settings_right = true;
            c.set_wifi(false).unwrap();
            assert!(!s.state().wifi && !c.wifi().unwrap().enabled && c.rights().settings);
            c.reboot().unwrap();
            assert_eq!(s.state().reboots, 1);
            c.mark_calls_read().unwrap();
            assert!(c.calls().unwrap().iter().all(|x| !x.new));

            // Session expirée : renouvelée sans que rien ne se voie.
            s.state().sessions.clear();
            assert!(c.connection().is_ok());
            // Jeton retiré dans Freebox OS : dit clairement.
            s.revoke();
            let e = c.connection().unwrap_err();
            assert!(e.revoked() && e.to_string().contains("associe de nouveau"), "{e}");
        }))
        .await;
    }

    #[tokio::test]
    async fn refusals_and_bridge_mode_are_told() {
        let s = sim::start(sim::Options { grant_after: None, ..Default::default() }).await.unwrap();
        tokio::task::spawn_blocking(move || {
            let c = Client::new(Some(s.port), "");
            let (_, track) = c.authorize("PC").unwrap();
            s.press(false);
            assert_eq!(c.answer(track).unwrap(), Answer::Denied);
            assert_eq!(c.answer(track + 100).unwrap(), Answer::Unknown);
            let c = Client::new(Some(s.port), &s.grant());
            s.state().bridge = true;
            assert_eq!(c.devices().unwrap_err().code(), "nodev");
            assert!(c.connection().is_ok());
            s.state().down = true;
            assert!(matches!(c.connection(), Err(Error::Unreachable(_))));
        })
        .await
        .unwrap();
    }

    /// Une machine qui se ferait passer pour la Freebox, avec son propre certificat, est refusée :
    /// le jeton ne lui parvient jamais.
    #[cfg(feature = "server")]
    #[tokio::test]
    async fn another_certificate_is_refused() {
        use tokio::io::AsyncReadExt;
        let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string(), HOST.to_string()]).unwrap();
        let cert = key.cert.der().clone();
        let pk = rustls::pki_types::PrivateKeyDer::try_from(key.signing_key.serialize_der()).unwrap();
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert], pk).unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = got.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                if let Ok(mut tls) = acceptor.accept(sock).await {
                    let mut buf = vec![0; 2048];
                    let n = tls.read(&mut buf).await.unwrap_or(0);
                    seen.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            }
        });
        let e = tokio::task::spawn_blocking(move || Client::at(format!("https://127.0.0.1:{port}"), "jeton").connection().unwrap_err()).await.unwrap();
        assert!(e.to_string().contains("certificat de Free"), "{e}");
        assert!(got.lock().unwrap().is_empty(), "une requête est partie malgré le mauvais certificat");
    }

    /// La vraie box, sans rien lui demander d'autre que sa version (aucune association) :
    /// `cargo test --lib freebox -- --ignored`.
    #[test]
    #[ignore = "demande une vraie Freebox sur le réseau"]
    fn real_box_certificate_is_accepted() {
        let c = Client::new(None, "");
        let url = c.url("/login/").unwrap();
        assert!(url.starts_with("https://mafreebox.freebox.fr/api/v"), "{url}");
    }
}
