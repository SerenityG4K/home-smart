//! Serveur HomeSmart : le hub (appareils, caméras, IA, journal, secrets) derrière une API HTTPS.
//!
//! - HTTPS seul (`tls`) : une connexion en clair est coupée sans réponse, et notée.
//! - `/api/ws` : le canal temps réel du client de bureau (`ws`, `rpc`, `media`).
//! - `/api/auth/*`, `/api/…` et `/admin` : la page web d'administration (`http`).
//! - Comptes, sessions, essais en série (`auth`) ; journal des connexions (`connlog`).
//!
//! Derrière nginx ou Apache, l'adresse réelle du client vient de `X-Forwarded-For`, crue
//! seulement depuis les proxys déclarés (`trusted_proxies`). S'ils ne la donnent pas : Internet.

pub mod auth;
pub mod connlog;
mod http;
pub mod lan;
mod media;
mod push;
mod rpc;
pub mod tls;
pub mod totp;
pub mod transfer;
pub mod update;
mod webapp;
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
    /// Accès direct depuis Internet, sans proxy : le certificat reconnu du nom public, servi à qui
    /// demande ce nom. Par l'adresse locale, le certificat de `tls` ne change pas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_tls: Option<tls::PublicTls>,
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
        ServerSettings { listen: default_listen(), tls: tls::TlsSettings::Auto, public_tls: None, trusted_proxies: default_proxies(), public_url: None }
    }
}

impl ServerSettings {
    /// `server.json` tel quel (valeurs par défaut s'il manque ou s'il est illisible), sans le créer.
    pub fn read(path: &Path) -> ServerSettings {
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Réglages en vigueur : `server.json`, puis l'écoute et le certificat réglés depuis la page
    /// d'administration (`server.web.json`) par-dessus.
    pub fn effective(paths: &ServerPaths) -> Result<ServerSettings> {
        let mut s = ServerSettings::load_or_create(&paths.settings)?;
        let web = WebSettings::load(&paths.web_settings());
        if let Some(l) = web.listen.filter(|l| !l.is_empty()) {
            s.listen = l;
        }
        if let Some(t) = web.tls {
            s.tls = t;
        }
        Ok(s)
    }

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
        self.lock_waiting(std::env::var_os("HOMESMART_WAIT_LOCK").is_some())
    }

    /// `wait` : redémarrage, l'ancien processus peut encore tenir le verrou quelques instants.
    fn lock_waiting(&self, wait: bool) -> Result<DataLock> {
        std::fs::create_dir_all(&self.data).with_context(|| format!("dossier de données {}", self.data.display()))?;
        let path = self.data.join("server.lock");
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path).with_context(|| format!("verrou {}", path.display()))?;
        // Redémarrage (page, mise à jour) : l'ancien processus libère le verrou en quittant.
        // Un seul verrouillage réussi : sous Windows, reverrouiller par le même fichier échoue
        // (le serveur relancé se croyait alors en double et s'arrêtait).
        let deadline = wait.then(|| std::time::Instant::now() + std::time::Duration::from_secs(20));
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(DataLock(file)),
                Err(std::fs::TryLockError::WouldBlock) if deadline.is_some_and(|t| std::time::Instant::now() < t) => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
                    "{} est déjà utilisé par un autre HomeSmart (le serveur, ou un reset-admin / import en cours) : arrête-le d'abord (Linux : sudo systemctl stop homesmart ; Windows : ferme homesmart-server)",
                    self.data.display()
                ),
                Err(std::fs::TryLockError::Error(e)) => return Err(e).with_context(|| format!("verrou {}", path.display())),
            }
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
    /// Écoute réglée depuis la page (appliquée au redémarrage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<Vec<String>>,
    /// Certificat réglé depuis la page (appliqué au redémarrage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<tls::TlsSettings>,
    /// Mises à jour installées automatiquement la nuit (par défaut : non, seulement signalées).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<bool>,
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

