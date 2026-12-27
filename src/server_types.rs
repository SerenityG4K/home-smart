//! Types échangés entre le client et le serveur (réponses de l'API), compilés des deux côtés.

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConnEvent {
    /// Connexion par mot de passe acceptée.
    LoginOk,
    /// Mot de passe ou compte refusé.
    LoginFailed,
    /// Essai refusé sans vérification : trop d'échecs récents (délai croissant).
    Throttled,
    /// Adresse bloquée (trop d'échecs dans l'heure), ou essai pendant le blocage.
    Blocked,
    /// Identifiants par défaut refusés depuis Internet.
    DefaultRefused,
    /// Session reprise par son jeton (client qui se reconnecte).
    Resumed,
    /// Jeton inconnu, expiré ou révoqué.
    TokenRefused,
    Logout,
    SessionExpired,
    SessionRevoked,
    /// Ouverture et fermeture du canal temps réel d'un client.
    WsOpen,
    WsClose,
    /// Connexion en HTTP clair : coupée sans réponse.
    PlainHttp,
    /// Page web d'un autre site qui tente d'ouvrir le canal temps réel.
    OriginRefused,
    PasswordChanged,
    /// Certificat TLS rechargé (renouvellement Let's Encrypt).
    CertReloaded,
    /// Identifiants remis à admin/admin depuis la machine du serveur.
    AdminReset,
    /// Code de double authentification faux (mot de passe juste).
    MfaFailed,
    /// Compte sans double authentification refusé depuis Internet.
    MfaRequired,
    /// Code de secours utilisé à la place d'un code de l'application.
    MfaRecovery,
    MfaEnabled,
    MfaDisabled,
}

impl ConnEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            ConnEvent::LoginOk => "LOGIN_OK",
            ConnEvent::LoginFailed => "LOGIN_FAILED",
            ConnEvent::Throttled => "THROTTLED",
            ConnEvent::Blocked => "BLOCKED",
            ConnEvent::DefaultRefused => "DEFAULT_REFUSED",
            ConnEvent::Resumed => "RESUMED",
            ConnEvent::TokenRefused => "TOKEN_REFUSED",
            ConnEvent::Logout => "LOGOUT",
            ConnEvent::SessionExpired => "SESSION_EXPIRED",
            ConnEvent::SessionRevoked => "SESSION_REVOKED",
            ConnEvent::WsOpen => "WS_OPEN",
            ConnEvent::WsClose => "WS_CLOSE",
            ConnEvent::PlainHttp => "PLAIN_HTTP",
            ConnEvent::OriginRefused => "ORIGIN_REFUSED",
            ConnEvent::PasswordChanged => "PASSWORD_CHANGED",
            ConnEvent::CertReloaded => "CERT_RELOADED",
            ConnEvent::AdminReset => "ADMIN_RESET",
            ConnEvent::MfaFailed => "MFA_FAILED",
            ConnEvent::MfaRequired => "MFA_REQUIRED",
            ConnEvent::MfaRecovery => "MFA_RECOVERY",
            ConnEvent::MfaEnabled => "MFA_ENABLED",
            ConnEvent::MfaDisabled => "MFA_DISABLED",
        }
    }

    pub fn from_str(s: &str) -> Option<ConnEvent> {
        use ConnEvent::*;
        [LoginOk, LoginFailed, Throttled, Blocked, DefaultRefused, Resumed, TokenRefused, Logout, SessionExpired, SessionRevoked, WsOpen, WsClose, PlainHttp, OriginRefused, PasswordChanged, CertReloaded, AdminReset, MfaFailed, MfaRequired, MfaRecovery, MfaEnabled, MfaDisabled]
            .into_iter()
            .find(|e| e.as_str() == s)
    }

    /// Événement à surveiller (affiché en rouge, filtre « échecs seulement »).
    pub fn is_failure(self) -> bool {
        matches!(self, ConnEvent::LoginFailed | ConnEvent::Throttled | ConnEvent::Blocked | ConnEvent::DefaultRefused | ConnEvent::TokenRefused | ConnEvent::PlainHttp | ConnEvent::OriginRefused | ConnEvent::MfaFailed | ConnEvent::MfaRequired)
    }

    /// En clair, pour l'interface.
    pub fn label(self) -> &'static str {
        match self {
            ConnEvent::LoginOk => "Connexion",
            ConnEvent::LoginFailed => "Connexion refusée",
            ConnEvent::Throttled => "Essai freiné",
            ConnEvent::Blocked => "Adresse bloquée",
            ConnEvent::DefaultRefused => "admin/admin refusé depuis Internet",
            ConnEvent::Resumed => "Reconnexion",
            ConnEvent::TokenRefused => "Jeton refusé",
            ConnEvent::Logout => "Déconnexion",
            ConnEvent::SessionExpired => "Session expirée",
            ConnEvent::SessionRevoked => "Session révoquée",
            ConnEvent::WsOpen => "Canal ouvert",
            ConnEvent::WsClose => "Canal fermé",
            ConnEvent::PlainHttp => "HTTP clair refusé",
            ConnEvent::OriginRefused => "Site étranger refusé",
            ConnEvent::PasswordChanged => "Identifiants changés",
            ConnEvent::CertReloaded => "Certificat rechargé",
            ConnEvent::AdminReset => "Identifiants remis par défaut",
            ConnEvent::MfaFailed => "Code de double authentification refusé",
            ConnEvent::MfaRequired => "Sans double authentification : refusé depuis Internet",
            ConnEvent::MfaRecovery => "Code de secours utilisé",
            ConnEvent::MfaEnabled => "Double authentification activée",
            ConnEvent::MfaDisabled => "Double authentification désactivée",
        }
    }
}

