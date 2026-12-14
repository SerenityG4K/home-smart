//! Serveur HomeSmart : le hub (appareils, caméras, IA, journal, secrets) derrière une API HTTPS.
//!
//! - HTTPS seul (`tls`) : une connexion en clair est coupée sans réponse, et notée.
//! - `/api/ws` : le canal temps réel du client de bureau (`ws`, `rpc`, `media`).
//! - `/api/auth/*`, `/api/…` et `/admin` : la page web d'administration (`http`).
//! - Comptes, sessions, essais en série (`auth`) ; journal des connexions (`connlog`).
//!
//! Derrière nginx ou Apache, l'adresse réelle du client vient de `X-Forwarded-For`, crue
//! seulement depuis les proxys déclarés (`trusted_proxies`).

pub mod auth;
pub mod connlog;
mod http;
mod media;
mod rpc;
pub mod tls;
pub mod totp;
pub mod transfer;
mod ws;

use crate::hub::{Hub, Level, Source};
pub use crate::server_types::SecurityInfo;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

/// Réglages du serveur (`server.json` : `/etc/homesmart/server.json` sous Linux).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ServerSettings {
    /// Adresses d'écoute (HTTPS). `0.0.0.0:8130` : tout le réseau ; `127.0.0.1:8130` : derrière un
    /// proxy sur la même machine ; `[::]:8130` : IPv6 aussi.
    #[serde(default = "default_listen")]
    pub listen: Vec<String>,
    #[serde(default)]
    pub tls: tls::TlsSettings,
    /// Proxys dont on croit `X-Forwarded-For` (nginx, Apache sur la même machine par défaut).
    #[serde(default = "default_proxies")]
    pub trusted_proxies: Vec<IpAddr>,
    /// Adresse publique (`https://maison.exemple.fr`) : origine acceptée pour la page web derrière
    /// un proxy, en plus de l'adresse demandée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

fn default_listen() -> Vec<String> {
    vec![format!("0.0.0.0:{}", crate::api::DEFAULT_PORT)]
}

fn default_proxies() -> Vec<IpAddr> {
    vec![IpAddr::from([127, 0, 0, 1]), IpAddr::from(std::net::Ipv6Addr::LOCALHOST)]
}

impl Default for ServerSettings {
    fn default() -> Self {
        ServerSettings { listen: default_listen(), tls: tls::TlsSettings::Auto, trusted_proxies: default_proxies(), public_url: None }
    }
}

impl ServerSettings {
    /// Lit les réglages ; les crée avec les valeurs par défaut s'ils n'existent pas.
    pub fn load_or_create(path: &Path) -> Result<ServerSettings> {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).with_context(|| format!("réglages du serveur {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = ServerSettings::default();
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(&s)?) {
                    tracing::warn!("réglages du serveur non écrits ({}) : {e}", path.display());
                }
                Ok(s)
            }
            Err(e) => Err(e).with_context(|| format!("réglages du serveur {}", path.display())),
        }
    }
}

/// Dossiers du serveur.
#[derive(Clone, Debug)]
pub struct ServerPaths {
    /// Configuration du hub, coffre, comptes, certificat, modèles (Linux : `/var/lib/homesmart`).
    pub data: PathBuf,
    /// `server.json` (Linux : `/etc/homesmart/server.json`).
    pub settings: PathBuf,
    /// Journal des connexions (Linux : `/var/log/homesmart`).
    pub logs: PathBuf,
}

impl ServerPaths {
    /// Sans précision : à côté de la configuration de l'utilisateur (comme l'application de bureau).
    pub fn user_default() -> ServerPaths {
        let data = crate::config::default_path().parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        ServerPaths { settings: data.join("server.json"), logs: data.clone(), data }
    }

    pub fn accounts(&self) -> PathBuf {
        self.data.join("accounts.json")
    }

    pub fn connections_log(&self) -> PathBuf {
        self.logs.join("connections.log")
    }

    /// Réglages faits depuis la page web (`WebSettings`).
    pub fn web_settings(&self) -> PathBuf {
        self.data.join("server.web.json")
    }