/// Code de sortie qui demande à systemd de relancer le service (`RestartForceExitStatus=75`).
pub const RESTART_EXIT: i32 = 75;

/// Proxy écrit par l'installateur (nginx ou Apache) et le port vers lequel il envoie.
pub fn installed_proxy() -> Option<(&'static str, u16)> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let candidates = [
        ("nginx", "/etc/nginx/sites-available/homesmart.conf"),
        ("nginx", "/etc/nginx/conf.d/homesmart.conf"),
        ("apache", "/etc/apache2/sites-available/homesmart.conf"),
        ("apache", "/etc/httpd/conf.d/homesmart.conf"),
        ("apache", "/etc/httpd/conf/extra/homesmart.conf"),
    ];
    candidates.iter().find_map(|(name, path)| {
        let text = std::fs::read_to_string(path).ok()?;
        let port = text.split("https://127.0.0.1:").nth(1)?.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()?;
        Some((*name, port))
    })
}

/// Écoute tapée dans la page : 1 à 4 adresses `ip:port` valables.
pub fn parse_listen(list: &[String]) -> Result<Vec<std::net::SocketAddr>> {
    let addrs: Vec<std::net::SocketAddr> = list
        .iter()
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .map(|a| a.parse::<std::net::SocketAddr>().map_err(|_| anyhow::anyhow!("« {a} » : écris adresse:port, ex. 0.0.0.0:8130 ou [::]:8130")))
        .collect::<Result<_>>()?;
    if addrs.is_empty() || addrs.len() > 4 {
        anyhow::bail!("de une à quatre adresses d'écoute");
    }
    if addrs.iter().any(|a| a.port() == 0) {
        anyhow::bail!("port 0 : choisis un port (8130 par défaut)");
    }
    Ok(addrs)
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
    /// Adresses où le serveur écoute vraiment (celles de `server.json` si celles de la page n'ont
    /// pas pu servir).
    listening: Mutex<Vec<String>>,
    pub paths: ServerPaths,
    pub demo: bool,
    media: media::Media,
    next_conn: AtomicU64,
    /// Réglages de la page web, et l'accès qui en résulte.
    web: Mutex<WebSettings>,
    access: RwLock<Access>,
    /// Adresses privées traitées comme Internet (la box, un proxy non déclaré), pour la page.
    outside: Mutex<Vec<OutsideNote>>,
    /// Plafonds de connexions.
    limits: http::Limits,
    /// Releases : dernière vérification, demande d'installation.
    pub updates: update::Updates,
}

/// Adresse privée traitée comme Internet, et pourquoi (`lan`).
#[derive(Clone, Debug)]
pub struct OutsideNote {
    pub ip: IpAddr,
    pub why: lan::Outside,
    pub last: chrono::DateTime<chrono::Local>,
}

impl Server {
    /// Prépare le serveur autour d'un hub déjà démarré.
    pub fn new(hub: Arc<Hub>, settings: ServerSettings, paths: ServerPaths, demo: bool) -> Result<Arc<Server>> {
        let conns = Arc::new(connlog::ConnLog::open(Some(paths.connections_log())));
        let alert_hub = hub.clone();
        let auth = auth::Auth::open(paths.accounts(), conns.clone(), Box::new(move |level, msg| alert_hub.log(level, Source::Security, "", msg)))?;
        let web = WebSettings::load(&paths.web_settings());
        let mut settings = settings;
        let public = settings.public_tls.clone();
        let load = |t: &tls::TlsSettings| tls::Certs::load_with(t, public.as_ref(), &paths.data);
        let mut certs = load(&settings.tls);
        // Certificat réglé depuis la page et devenu illisible : celui de server.json, plutôt qu'un
        // serveur qui ne démarre plus (et une page injoignable pour corriger).
        if let (Err(e), true) = (&certs, web.tls.is_some()) {
            hub.log(Level::Warning, Source::Security, "", format!("Certificat réglé depuis la page inutilisable ({e:#}) : retour à celui de l'installation"));
            settings.tls = ServerSettings::read(&paths.settings).tls;
            certs = load(&settings.tls);
        }
        // Celui de server.json aussi : l'auto-signé, que les clients demanderont d'accepter. Les
        // programmations et les alarmes de la maison ne s'arrêtent pas pour un certificat.
        if let (Err(e), true) = (&certs, settings.tls != tls::TlsSettings::Auto) {
            hub.log(Level::Warning, Source::Security, "", format!("Certificat de server.json inutilisable ({e:#}) : certificat auto-signé à la place, jusqu'à ce qu'il soit corrigé et le serveur redémarré"));
            settings.tls = tls::TlsSettings::Auto;
            certs = load(&settings.tls);
        }
        let certs = certs?;
        let media = media::Media::new(&hub);
        let access = RwLock::new(web.apply(&settings));
        let listening = Mutex::new(settings.listen.clone());
        Ok(Arc::new(Server { hub, auth, conns, certs, settings, listening, paths, demo, media, next_conn: AtomicU64::new(1), web: Mutex::new(web), access, outside: Mutex::default(), limits: http::Limits::default(), updates: update::Updates::default() }))
    }

