//! Certificat TLS du serveur. HTTPS seul : il n'existe pas de mode en clair.
//!
//! - `auto` (par défaut) : certificat auto-signé créé au premier lancement (ECDSA P-256) ; la clé
//!   privée est chiffrée au repos (`protect`). Le client retient son empreinte à la première
//!   connexion, puis refuse tout autre certificat.
//! - `files` : certificat et clé fournis (Let's Encrypt via certbot…), relus à la demande
//!   (`systemctl reload homesmart` → SIGHUP) sans couper les connexions en cours.
//!
//! Accès direct depuis Internet (sans proxy) : `public_tls` ajoute le certificat reconnu du nom
//! public. Il n'est servi qu'à qui demande ce nom ; par l'adresse locale, le serveur garde celui que
//! les clients de la maison ont retenu, et un renouvellement ne les dérange pas. Une connexion venue
//! d'Internet qui ne demande pas ce nom n'obtient aucun certificat : les robots qui essaient toutes
//! les adresses n'apprennent pas qu'il y a un HomeSmart ici.

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use rustls::crypto::ring::sign::any_supported_type;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Réglages TLS (`server.json`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TlsSettings {
    /// Certificat auto-signé, créé et gardé dans le dossier de données.
    #[default]
    Auto,
    /// Certificat (chaîne complète, PEM) et clé privée (PEM) fournis.
    Files { cert: PathBuf, key: PathBuf },
}

/// Certificat reconnu du nom public (Let's Encrypt), en plus de celui de la maison.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PublicTls {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// Ce que la page d'administration en montre.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PublicStatus {
    pub cert: String,
    pub until: Option<DateTime<Utc>>,
    /// Pourquoi il n'est pas servi.
    pub error: Option<String>,
}

/// Empreinte SHA-256 d'un certificat, en « AB:CD:… ».
pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Empreinte du certificat, lue sans la clé privée (`homesmart-server fingerprint` en root, hors
/// du service : la clé privée, elle, ne s'ouvre qu'avec la clé du service).
pub fn fingerprint_of(settings: &TlsSettings, data_dir: &Path) -> Result<String> {
    let path = match settings {
        TlsSettings::Auto => data_dir.join("tls").join("cert.pem"),
        TlsSettings::Files { cert, .. } => cert.clone(),
    };
    let first = CertificateDer::pem_file_iter(&path)
        .with_context(|| format!("certificat {} (le serveur a-t-il déjà démarré ?)", path.display()))?
        .next()
        .ok_or_else(|| anyhow!("aucun certificat dans {}", path.display()))?
        .with_context(|| format!("certificat {}", path.display()))?;
    Ok(fingerprint(first.as_ref()))
}

/// Le certificat en service, remplaçable à chaud.
pub struct Certs {
    settings: TlsSettings,
    data_dir: PathBuf,
    current: RwLock<Arc<CertifiedKey>>,
    public: Option<PublicTls>,
    /// Chargé, ou la raison pour laquelle il ne l'est pas (pas encore obtenu, illisible).
    public_current: RwLock<Option<std::result::Result<Arc<CertifiedKey>, String>>>,
}

impl std::fmt::Debug for Certs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Certs({})", self.fingerprint())
    }
}

impl Certs {
    pub fn load(settings: &TlsSettings, data_dir: &Path) -> Result<Arc<Certs>> {
        let key = load_key(settings, data_dir)?;
        Ok(Arc::new(Certs { settings: settings.clone(), data_dir: data_dir.to_path_buf(), current: RwLock::new(Arc::new(key)), public: None, public_current: RwLock::default() }))
    }

    /// Avec le certificat du nom public. Absent ou illisible, le serveur démarre quand même : la
    /// maison ne dépend pas de Let's Encrypt.
    pub fn load_with(settings: &TlsSettings, public: Option<&PublicTls>, data_dir: &Path) -> Result<Arc<Certs>> {
        let certs = Certs::load(settings, data_dir)?;
        let Some(p) = public else { return Ok(certs) };
        let mut certs = Arc::into_inner(certs).context("certificat déjà partagé")?;
        certs.public = Some(p.clone());
        certs.public_current = RwLock::new(Some(load_public(p).map_err(|e| format!("{e:#}"))));
        Ok(Arc::new(certs))
    }

