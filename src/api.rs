//! Protocole entre le client HomeSmart et le serveur (`/api/ws`, WebSocket sur HTTPS).
//!
//! - **Texte (JSON)** : le client s'authentifie (`Login` ou `Resume`) dans les 10 premières
//!   secondes, puis envoie des appels (`Call`), des lectures groupées (`Get`), la liste des caméras
//!   qu'il regarde (`Watch`). Le serveur répond (`Reply`, `Values`), et pousse les événements du
//!   hub (`Event`) et l'avancement des longues opérations (`Progress`).
//! - **Binaire** : images JPEG des caméras, son PCM 16 bits, morceaux de fichiers téléchargés.
//!   Un octet de type, puis un en-tête propre au type (voir `Binary`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Version du protocole : le client et le serveur la comparent à la connexion.
pub const PROTOCOL: u32 = 1;
/// Port HTTPS par défaut du serveur.
pub const DEFAULT_PORT: u16 = 8130;
/// Chemin de la WebSocket.
pub const WS_PATH: &str = "/api/ws";
/// Identifiants par défaut, à changer (avertissement permanent tant qu'ils servent).
pub const DEFAULT_USER: &str = "admin";
pub const DEFAULT_PASSWORD: &str = "admin";

/// Droits d'un compte. L'administrateur les a tous ; les futurs comptes en auront une partie.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Perm {
    /// Voir l'état de la maison, le journal, les caméras.
    View,
    /// Commander les appareils (prises, lumières, aspirateurs, minuteries).
    Control,
    /// Piloter les caméras (orientation, enregistrements, son, vision).
    Cameras,
    /// Ajouter, retirer, régler les appareils, caméras, programmes et préférences.
    Settings,
    /// Comptes, sessions, journal des connexions.
    Security,
}

impl Perm {
    pub const ALL: [Perm; 5] = [Perm::View, Perm::Control, Perm::Cameras, Perm::Settings, Perm::Security];

    pub fn label(self) -> &'static str {
        match self {
            Perm::View => "Voir",
            Perm::Control => "Commander les appareils",
            Perm::Cameras => "Piloter les caméras",
            Perm::Settings => "Réglages",
            Perm::Security => "Sécurité",
        }
    }
}

/// Message texte du client.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Connexion par mot de passe. `client` : nom affiché dans les sessions (« HomeSmart (Bureau) »).
    /// `code` : code de double authentification (ou code de secours), quand le serveur l'a demandé.
    Login {
        user: String,
        password: String,
        client: String,
        remember: bool,
        protocol: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// Reprise d'une session par son jeton.
    Resume { token: String, client: String, protocol: u32 },
    /// Appel d'une méthode du serveur.
    Call { id: u64, method: String, #[serde(default)] args: Value },
    /// Lectures groupées : pour chacune, l'empreinte de la valeur déjà connue (0 : aucune).
    Get { id: u64, keys: Vec<GetKey> },
    /// Caméras regardées (liste complète, remplace la précédente).
    Watch { cams: Vec<WatchCam> },
    /// Image reçue : le serveur peut envoyer la suivante.
    FrameAck { cam: String, playback: bool },
    /// Fin de session (le jeton est révoqué).
    Logout,
}

/// Une lecture demandée.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct GetKey {
    pub method: String,
    #[serde(default)]
    pub args: Value,
    /// Empreinte de la valeur déjà connue du client (0 : aucune) : rien n'est renvoyé si elle n'a
    /// pas changé.
    #[serde(default)]
    pub hash: u64,
}

/// Une caméra regardée : images en direct ou de la relecture, à la largeur voulue au plus.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Hash)]
pub struct WatchCam {
    pub id: String,
    #[serde(default)]
    pub playback: bool,
    /// Largeur maximale des images (0 : taille d'origine).
    #[serde(default)]
    pub max_width: u32,
    /// Flux à garder ouvert (direct) : léger ou HD.
    #[serde(default)]
    pub want: Option<crate::camera::Quality>,
}

/// Message texte du serveur.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Authentification acceptée.
    Welcome(Welcome),
    /// Authentification refusée (la connexion se ferme). `need_code` : mot de passe juste, il faut
    /// (encore) le code de double authentification : le client le demande puis recommence.
    Denied {
        reason: String,
        #[serde(default)]
        retry_after_s: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        need_code: bool,
    },
    /// Réponse à un appel : `ok` ou `err`.
    Reply { id: u64, #[serde(default)] ok: Option<Value>, #[serde(default)] err: Option<String> },
    /// Réponse à une lecture groupée : seules les valeurs changées (index dans la demande).
    Values { id: u64, values: Vec<GotValue> },
    /// Événement du hub (alerte, appareil changé…).
    Event { event: Value },
    /// Avancement d'un appel en cours (analyse d'une journée d'enregistrements…).
    Progress { id: u64, value: Value },
    /// La session a pris fin (révoquée, expirée, mot de passe changé ailleurs).
    Closed { reason: String },
}

/// Une valeur lue.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GotValue {
    pub index: usize,
    pub hash: u64,
    pub value: Value,
}