    /// Une adresse privée vient d'être traitée comme Internet : dit une fois au journal (par
    /// adresse et par raison), et gardé pour la page Réseau.
    pub fn note_outside(&self, ip: IpAddr, why: lan::Outside) {
        let first = {
            let mut list = self.outside.lock().unwrap();
            match list.iter_mut().find(|n| n.ip == ip && n.why == why) {
                Some(n) => {
                    n.last = chrono::Local::now();
                    false
                }
                None => {
                    if list.len() >= 16 {
                        list.remove(0);
                    }
                    list.push(OutsideNote { ip, why, last: chrono::Local::now() });
                    true
                }
            }
        };
        if first {
            let msg = match why {
                lan::Outside::Gateway => format!(
                    "Connexions venant de {ip}, la passerelle de ce réseau, traitées comme venant d'Internet (la box réécrit sans doute l'adresse des connexions qu'elle redirige, ou c'est Docker) : double authentification exigée, admin/admin refusé"
                ),
                lan::Outside::UndeclaredProxy => format!(
                    "Connexions relayées par {ip}, un proxy absent des proxys de confiance, traitées comme venant d'Internet (le vrai client est inconnu) : double authentification exigée, admin/admin refusé. Si c'est ton proxy, déclare-le sur la page Réseau"
                ),
                lan::Outside::GatewayProxy => format!(
                    "Connexions relayées par {ip}, la passerelle de ce réseau déclarée proxy de confiance, traitées comme venant d'Internet (un visiteur peut arriver avec son adresse et écrire ce qu'il veut) : double authentification exigée, admin/admin refusé"
                ),
                lan::Outside::SilentProxy => format!(
                    "Connexions relayées par {ip}, un proxy de confiance qui ne donne pas lisiblement l'adresse de son client, traitées comme venant d'Internet : double authentification exigée, admin/admin refusé. Règle-le pour qu'il envoie X-Forwarded-For (modèles dans docs/SERVER.md)"
                ),
            };
            self.hub.log(Level::Warning, Source::Security, "", msg);
        }
    }

    /// Réglages faits dans la page.
    pub fn web_settings(&self) -> WebSettings {
        self.web.lock().unwrap().clone()
    }

    /// Mises à jour automatiques (la nuit) : oui ou non.
    pub fn set_auto_update(&self, enabled: bool, by: &str) -> Result<()> {
        let mut web = self.web.lock().unwrap();
        let mut next = web.clone();
        next.auto_update = Some(enabled);
        next.save(&self.paths.web_settings())?;
        *web = next;
        drop(web);
        let msg = if enabled {
            format!("Mises à jour automatiques activées depuis la page d'administration par « {by} » : une nouvelle release signée est installée la nuit (3 h – 5 h)")
        } else {
            format!("Mises à jour automatiques désactivées depuis la page d'administration par « {by} » : les nouvelles versions sont seulement signalées")
        };
        self.hub.log(Level::Warning, Source::Security, "", msg);
        Ok(())
    }