/// Un événement de connexion.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ConnRecord {
    pub at: DateTime<Local>,
    pub event: ConnEvent,
    /// Adresse réelle du client (celle donnée par le proxy de confiance s'il y en a un), vide si son
    /// proxy ne la donne pas.
    pub ip: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub client: String,
    /// Proxy par lequel le client est passé.
    #[serde(default)]
    pub via: String,
    /// Session abrégée.
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub detail: String,
}

impl ConnRecord {
    pub fn new(event: ConnEvent, ip: IpAddr) -> ConnRecord {
        let ip = if ip.is_unspecified() { String::new() } else { ip.to_string() };
        ConnRecord { at: Local::now(), event, ip, user: String::new(), client: String::new(), via: String::new(), session: String::new(), detail: String::new() }
    }

    pub fn user(mut self, u: &str) -> Self {
        self.user = u.to_string();
        self
    }
    pub fn client(mut self, c: &str) -> Self {
        self.client = c.to_string();
        self
    }
    pub fn via(mut self, v: Option<IpAddr>) -> Self {
        self.via = v.map(|v| v.to_string()).unwrap_or_default();
        self
    }
    pub fn session(mut self, s: &str) -> Self {
        self.session = s.to_string();
        self
    }
    pub fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }

    /// La ligne du fichier.
    pub fn line(&self) -> String {
        format!(
            "{} {} ip={} user=\"{}\" client=\"{}\" via={} session={} detail=\"{}\"",
            self.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            self.event.as_str(),
            bare(&self.ip),
            quoted(&self.user),
            quoted(&self.client),
            bare(&self.via),
            bare(&self.session),
            quoted(&self.detail),
        )
    }

    /// Relit une ligne écrite par `line`.
    pub fn parse(line: &str) -> Option<ConnRecord> {
        let (at, rest) = line.split_once(' ')?;
        let (event, mut rest) = rest.split_once(' ')?;
        let mut r = ConnRecord::new(ConnEvent::from_str(event)?, IpAddr::from([0, 0, 0, 0]));
        r.at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Local);
        while !rest.is_empty() {
            let (key, after) = rest.split_once('=')?;
            let (value, next) = if let Some(q) = after.strip_prefix('"') {
                let end = q.find('"')?;
                (&q[..end], q[end + 1..].trim_start())
            } else {
                match after.split_once(' ') {
                    Some((v, n)) => (v, n),
                    None => (after, ""),
                }
            };
            let value = if value == "-" { "" } else { value };
            match key {
                "ip" => r.ip = value.to_string(),
                "user" => r.user = value.to_string(),
                "client" => r.client = value.to_string(),
                "via" => r.via = value.to_string(),
                "session" => r.session = value.to_string(),
                "detail" => r.detail = value.to_string(),
                _ => {}
            }
            rest = next;
        }
        Some(r)
    }
}

/// Valeur entre guillemets : sans guillemet ni saut de ligne (pas d'injection de fausse ligne).
fn quoted(s: &str) -> String {
    s.chars().map(|c| if c == '"' { '\'' } else if c.is_control() { ' ' } else { c }).take(200).collect()
}

/// Valeur sans guillemets : sans espace, `-` si vide.
fn bare(s: &str) -> String {
    let v: String = s.chars().filter(|c| !c.is_whitespace() && !c.is_control() && *c != '"').take(80).collect();
    if v.is_empty() {
        "-".into()
    } else {
        v
    }
}

/// Filtre de lecture.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ConnFilter {
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub failures_only: bool,
    #[serde(default)]
    pub limit: usize,
}

/// Une session, telle que montrée à son propriétaire.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SessionView {
    pub id: String,
    pub user: String,
    pub client: String,
    pub ip: String,
    pub created: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub remember: bool,
    pub web: bool,
    /// C'est la session qui demande la liste.
    pub current: bool,
}

/// Ce que le serveur expose de lui-même (page Sécurité).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SecurityInfo {
    pub version: String,
    pub host: String,
    pub listen: Vec<String>,
    pub tls_mode: String,
    pub fingerprint: String,
    pub trusted_proxies: Vec<String>,
    pub public_url: Option<String>,
    pub settings_file: String,
    pub connections_log: String,
    /// Comment les secrets sont chiffrés au repos sur le serveur.
    pub at_rest: String,
    pub default_credentials: bool,
    pub demo: bool,
}

/// Réponse de `journal_sync` : ce que le client n'a pas encore.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct JournalDelta {
    /// Le client doit tout remplacer (premier appel, ou journal du serveur rechargé).
    pub reset: bool,
    pub last_id: u64,
    pub len: usize,
    /// Les plus récentes d'abord ; les dernières entrées sont renvoyées à chaque fois (elles
    /// peuvent encore être regroupées, donc modifiées).
    pub entries: Vec<(u64, crate::hub::Alert)>,
}

/// Étape de l'import Smart Life, telle que le client l'affiche.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum CloudStep {
    Starting,
    /// Contenu du QR code à scanner avec l'application Smart Life.
    Qr(String),
    Working(String),
    /// Appareils du compte (sans leurs clés, gardées sur le serveur).
    Choose(Vec<CloudChoice>),
    Error(String),
    /// Nombre d'appareils importés.
    Done(usize),
}

/// Un appareil du compte Smart Life, sans sa clé.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CloudChoice {
    pub id: String,
    pub name: String,
    pub category: String,
    pub product_name: String,
    pub home: String,
    pub sub: bool,
    /// Clé locale valable (16 caractères) : appareil importable.
    pub usable: bool,
}