    /// Fichiers temporaires (photos de visage envoyées par un client).
    pub fn upload_dir(&self) -> PathBuf {
        self.data.join("uploads")
    }

    /// Réserve le dossier de données (verrou du système, libéré même si le processus meurt) : un
    /// seul serveur à la fois par dossier, et `reset-admin` / `import` refusent de tourner pendant
    /// qu'il tourne (il garde ses comptes en mémoire et réécrirait par-dessus leur travail).
    pub fn lock(&self) -> Result<DataLock> {
        std::fs::create_dir_all(&self.data).with_context(|| format!("dossier de données {}", self.data.display()))?;
        let path = self.data.join("server.lock");
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path).with_context(|| format!("verrou {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(DataLock(file)),
            Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
                "{} est déjà utilisé par un autre HomeSmart (le serveur, ou un reset-admin / import en cours) : arrête-le d'abord (Linux : sudo systemctl stop homesmart ; Windows : ferme homesmart-server)",
                self.data.display()
            ),
            Err(std::fs::TryLockError::Error(e)) => Err(e).with_context(|| format!("verrou {}", path.display())),
        }
    }
}

/// Dossier de données réservé tant que la valeur vit (`ServerPaths::lock`).
pub struct DataLock(#[allow(dead_code)] std::fs::File);

/// Réglages faits depuis la page d'administration, dans le dossier de données (sous Linux, le
/// service ne peut pas écrire dans `/etc`). Ils passent devant ceux de `server.json` ; l'installateur
/// les retire quand il reconfigure l'accès.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct WebSettings {
    /// Adresse publique ; `""` : effacée depuis la page (même si `server.json` en donne une).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_proxies: Option<Vec<IpAddr>>,
    /// Guide de première configuration terminé (ou passé).
    #[serde(default)]
    pub setup_done: bool,
}

impl WebSettings {
    pub fn load(path: &Path) -> WebSettings {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                tracing::warn!("réglages de la page web illisibles ({}) : ignorés ({e})", path.display());
                WebSettings::default()
            }),
            Err(_) => WebSettings::default(),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?).with_context(|| format!("écriture de {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("écriture de {}", path.display()))?;
        Ok(())
    }

    /// Accès en vigueur : `server.json`, puis ces réglages par-dessus.
    pub fn apply(&self, base: &ServerSettings) -> Access {
        Access {
            public_url: match &self.public_url {
                Some(u) if u.is_empty() => None,
                Some(u) => Some(u.clone()),
                None => base.public_url.clone(),
            },
            trusted_proxies: self.trusted_proxies.clone().unwrap_or_else(|| base.trusted_proxies.clone()),
        }
    }
}

/// Réglages d'accès en vigueur (modifiables sans redémarrer).
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub public_url: Option<String>,
    pub trusted_proxies: Vec<IpAddr>,
}

/// Adresse publique tapée dans la page : `https://nom[:port]`, sans chemin. `""` : aucune.
pub fn normalize_public_url(text: &str) -> Result<Option<String>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let with_scheme = if text.contains("://") { text.to_string() } else { format!("https://{text}") };
    let u = url::Url::parse(&with_scheme).with_context(|| format!("adresse « {text} » illisible"))?;
    if u.scheme() != "https" {
        anyhow::bail!("l'adresse publique doit commencer par https://");
    }
    let host = u.host_str().filter(|h| !h.is_empty()).ok_or_else(|| anyhow::anyhow!("nom de la machine manquant"))?;
    if u.path() != "/" || u.query().is_some() || u.fragment().is_some() || !u.username().is_empty() {
        anyhow::bail!("seulement https://nom (ou https://nom:port), sans chemin");
    }
    Ok(Some(match u.port() {
        Some(p) => format!("https://{host}:{p}"),
        None => format!("https://{host}"),
    }))
}


/// Le serveur en marche.
pub struct Server {
    pub hub: Arc<Hub>,
    pub auth: auth::Auth,
    pub conns: Arc<connlog::ConnLog>,
    pub certs: Arc<tls::Certs>,
    /// `server.json` tel que lu au démarrage (écoute, certificat).
    pub settings: ServerSettings,
    pub paths: ServerPaths,
    pub demo: bool,
    media: media::Media,
    next_conn: AtomicU64,
    /// Réglages de la page web, et l'accès qui en résulte.
    web: Mutex<WebSettings>,
    access: RwLock<Access>,
}