    /// Relit les certificats (renouvellement) ; garde l'ancien en cas d'erreur.
    pub fn reload(&self) -> Result<String> {
        let key = load_key(&self.settings, &self.data_dir)?;
        *self.current.write().unwrap() = Arc::new(key);
        if let Some(p) = &self.public {
            match load_public(p) {
                Ok(k) => *self.public_current.write().unwrap() = Some(Ok(k)),
                Err(e) => {
                    let mut now = self.public_current.write().unwrap();
                    if !matches!(*now, Some(Ok(_))) {
                        *now = Some(Err(format!("{e:#}")));
                    }
                    return Err(e.context("certificat du nom public"));
                }
            }
        }
        Ok(self.fingerprint())
    }

    /// Le certificat du nom public : fichier, fin de validité, ou pourquoi il n'est pas servi.
    /// `url` : l'adresse publique réglée ; un certificat fait pour un autre nom ne lui sert à rien.
    pub fn public_status(&self, url: Option<&str>) -> Option<PublicStatus> {
        let p = self.public.as_ref()?;
        let host = url.and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_string));
        let now = self.public_current.read().unwrap();
        let (until, error) = match now.as_ref()? {
            Ok(k) => (k.cert.first().and_then(|c| not_after(c.as_ref())), host.filter(|h| !covers(k, h)).map(|h| format!("il n'est pas fait pour {h}"))),
            Err(e) => (None, Some(e.clone())),
        };
        Some(PublicStatus { cert: p.cert.display().to_string(), until, error })
    }

    pub fn fingerprint(&self) -> String {
        self.current.read().unwrap().cert.first().map(|c| fingerprint(c.as_ref())).unwrap_or_default()
    }

    /// Certificat en service (PEM), pour l'épingler côté proxy.
    pub fn leaf_der(&self) -> Vec<u8> {
        self.current.read().unwrap().cert.first().map(|c| c.as_ref().to_vec()).unwrap_or_default()
    }

    pub fn mode(&self) -> &'static str {
        match self.settings {
            TlsSettings::Auto => "auto",
            TlsSettings::Files { .. } => "files",
        }
    }

    /// Le certificat du nom public, si c'est lui que demande ce client.
    fn public_for(&self, hello: &ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let public = self.public_current.read().unwrap();
        let (Some(name), Some(Ok(key))) = (hello.server_name(), public.as_ref()) else { return None };
        covers(key, name).then(|| key.clone())
    }

    /// Configuration rustls : TLS 1.3 et 1.2, HTTP/1.1.
    pub fn server_config(self: &Arc<Self>) -> Result<Arc<rustls::ServerConfig>> {
        config_with(self.clone())
    }

    /// Celle des connexions venues d'Internet : une fois le certificat du nom public obtenu, il n'y a
    /// plus que lui pour elles.
    pub fn outside_config(self: &Arc<Self>) -> Result<Arc<rustls::ServerConfig>> {
        config_with(Arc::new(PublicOnly(self.clone())))
    }
}

fn config_with(resolver: Arc<dyn ResolvesServerCert>) -> Result<Arc<rustls::ServerConfig>> {
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .context("versions TLS")?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

impl ResolvesServerCert for Certs {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.public_for(&hello).or_else(|| Some(self.current.read().unwrap().clone()))
    }
}

/// `Certs::outside_config`.
#[derive(Debug)]
struct PublicOnly(Arc<Certs>);

impl ResolvesServerCert for PublicOnly {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let ready = matches!(*self.0.public_current.read().unwrap(), Some(Ok(_)));
        if ready { self.0.public_for(&hello) } else { self.0.resolve(hello) }
    }
}

/// Ce certificat est-il fait pour ce nom ?
fn covers(key: &CertifiedKey, name: &str) -> bool {
    let (Some(leaf), Ok(name)) = (key.cert.first(), ServerName::try_from(name)) else { return false };
    rustls::server::ParsedCertificate::try_from(leaf).is_ok_and(|c| rustls::client::verify_server_name(&c, &name).is_ok())
}