/// Session ouverte.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Welcome {
    pub user: String,
    /// Jeton à garder pour reprendre la session (seulement après un `Login` avec « se souvenir »,
    /// ou pour la durée de ce lancement sinon).
    pub token: String,
    pub perms: Vec<Perm>,
    /// Les identifiants par défaut (admin/admin) sont encore en service.
    pub default_credentials: bool,
    /// Double authentification activée sur ce compte.
    #[serde(default)]
    pub mfa: bool,
    pub server: ServerInfo,
    /// Session abrégée (8 caractères), pour la reconnaître dans la liste.
    pub session: String,
}

/// Ce que le client sait du serveur.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ServerInfo {
    pub version: String,
    pub protocol: u32,
    /// Nom de la machine du serveur.
    pub host: String,
    /// Démonstration (appareils simulés).
    #[serde(default)]
    pub demo: bool,
    /// Fuseau du serveur, que suivent les programmes (absent : serveur plus ancien).
    #[serde(default)]
    pub zone: Option<[i32; 2]>,
}

/// Fuseau de cette machine : écart à UTC, en minutes, au 1er janvier et au 1er juillet. Les deux,
/// pour qu'un changement d'heure en cours de connexion ne passe pas pour un autre fuseau.
pub fn local_zone() -> [i32; 2] {
    use chrono::{Datelike, TimeZone};
    let now = chrono::Local::now();
    [1, 7].map(|month| {
        let day = chrono::NaiveDate::from_ymd_opt(now.year(), month, 1).unwrap_or_default().and_time(chrono::NaiveTime::MIN);
        chrono::Local.offset_from_utc_datetime(&day).local_minus_utc() / 60
    })
}

/// Nom du fuseau que suit ce programme (« Europe/Paris »). Sous Linux, le service peut avoir le sien
/// (`TZ`, réglé à l'installation), différent de celui de la machine.
pub fn zone_name() -> Option<String> {
    let own = std::env::var("TZ").ok().filter(|z| cfg!(not(windows)) && is_zone_name(z));
    own.or_else(|| iana_time_zone::get_timezone().ok())
}

/// Un nom de fuseau, et pas une règle POSIX (« CET-1CEST,M3.5.0… ») ni un chemin.
fn is_zone_name(z: &str) -> bool {
    z == "UTC" || (z.contains('/') && z.starts_with(|c: char| c.is_ascii_alphabetic()) && z.chars().all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)))
}

/// Le serveur et cette machine ne sont pas au même fuseau : lesquels (« UTC », « UTC+1 »).
pub fn zone_gap(server: [i32; 2], here: [i32; 2]) -> Option<(String, String)> {
    let name = |m: i32| match (m, m.abs() / 60, m.abs() % 60) {
        (0, ..) => "UTC".to_string(),
        (_, h, 0) => format!("UTC{}{h}", if m < 0 { '-' } else { '+' }),
        (_, h, min) => format!("UTC{}{h}:{min:02}", if m < 0 { '-' } else { '+' }),
    };
    // Celle des deux saisons qui les distingue, l'hiver de préférence.
    let i = (0..2).find(|&i| server[i] != here[i])?;
    Some((name(server[i]), name(here[i])))
}

#[cfg(test)]
mod zone_tests {
    use super::*;