impl Server {
    /// Prépare le serveur autour d'un hub déjà démarré.
    pub fn new(hub: Arc<Hub>, settings: ServerSettings, paths: ServerPaths, demo: bool) -> Result<Arc<Server>> {
        let conns = Arc::new(connlog::ConnLog::open(Some(paths.connections_log())));
        let alert_hub = hub.clone();
        let auth = auth::Auth::open(paths.accounts(), conns.clone(), Box::new(move |level, msg| alert_hub.log(level, Source::Security, "", msg)))?;
        let certs = tls::Certs::load(&settings.tls, &paths.data)?;
        let media = media::Media::new(&hub);
        let web = WebSettings::load(&paths.web_settings());
        let access = RwLock::new(web.apply(&settings));
        Ok(Arc::new(Server { hub, auth, conns, certs, settings, paths, demo, media, next_conn: AtomicU64::new(1), web: Mutex::new(web), access }))
    }

    /// Accès en vigueur (adresse publique, proxys de confiance).
    pub fn access(&self) -> Access {
        self.access.read().unwrap().clone()
    }

    /// Règle l'accès depuis la page web (pris en compte tout de suite).
    pub fn set_access(&self, public_url: Option<String>, trusted_proxies: Vec<IpAddr>, by: &str) -> Result<Access> {
        let mut web = self.web.lock().unwrap();
        let mut next = web.clone();
        next.public_url = Some(public_url.clone().unwrap_or_default());
        next.trusted_proxies = Some(trusted_proxies);
        next.save(&self.paths.web_settings())?;
        *web = next;
        let access = web.apply(&self.settings);
        *self.access.write().unwrap() = access.clone();
        let proxies = access.trusted_proxies.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
        self.hub.log(
            Level::Info,
            Source::Security,
            "",
            format!("Accès réglé depuis la page d'administration par « {by} » : adresse publique {}, proxys de confiance {}", access.public_url.as_deref().unwrap_or("aucune"), if proxies.is_empty() { "aucun".into() } else { proxies }),
        );
        Ok(access)
    }

    /// Le guide de première configuration a-t-il été terminé (ou passé) ?
    pub fn setup_done(&self) -> bool {
        self.web.lock().unwrap().setup_done
    }

    pub fn set_setup_done(&self, done: bool) -> Result<()> {
        let mut web = self.web.lock().unwrap();
        let mut next = web.clone();
        next.setup_done = done;
        next.save(&self.paths.web_settings())?;
        *web = next;
        Ok(())
    }