/// Fin de validité, lue dans le certificat (DER) : deux dates `AAMMJJHHMMSSZ` qui se suivent.
fn not_after(der: &[u8]) -> Option<DateTime<Utc>> {
    let date = |b: &[u8]| -> Option<DateTime<Utc>> {
        let digits = b.strip_prefix(&[0x17, 0x0d])?.strip_suffix(b"Z")?;
        let text = std::str::from_utf8(digits).ok().filter(|t| t.bytes().all(|c| c.is_ascii_digit()))?;
        chrono::NaiveDateTime::parse_from_str(&format!("20{text}"), "%Y%m%d%H%M%S").ok().map(|d| d.and_utc())
    };
    der.windows(30).find_map(|w| date(&w[..15]).and(date(&w[15..])))
}

fn load_public(p: &PublicTls) -> Result<Arc<CertifiedKey>> {
    load_files(&p.cert, &p.key).map(Arc::new)
}

fn certified(chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> Result<CertifiedKey> {
    if chain.is_empty() {
        bail!("aucun certificat dans le fichier");
    }
    let signer = any_supported_type(&key).map_err(|e| anyhow!("clé privée non prise en charge : {e}"))?;
    let key = CertifiedKey::new(chain, signer);
    // Dépareillés (copie interrompue, mauvais fichier choisi), plus aucune connexion n'aboutirait. Un
    // certificat que rustls ne sait pas comparer (X.509 v1) reste accepté, comme avant.
    if let Err(rustls::Error::InconsistentKeys(rustls::InconsistentKeys::KeyMismatch)) = key.keys_match() {
        bail!("la clé privée n'est pas celle de ce certificat");
    }
    Ok(key)
}

/// Chaîne et clé fournies par fichiers (PEM).
fn load_files(cert: &Path, key: &Path) -> Result<CertifiedKey> {
    let chain = CertificateDer::pem_file_iter(cert)
        .with_context(|| format!("certificat {}", cert.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("certificat {}", cert.display()))?;
    let key = PrivateKeyDer::from_pem_file(key).with_context(|| format!("clé privée {}", key.display()))?;
    certified(chain, key)
}

fn load_key(settings: &TlsSettings, data_dir: &Path) -> Result<CertifiedKey> {
    match settings {
        TlsSettings::Files { cert, key } => load_files(cert, key),
        TlsSettings::Auto => {
            let dir = data_dir.join("tls");
            let cert_path = dir.join("cert.pem");
            let key_path = dir.join("key.json");
            let existing = std::fs::read(&cert_path).ok().zip(crate::protect::read_file(&key_path, "tls-key")?.map(|(k, _)| k));
            let (cert_pem, key_pem) = match existing {
                Some(pair) => pair,
                None => {
                    let (c, k) = self_signed()?;
                    std::fs::create_dir_all(&dir)?;
                    if !matches!(crate::protect::write_file(&key_path, "tls-key", k.as_bytes())?, crate::protect::Stored::Sealed(_)) {
                        tracing::warn!("clé privée TLS écrite SANS chiffrement : aucune clé du service ni trousseau sur ce système");
                    }
                    crate::protect::write_private(&cert_path, c.as_bytes())?;
                    (c.into_bytes(), k.into_bytes())
                }
            };
            let chain = CertificateDer::pem_slice_iter(&cert_pem).collect::<std::result::Result<Vec<_>, _>>().context("certificat auto-signé abîmé")?;
            let key = PrivateKeyDer::from_pem_slice(&key_pem).context("clé TLS abîmée")?;
            certified(chain, key)
        }
    }
}

/// Certificat auto-signé : noms « homesmart », « localhost » et celui de la machine.
fn self_signed() -> Result<(String, String)> {
    let mut names = vec!["homesmart".to_string(), "localhost".to_string()];
    if let Some(h) = host_name().filter(|h| !h.is_empty()) {
        names.push(h.to_lowercase());
    }
    self_signed_for(names, 3650)
}

fn self_signed_for(names: Vec<String>, days: i64) -> Result<(String, String)> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut params = rcgen::CertificateParams::new(names)?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "HomeSmart");
    params.distinguished_name.push(rcgen::DnType::OrganizationName, "HomeSmart (auto-signé)");
    params.subject_alt_names.push(rcgen::SanType::IpAddress(std::net::IpAddr::from([127, 0, 0, 1])));
    use chrono::Datelike;
    let ymd = |d: chrono::NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    let today = chrono::Utc::now().date_naive();
    params.not_before = ymd(today - chrono::Duration::days(1));
    params.not_after = ymd(today + chrono::Duration::days(days));
    let cert = params.self_signed(&key)?;
    Ok((cert.pem(), key.serialize_pem()))
}