    pub fn outside_notes(&self) -> Vec<OutsideNote> {
        self.outside.lock().unwrap().clone()
    }

    /// Réglages d'écoute et de certificat faits dans la page (`None` : ceux de l'installation).
    pub fn network_from_page(&self) -> (Option<Vec<String>>, Option<tls::TlsSettings>) {
        let w = self.web.lock().unwrap();
        (w.listen.clone(), w.tls.clone())
    }

    /// Écoute et certificat réglés depuis la page (`None` : revenir à ceux de l'installation) ;
    /// appliqués au redémarrage.
    pub fn set_network(&self, listen: Option<Vec<String>>, tls: Option<tls::TlsSettings>, by: &str) -> Result<()> {
        let mut web = self.web.lock().unwrap();
        let mut next = web.clone();
        next.listen = listen.clone();
        next.tls = tls.clone();
        next.save(&self.paths.web_settings())?;
        *web = next;
        let what = match (&listen, &tls) {
            (None, None) => "retour aux réglages de l'installation".to_string(),
            _ => format!(
                "écoute {}, certificat {}",
                listen.map(|l| l.join(", ")).unwrap_or_else(|| "de l'installation".into()),
                match tls {
                    Some(tls::TlsSettings::Files { cert, .. }) => format!("fichiers ({})", cert.display()),
                    Some(tls::TlsSettings::Auto) => "auto-signé".into(),
                    None => "de l'installation".into(),
                }
            ),
        };
        self.hub.log(Level::Warning, Source::Security, "", format!("Réseau réglé depuis la page d'administration par « {by} » : {what} ; le serveur redémarre"));
        Ok(())
    }