    pub fn security_info(&self) -> SecurityInfo {
        let at_rest = match crate::protect::seal("probe", b"x") {
            Ok(Some((p, _))) => p.describe().to_string(),
            Ok(None) => "AUCUN CHIFFREMENT (ni clé du service ni trousseau) : seuls les droits du dossier protègent les secrets".into(),
            Err(e) => format!("erreur : {e:#}"),
        };
        SecurityInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            host: tls::host_name().unwrap_or_default(),
            listen: self.settings.listen.clone(),
            tls_mode: self.certs.mode().into(),
            fingerprint: self.certs.fingerprint(),
            trusted_proxies: self.access().trusted_proxies.iter().map(|p| p.to_string()).collect(),
            public_url: self.access().public_url,
            settings_file: self.paths.settings.display().to_string(),
            connections_log: self.paths.connections_log().display().to_string(),
            at_rest,
            default_credentials: self.auth.default_credentials(),
            demo: self.demo,
        }
    }

    pub fn server_info(&self) -> crate::api::ServerInfo {
        crate::api::ServerInfo { version: env!("CARGO_PKG_VERSION").into(), protocol: crate::api::PROTOCOL, host: tls::host_name().unwrap_or_default(), demo: self.demo }
    }

    /// Écoute sur les adresses réglées (HTTPS) ; ne rend la main qu'en cas d'erreur d'écoute.
    pub async fn serve(self: &Arc<Self>) -> Result<()> {
        let mut listeners = Vec::new();
        for addr in &self.settings.listen {
            let l = tokio::net::TcpListener::bind(addr.as_str()).await.with_context(|| format!("écoute sur {addr}"))?;
            listeners.push(l);
        }
        self.serve_on(listeners).await
    }

    /// Comme `serve`, sur des sockets déjà ouvertes (essais : port choisi par le système).
    pub async fn serve_on(self: &Arc<Self>, listeners: Vec<tokio::net::TcpListener>) -> Result<()> {
        let tls = self.certs.server_config()?;
        let mut tasks = Vec::new();
        for l in listeners {
            let addr = l.local_addr()?;
            self.hub.log(Level::Info, Source::System, "", format!("Serveur HomeSmart à l'écoute sur https://{addr} (certificat {} : {})", self.certs.mode(), self.certs.fingerprint()));
            tasks.push(tokio::spawn(http::accept_loop(self.clone(), l, tls.clone())));
        }
        for t in tasks {
            t.await.context("écoute")??;
        }
        Ok(())
    }

    /// Relit le certificat (SIGHUP, renouvellement Let's Encrypt).
    pub fn reload_certificate(&self) {
        match self.certs.reload() {
            Ok(fp) => {
                self.conns.record(connlog::ConnRecord::new(connlog::ConnEvent::CertReloaded, IpAddr::from([127, 0, 0, 1])).detail(fp.clone()));
                self.hub.log(Level::Info, Source::Security, "", format!("Certificat TLS rechargé ({fp})"));
            }
            Err(e) => self.hub.log(Level::Warning, Source::Security, "", format!("Certificat TLS non rechargé, l'ancien reste en service : {e:#}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serveur en marche : `reset-admin` / `import` (et un deuxième serveur) refusent ce dossier.
    #[test]
    fn data_dir_lock_is_exclusive_and_released() {
        let dir = std::env::temp_dir().join(format!("hs-lock-{}", std::process::id()));
        let paths = ServerPaths { data: dir.clone(), settings: dir.join("server.json"), logs: dir.clone() };
        let held = paths.lock().unwrap();
        let err = paths.lock().err().expect("deuxième verrou refusé");
        assert!(format!("{err:#}").contains("arrête-le d'abord"), "{err:#}");
        drop(held);
        paths.lock().expect("libéré avec le serveur");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_settings_over_server_json() {
        let base = ServerSettings { public_url: Some("https://maison.example.com".into()), ..ServerSettings::default() };
        assert_eq!(WebSettings::default().apply(&base).public_url.as_deref(), Some("https://maison.example.com"));
        let cleared = WebSettings { public_url: Some(String::new()), ..Default::default() };
        assert_eq!(cleared.apply(&base).public_url, None);
        let web = WebSettings { public_url: Some("https://autre.example.com".into()), trusted_proxies: Some(vec![IpAddr::from([10, 0, 0, 2])]), setup_done: true };
        let a = web.apply(&base);
        assert_eq!(a.public_url.as_deref(), Some("https://autre.example.com"));
        assert_eq!(a.trusted_proxies, vec![IpAddr::from([10, 0, 0, 2])]);
        let dir = std::env::temp_dir().join(format!("hs-web-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("server.web.json");
        web.save(&p).unwrap();
        assert_eq!(WebSettings::load(&p), web);
        std::fs::write(&p, "abîmé").unwrap();
        assert_eq!(WebSettings::load(&p), WebSettings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn public_url_is_normalized() {
        assert_eq!(normalize_public_url(" maison.example.com ").unwrap().as_deref(), Some("https://maison.example.com"));
        assert_eq!(normalize_public_url("https://maison.example.com:8443/").unwrap().as_deref(), Some("https://maison.example.com:8443"));
        assert_eq!(normalize_public_url("").unwrap(), None);
        assert!(normalize_public_url("http://maison.example.com").is_err());
        assert!(normalize_public_url("https://maison.example.com/admin").is_err());
        assert!(normalize_public_url("https://moi@maison.example.com").is_err());
    }

}