/// Nom de la machine.
pub fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_certificate_is_created_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("hs-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = Certs::load(&TlsSettings::Auto, &dir).unwrap();
        let fp = a.fingerprint();
        assert_eq!(fp.len(), 32 * 3 - 1, "{fp}");
        let b = Certs::load(&TlsSettings::Auto, &dir).unwrap();
        assert_eq!(b.fingerprint(), fp, "même certificat au redémarrage");
        assert_eq!(b.reload().unwrap(), fp);
        // La clé privée n'est pas en clair sur le disque (Windows : DPAPI).
        let key = std::fs::read_to_string(dir.join("tls").join("key.json")).unwrap();
        if cfg!(windows) {
            assert!(!key.contains("PRIVATE KEY"), "clé en clair");
        }
        a.server_config().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_mode_reads_pem() {
        let dir = std::env::temp_dir().join(format!("hs-tls-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (c, k) = self_signed().unwrap();
        std::fs::write(dir.join("fullchain.pem"), &c).unwrap();
        std::fs::write(dir.join("privkey.pem"), &k).unwrap();
        let s = TlsSettings::Files { cert: dir.join("fullchain.pem"), key: dir.join("privkey.pem") };
        let certs = Certs::load(&s, &dir).unwrap();
        assert_eq!(certs.mode(), "files");
        let e = Certs::load(&TlsSettings::Files { cert: dir.join("absent.pem"), key: dir.join("privkey.pem") }, &dir).unwrap_err();
        assert!(format!("{e:#}").contains("absent.pem"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Empreinte du certificat que reçoit un client qui demande ce nom (ou une adresse).
    fn served(certs: &Arc<Certs>, name: &str) -> String {
        served_by(certs.server_config().unwrap(), name).unwrap()
    }

    /// `None` : poignée de main refusée.
    fn served_by(config: Arc<rustls::ServerConfig>, name: &str) -> Option<String> {
        #[derive(Debug)]
        struct Any;
        impl rustls::client::danger::ServerCertVerifier for Any {
            fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: rustls::pki_types::UnixTime) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
                Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
                Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
            }
        }
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Any))
            .with_no_client_auth();
        let mut client = rustls::ClientConnection::new(Arc::new(cfg), ServerName::try_from(name.to_string()).unwrap()).unwrap();
        let mut server = rustls::ServerConnection::new(config).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut wire = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut wire).unwrap();
            }
            let mut r = &wire[..];
            while !r.is_empty() {
                server.read_tls(&mut r).unwrap();
                server.process_new_packets().ok()?;
            }
            let mut wire = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut wire).unwrap();
            }
            let mut r = &wire[..];
            while !r.is_empty() {
                client.read_tls(&mut r).unwrap();
                client.process_new_packets().unwrap();
            }
        }
        Some(fingerprint(client.peer_certificates().unwrap()[0].as_ref()))
    }

    /// Nom public : le certificat reconnu. Adresse locale, autre nom : celui de la maison, le même
    /// après un renouvellement.
    #[test]
    fn each_name_gets_its_certificate() {
        let dir = std::env::temp_dir().join(format!("hs-tls-public-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = PublicTls { cert: dir.join("fullchain.pem"), key: dir.join("privkey.pem") };
        // Pas encore obtenu : la maison marche, la page dit pourquoi.
        let certs = Certs::load_with(&TlsSettings::Auto, Some(&p), &dir).unwrap();
        let home = certs.fingerprint();
        assert_eq!(served(&certs, "maison.example.com"), home);
        assert!(certs.public_status(None).unwrap().error.unwrap().contains("fullchain.pem"));
        assert!(certs.reload().is_err());
        assert_eq!(served_by(certs.outside_config().unwrap(), "203.0.113.5").unwrap(), home, "rien d'autre à servir");

        let renew = |days| {
            let (c, k) = self_signed_for(vec!["maison.example.com".into()], days).unwrap();
            std::fs::write(&p.cert, &c).unwrap();
            std::fs::write(&p.key, &k).unwrap();
            fingerprint(CertificateDer::from_pem_slice(c.as_bytes()).unwrap().as_ref())
        };
        let first = renew(90);
        assert_eq!(certs.reload().unwrap(), home);
        assert_eq!(served(&certs, "maison.example.com"), first);
        assert_eq!(served(&certs, "MAISON.example.com"), first, "sans regarder les majuscules");
        for other in ["127.0.0.1", "192.168.1.10", "localhost", "autre.example.com", "x.maison.example.com"] {
            assert_eq!(served(&certs, other), home, "{other}");
        }
        // D'Internet : ce nom, ou rien.
        let outside = certs.outside_config().unwrap();
        assert_eq!(served_by(outside.clone(), "maison.example.com").unwrap(), first);
        for other in ["203.0.113.5", "autre.example.com", "localhost"] {
            assert_eq!(served_by(outside.clone(), other), None, "{other}");
        }
        let st = certs.public_status(Some("https://maison.example.com:8130")).unwrap();
        assert_eq!(st.error, None);
        assert!(certs.public_status(Some("https://nouveau.example.com:8130")).unwrap().error.unwrap().contains("nouveau.example.com"));
        assert_eq!((st.until.unwrap().date_naive() - Utc::now().date_naive()).num_days(), 90);

        let second = renew(80);
        assert_ne!(first, second);
        certs.reload().unwrap();
        assert_eq!(served(&certs, "maison.example.com"), second);
        assert_eq!(served(&certs, "127.0.0.1"), home, "les clients de la maison ne voient rien changer");

        // Copie interrompue entre les deux fichiers : la clé d'un autre certificat n'est pas servie.
        let (_, other_key) = self_signed_for(vec!["maison.example.com".into()], 80).unwrap();
        std::fs::write(&p.key, &other_key).unwrap();
        assert!(format!("{:#}", certs.reload().unwrap_err()).contains("pas celle de ce certificat"));
        assert_eq!(served(&certs, "maison.example.com"), second);
        assert!(Certs::load(&TlsSettings::Files { cert: p.cert.clone(), key: p.key.clone() }, &dir).is_err(), "refusés aussi depuis la page");

        // Renouvellement abîmé : l'ancien reste servi, l'erreur est rendue (elle va au journal).
        std::fs::write(&p.cert, "-----BEGIN CERTIFICATE-----\nabc").unwrap();
        assert!(format!("{:#}", certs.reload().unwrap_err()).contains("nom public"));
        assert_eq!(served(&certs, "maison.example.com"), second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_certificate_dates_are_ignored() {
        assert_eq!(not_after(b""), None);
        assert_eq!(not_after(&[0x17; 29]), None);
        let mut der = vec![0x30, 0x1e];
        for d in ["261227000000Z", "270327235959Z"] {
            der.extend([0x17, 0x0d]);
            der.extend(d.as_bytes());
        }
        assert_eq!(not_after(&der).unwrap().to_rfc3339(), "2027-03-27T23:59:59+00:00");
        for i in 0..der.len() {
            for b in [0u8, 0x17, 0xff, b'9'] {
                let mut bad = der.clone();
                bad[i] = b;
                let _ = not_after(&bad);
                let _ = not_after(&bad[..i]);
            }
        }
        let (c, _) = self_signed().unwrap();
        let der = CertificateDer::from_pem_slice(c.as_bytes()).unwrap();
        assert_eq!(not_after(der.as_ref()).unwrap().date_naive(), Utc::now().date_naive() + chrono::Duration::days(3650));
    }
}