    #[test]
    fn different_time_zones_are_told() {
        let (paris, utc, london, delhi) = ([60, 120], [0, 0], [0, 60], [330, 330]);
        let gap = |a, b| zone_gap(a, b).map(|(a, b)| format!("{a} / {b}"));
        assert_eq!(gap(paris, paris), None);
        assert_eq!(gap(utc, paris).as_deref(), Some("UTC / UTC+1"));
        assert_eq!(gap(utc, london).as_deref(), Some("UTC / UTC+1"));
        assert_eq!(gap([-300, -240], delhi).as_deref(), Some("UTC-5 / UTC+5:30"));
        assert_eq!(zone_gap(local_zone(), local_zone()), None);
        assert!(is_zone_name("Europe/Paris") && is_zone_name("UTC") && is_zone_name("America/Port-au-Prince"));
        assert!(!is_zone_name("CET-1CEST,M3.5.0,M10.5.0/3") && !is_zone_name("/etc/localtime") && !is_zone_name(":Europe/Paris") && !is_zone_name(""));
        // Un serveur plus ancien ne dit rien de son fuseau.
        assert_eq!(serde_json::from_str::<ServerInfo>(r#"{"version":"0.1.0","protocol":1,"host":"x"}"#).unwrap().zone, None);
    }
}

/// Types des messages binaires (premier octet).
pub mod binary {
    /// Image JPEG en direct : `[1][len id][id][seq u64][largeur u16][hauteur u16][JPEG…]`.
    pub const LIVE_FRAME: u8 = 1;
    /// Image JPEG de la relecture : même format.
    pub const PLAYBACK_FRAME: u8 = 2;
    /// Son en direct : `[3][len id][id][fréquence u32][PCM 16 bits petit-boutiste…]`.
    pub const LIVE_AUDIO: u8 = 3;
    /// Son de la relecture : même format.
    pub const PLAYBACK_AUDIO: u8 = 4;
    /// Morceau d'un fichier téléchargé : `[5][transfert u64][position u64][octets…]`.
    pub const FILE_CHUNK: u8 = 5;
}

/// En-tête commun : type puis identifiant de caméra.
pub fn put_cam_header(out: &mut Vec<u8>, kind: u8, cam: &str) {
    let id = &cam.as_bytes()[..cam.len().min(255)];
    out.push(kind);
    out.push(id.len() as u8);
    out.extend_from_slice(id);
}

/// Lit `[type][len id][id]`, renvoie (type, id, reste).
pub fn read_cam_header(buf: &[u8]) -> Option<(u8, &str, &[u8])> {
    let (&kind, rest) = buf.split_first()?;
    let (&len, rest) = rest.split_first()?;
    let len = len as usize;
    if rest.len() < len {
        return None;
    }
    let id = std::str::from_utf8(&rest[..len]).ok()?;
    Some((kind, id, &rest[len..]))
}

/// `Instant` envoyé au client sous forme d'âge (ms) : il retrouve un `Instant` équivalent sur son
/// horloge (à la latence près). Négatif : un instant à venir.
pub mod instant_age {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::{Duration, Instant};

    pub fn to_ms(i: &Instant) -> i64 {
        let now = Instant::now();
        if *i <= now {
            now.duration_since(*i).as_millis() as i64
        } else {
            -(i.duration_since(now).as_millis() as i64)
        }
    }

    pub fn from_ms(ms: i64) -> Instant {
        let now = Instant::now();
        if ms >= 0 {
            now.checked_sub(Duration::from_millis(ms as u64)).unwrap_or(now)
        } else {
            now + Duration::from_millis(ms.unsigned_abs())
        }
    }

    pub fn serialize<S: Serializer>(i: &Instant, s: S) -> Result<S::Ok, S::Error> {
        to_ms(i).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Instant, D::Error> {
        Ok(from_ms(i64::deserialize(d)?))
    }

    /// Pour `Option<Instant>`.
    pub mod opt {
        use super::*;
        pub fn serialize<S: Serializer>(i: &Option<Instant>, s: S) -> Result<S::Ok, S::Error> {
            i.as_ref().map(to_ms).serialize(s)
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Instant>, D::Error> {
            Ok(Option::<i64>::deserialize(d)?.map(from_ms))
        }
    }

    /// Pour `Vec<(Instant, T)>`.
    pub mod pairs {
        use super::*;
        pub fn serialize<S: Serializer, T: Serialize>(v: &[(Instant, T)], s: S) -> Result<S::Ok, S::Error> {
            v.iter().map(|(i, t)| (to_ms(i), t)).collect::<Vec<_>>().serialize(s)
        }
        pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<(Instant, T)>, D::Error> {
            Ok(Vec::<(i64, T)>::deserialize(d)?.into_iter().map(|(ms, t)| (from_ms(ms), t)).collect())
        }
    }
}

/// Plus grand entier qu'un nombre JSON garde exact en Dart (app mobile) et en JavaScript.
pub const JSON_SAFE_INT: u64 = (1 << 53) - 1;

/// Empreinte d'une valeur JSON (lectures groupées) : FNV-1a 64 bits sur son texte, gardée sur
/// 53 bits (un client Dart ou JavaScript la relit exactement). Jamais 0.
pub fn value_hash(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    (h & JSON_SAFE_INT).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let m = ClientMsg::Login { user: "admin".into(), password: "x".into(), client: "HomeSmart".into(), remember: true, protocol: PROTOCOL, code: None };
        let text = serde_json::to_string(&m).unwrap();
        assert!(text.contains(r#""t":"login""#), "{text}");
        assert!(matches!(serde_json::from_str::<ClientMsg>(&text).unwrap(), ClientMsg::Login { remember: true, .. }));
        let r: ServerMsg = serde_json::from_str(r#"{"t":"reply","id":3,"ok":[1,2]}"#).unwrap();
        assert!(matches!(r, ServerMsg::Reply { id: 3, ok: Some(_), err: None }));
    }

    #[test]
    fn camera_header() {
        let mut b = Vec::new();
        put_cam_header(&mut b, binary::LIVE_FRAME, "cam-1");
        b.extend_from_slice(&[9, 9]);
        assert_eq!(read_cam_header(&b), Some((binary::LIVE_FRAME, "cam-1", &[9u8, 9][..])));
        assert_eq!(read_cam_header(&[1, 10, b'a']), None);
    }

    #[test]
    fn hash_is_stable_and_never_zero() {
        assert_eq!(value_hash("[1]"), value_hash("[1]"));
        assert_ne!(value_hash("[1]"), value_hash("[2]"));
        assert_ne!(value_hash(""), 0);
        // Exact dans un nombre JSON lu par Dart ou JavaScript (double).
        for s in ["", "[1]", "{\"a\":true}", "x".repeat(1000).as_str()] {
            let h = value_hash(s);
            assert!(h <= JSON_SAFE_INT, "{s}: {h}");
            assert_eq!(h as f64 as u64, h);
        }
    }
}
