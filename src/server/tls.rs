//! Certificat TLS du serveur. HTTPS seul : il n'existe pas de mode en clair.
//!
//! - `auto` (par défaut) : certificat auto-signé créé au premier lancement (ECDSA P-256) ; la clé
//!   privée est chiffrée au repos (`protect`). Le client retient son empreinte à la première
//!   connexion, puis refuse tout autre certificat.
//! - `files` : certificat et clé fournis (Let's Encrypt via certbot…), relus à la demande
//!   (`systemctl reload homesmart` → SIGHUP) sans couper les connexions en cours.

use anyhow::{anyhow, bail, Context, Result};
use rustls::crypto::ring::sign::any_supported_type;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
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
}

impl std::fmt::Debug for Certs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Certs({})", self.fingerprint())
    }
}

impl Certs {
    pub fn load(settings: &TlsSettings, data_dir: &Path) -> Result<Arc<Certs>> {
        let key = load_key(settings, data_dir)?;
        Ok(Arc::new(Certs { settings: settings.clone(), data_dir: data_dir.to_path_buf(), current: RwLock::new(Arc::new(key)) }))
    }

    /// Relit le certificat (renouvellement) ; garde l'ancien en cas d'erreur.
    pub fn reload(&self) -> Result<String> {
        let key = load_key(&self.settings, &self.data_dir)?;
        *self.current.write().unwrap() = Arc::new(key);
        Ok(self.fingerprint())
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

    /// Configuration rustls : TLS 1.3 et 1.2, HTTP/1.1.
    pub fn server_config(self: &Arc<Self>) -> Result<Arc<rustls::ServerConfig>> {
        let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .context("versions TLS")?
            .with_no_client_auth()
            .with_cert_resolver(self.clone());
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(cfg))
    }
}

impl ResolvesServerCert for Certs {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.read().unwrap().clone())
    }
}

fn certified(chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> Result<CertifiedKey> {
    if chain.is_empty() {
        bail!("aucun certificat dans le fichier");
    }
    let signer = any_supported_type(&key).map_err(|e| anyhow!("clé privée non prise en charge : {e}"))?;
    Ok(CertifiedKey::new(chain, signer))
}

fn load_key(settings: &TlsSettings, data_dir: &Path) -> Result<CertifiedKey> {
    match settings {
        TlsSettings::Files { cert, key } => {
            let chain = CertificateDer::pem_file_iter(cert)
                .with_context(|| format!("certificat {}", cert.display()))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .with_context(|| format!("certificat {}", cert.display()))?;
            let key = PrivateKeyDer::from_pem_file(key).with_context(|| format!("clé privée {}", key.display()))?;
            certified(chain, key)
        }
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
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut params = rcgen::CertificateParams::new(names)?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "HomeSmart");
    params.distinguished_name.push(rcgen::DnType::OrganizationName, "HomeSmart (auto-signé)");
    params.subject_alt_names.push(rcgen::SanType::IpAddress(std::net::IpAddr::from([127, 0, 0, 1])));
    use chrono::Datelike;
    let ymd = |d: chrono::NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    let today = chrono::Utc::now().date_naive();
    params.not_before = ymd(today - chrono::Duration::days(1));
    params.not_after = ymd(today + chrono::Duration::days(3650));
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
}