    /// Redémarre le serveur dans une seconde (le temps de répondre à la page) : sous systemd, en
    /// quittant avec `RESTART_EXIT` (le service est relancé) ; sinon en se relançant lui-même.
    pub fn restart_soon(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
            me.hub.shutdown_all().await;
            if std::env::var_os("INVOCATION_ID").is_some() {
                std::process::exit(RESTART_EXIT);
            }
            // Programme mis à jour pendant qu'il tournait : l'ancien a été renommé en `.old`, le
            // nouveau est à l'emplacement d'origine.
            if let Ok(exe) = std::env::current_exe().map(|p| p.to_string_lossy().strip_suffix(".old").map(std::path::PathBuf::from).unwrap_or(p)) {
                let mut cmd = std::process::Command::new(exe);
                cmd.args(std::env::args_os().skip(1)).env("HOMESMART_WAIT_LOCK", "1");
                cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000 | 0x0000_0008); // CREATE_NO_WINDOW | DETACHED_PROCESS
                }
                if let Err(e) = cmd.spawn() {
                    tracing::error!("redémarrage du serveur impossible : {e}");
                    return;
                }
            }
            std::process::exit(0);
        });
    }

    /// Adresses où le serveur écoute.
    pub fn listening(&self) -> Vec<String> {
        self.listening.lock().unwrap().clone()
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
            listen: self.listening(),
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
        crate::api::ServerInfo { version: env!("CARGO_PKG_VERSION").into(), protocol: crate::api::PROTOCOL, host: tls::host_name().unwrap_or_default(), demo: self.demo, zone: Some(crate::api::local_zone()) }
    }

    /// Écoute sur les adresses réglées (HTTPS) ; ne rend la main qu'en cas d'erreur d'écoute.
    pub async fn serve(self: &Arc<Self>) -> Result<()> {
        async fn bind_all(addrs: &[String]) -> Result<Vec<tokio::net::TcpListener>> {
            let mut listeners = Vec::new();
            for addr in addrs {
                listeners.push(tokio::net::TcpListener::bind(addr.as_str()).await.with_context(|| format!("écoute sur {addr}"))?);
            }
            Ok(listeners)
        }
        let listeners = match bind_all(&self.settings.listen).await {
            Ok(l) => l,
            // Écoute réglée depuis la page impossible : celle de l'installation, pour rester joignable.
            Err(e) if self.web.lock().unwrap().listen.is_some() => {
                let base = ServerSettings::read(&self.paths.settings).listen;
                self.hub.log(Level::Warning, Source::Security, "", format!("Écoute réglée depuis la page impossible ({e:#}) : retour à {} (installation)", base.join(", ")));
                let l = bind_all(&base).await?;
                *self.listening.lock().unwrap() = base;
                l
            }
            Err(e) => return Err(e),
        };
        self.serve_on(listeners).await
    }

    /// Comme `serve`, sur des sockets déjà ouvertes (essais : port choisi par le système).
    pub async fn serve_on(self: &Arc<Self>, listeners: Vec<tokio::net::TcpListener>) -> Result<()> {
        let (tls, outside) = (self.certs.server_config()?, self.certs.outside_config()?);
        tokio::spawn(push::run(self.clone()));
        if self.settings.public_tls.is_some() {
            tokio::spawn(watch_public_certificate(self.clone()));
        }
        let mut tasks = Vec::new();
        for l in listeners {
            let addr = l.local_addr()?;
            self.hub.log(Level::Info, Source::System, "", format!("Serveur HomeSmart à l'écoute sur https://{addr} (certificat {} : {})", self.certs.mode(), self.certs.fingerprint()));
            tasks.push(tokio::spawn(http::accept_loop(self.clone(), l, tls.clone(), outside.clone())));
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

/// Certificat du nom public absent ou proche de sa fin : son renouvellement a échoué, et Let's
/// Encrypt n'écrit plus pour le dire. Une alerte par jour, sinon l'adresse publique s'arrête sans bruit.
async fn watch_public_certificate(server: Arc<Server>) {
    loop {
        if let Some(why) = server.certs.public_status(server.access().public_url.as_deref()).and_then(|s| public_certificate_problem(&s, chrono::Utc::now())) {
            server.hub.log(Level::Warning, Source::Security, "", format!("{why}. Sur le serveur : « sudo certbot renew --cert-name homesmart » dit pourquoi"));
        }
        tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
    }
}

fn public_certificate_problem(s: &tls::PublicStatus, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    if let Some(e) = &s.error {
        return Some(format!("Certificat de l'adresse publique pas servi ({e}) : les navigateurs la refusent"));
    }
    let left = s.until? - now;
    if left < chrono::Duration::zero() {
        return Some("Le certificat de l'adresse publique a expiré : les navigateurs la refusent".into());
    }
    (left < chrono::Duration::days(10)).then(|| format!("Le certificat de l'adresse publique expire dans {} jour(s) et n'a pas été renouvelé", left.num_days()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_that_is_not_renewed_is_said() {
        let now = chrono::Utc::now();
        let s = |days: i64| tls::PublicStatus { cert: "c".into(), until: Some(now + chrono::Duration::days(days)), error: None };
        assert_eq!(public_certificate_problem(&s(29), now), None);
        assert!(public_certificate_problem(&s(5), now).unwrap().contains("5 jour"));
        assert!(public_certificate_problem(&s(-1), now).unwrap().contains("expiré"));
        assert!(public_certificate_problem(&tls::PublicStatus { error: Some("absent".into()), ..s(50) }, now).unwrap().contains("absent"));
    }

    /// Certificat de `server.json` inutilisable : la maison tourne quand même, avec l'auto-signé, et le
    /// journal le dit.
    #[tokio::test]
    async fn a_bad_certificate_does_not_stop_the_house() {
        let dir = std::env::temp_dir().join(format!("hs-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::new(dir.join("homesmart.json")).unwrap();
        let paths = ServerPaths { data: dir.clone(), settings: dir.join("server.json"), logs: dir.clone() };
        let settings = ServerSettings { tls: tls::TlsSettings::Files { cert: dir.join("absent.pem"), key: dir.join("absent.key") }, ..Default::default() };
        let server = Server::new(hub.clone(), settings, paths, false).unwrap();
        assert_eq!(server.certs.mode(), "auto");
        assert!(hub.alerts_after(0).iter().any(|e| e.level == Level::Warning && e.message.contains("absent.pem")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Réglages d'avant : sans certificat public. Avec : relus tels quels.
    #[test]
    fn public_certificate_is_optional_in_the_settings() {
        let old: ServerSettings = serde_json::from_str(r#"{ "listen": ["0.0.0.0:8130"], "tls": { "mode": "auto" } }"#).unwrap();
        assert_eq!(old.public_tls, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("public_tls"));
        let new: ServerSettings = serde_json::from_str(r#"{ "tls": { "mode": "auto" }, "public_tls": { "cert": "/etc/homesmart/tls/fullchain.pem", "key": "/etc/homesmart/tls/privkey.pem" } }"#).unwrap();
        assert_eq!(new.public_tls.unwrap().cert, Path::new("/etc/homesmart/tls/fullchain.pem"));
    }

    /// Serveur relancé (`HOMESMART_WAIT_LOCK`) : il prend le verrou dès qu'il est libre, attend
    /// tant que l'ancien le tient, et un dossier vraiment occupé reste refusé sans attente.
    #[test]
    fn relaunched_server_takes_the_lock() {
        let dir = std::env::temp_dir().join(format!("hs-lock-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = ServerPaths { data: dir.clone(), settings: dir.join("server.json"), logs: dir.clone() };
        let first = paths.lock_waiting(true).expect("verrou libre, pris du premier coup");
        let held = std::sync::Arc::new(std::sync::Mutex::new(Some(first)));
        let release = held.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            release.lock().unwrap().take();
        });
        let second = paths.lock_waiting(true).expect("pris dès que l'ancien le rend");
        t.join().unwrap();
        assert!(paths.lock_waiting(false).is_err(), "occupé, sans attente : refusé");
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        let web = WebSettings { public_url: Some("https://autre.example.com".into()), trusted_proxies: Some(vec![IpAddr::from([10, 0, 0, 2])]), setup_done: true, ..Default::default() };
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


    #[test]
    fn listen_from_the_page() {
        assert_eq!(parse_listen(&["0.0.0.0:8130".into()]).unwrap().len(), 1);
        assert_eq!(parse_listen(&[" 127.0.0.1:9000 ".into(), "[::]:9000".into(), "".into()]).unwrap().len(), 2);
        assert!(parse_listen(&[]).is_err());
        assert!(parse_listen(&["maison:8130".into()]).is_err());
        assert!(parse_listen(&["0.0.0.0:0".into()]).is_err());
        assert!(parse_listen(&vec!["127.0.0.1:1".to_string(); 5]).is_err());
        // Écoute et certificat de la page par-dessus server.json, gardés au rechargement.
        let dir = std::env::temp_dir().join(format!("hs-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = ServerPaths { data: dir.clone(), settings: dir.join("server.json"), logs: dir.clone() };
        std::fs::write(&paths.settings, r#"{"listen":["0.0.0.0:8130"]}"#).unwrap();
        assert_eq!(ServerSettings::effective(&paths).unwrap().listen, vec!["0.0.0.0:8130".to_string()]);
        let web = WebSettings { listen: Some(vec!["127.0.0.1:9130".into()]), tls: Some(tls::TlsSettings::Auto), ..Default::default() };
        web.save(&paths.web_settings()).unwrap();
        assert_eq!(ServerSettings::effective(&paths).unwrap().listen, vec!["127.0.0.1:9130".to_string()]);
        assert_eq!(ServerSettings::read(&paths.settings).listen, vec!["0.0.0.0:8130".to_string()], "server.json inchangé");
        let _ = std::fs::remove_dir_all(&dir);
    }

}
