//! Déménagement des données vers un autre serveur (PC Windows → serveur Linux).
//!
//! Les secrets sont chiffrés au repos par la machine (DPAPI, clé du service) : ils ne se relisent
//! pas ailleurs. `export` les déchiffre ici et range tout dans un seul fichier, chiffré par une
//! phrase secrète (Argon2id + AES-256-GCM) ; `import` le déchiffre sur le nouveau serveur, qui
//! rechiffre aussitôt avec sa propre protection.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

const FORMAT: &str = "homesmart-transfer/1";
/// Fichiers ordinaires recopiés tels quels (à côté de la configuration).
const PLAIN_FILES: [&str; 3] = ["energy.json", "journal.jsonl", "presence.json"];
const FACES: &str = "faces.json";

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    salt: String,
    m_kib: u32,
    t: u32,
    nonce: String,
    data: String,
}

#[derive(Serialize, Deserialize)]
struct Inner {
    /// Configuration complète, secrets compris.
    config: Value,
    files: BTreeMap<String, String>,
    /// Galerie des visages (JSON en clair, base64), si elle existe.
    #[serde(default)]
    faces: Option<String>,
    /// Données des intégrations Home Assistant, mots de passe compris (JSON en clair, base64).
    #[serde(default)]
    integrations: Option<String>,
    /// Données des protocoles natifs (appareils connus, clés), par protocole, de la même façon.
    #[serde(default)]
    native: BTreeMap<String, String>,
}

fn key(passphrase: &str, salt: &[u8], m_kib: u32, t: u32) -> Result<[u8; 32]> {
    let params = argon2::Params::new(m_kib, t, 1, Some(32)).map_err(|e| anyhow!("Argon2 : {e}"))?;
    let mut out = [0u8; 32];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params).hash_password_into(passphrase.as_bytes(), salt, &mut out).map_err(|e| anyhow!("Argon2 : {e}"))?;
    Ok(out)
}

/// Rassemble la configuration (dont `config_path`) et ses fichiers dans `out`, chiffré par
/// `passphrase`. Renvoie le nombre de secrets emportés.
pub fn export(config_path: &Path, out: &Path, passphrase: &str) -> Result<usize> {
    use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
    if passphrase.chars().count() < 12 {
        bail!("phrase secrète trop courte (12 caractères au moins)");
    }
    let cfg = crate::config::Config::load(config_path)?;
    let secrets = cfg.clone().take_secrets().count();
    let mut files = BTreeMap::new();
    for name in PLAIN_FILES {
        if let Ok(text) = std::fs::read_to_string(config_path.with_file_name(name)) {
            files.insert(name.to_string(), text);
        }
    }
    let faces = crate::protect::read_file(&config_path.with_file_name(FACES), "faces")?.map(|(plain, _)| B64.encode(plain));
    let integrations = crate::protect::read_file(&crate::ha::store_path(config_path), crate::ha::STORE_AS)?.map(|(plain, _)| B64.encode(plain));
    let mut native = BTreeMap::new();
    for p in crate::native::Protocol::ALL {
        if let Some((plain, _)) = crate::protect::read_file(&crate::native::store_path(config_path, p), p.id())? {
            native.insert(p.id().to_string(), B64.encode(plain));
        }
    }
    let inner = serde_json::to_vec(&Inner { config: serde_json::to_value(&cfg)?, files, faces, integrations, native })?;
    let mut salt = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut salt);
    let (m_kib, t) = (64 * 1024, 3);
    let k = key(passphrase, &salt, m_kib, t)?;
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&k).map_err(|_| anyhow!("clé"))?;
    let nonce = aes_gcm::Aes256Gcm::generate_nonce(&mut OsRng);
    let data = cipher.encrypt(&nonce, aes_gcm::aead::Payload { msg: &inner, aad: FORMAT.as_bytes() }).map_err(|_| anyhow!("chiffrement"))?;
    let env = Envelope { format: FORMAT.into(), salt: B64.encode(salt), m_kib, t, nonce: B64.encode(nonce), data: B64.encode(data) };
    crate::protect::write_private(out, &serde_json::to_vec(&env)?).with_context(|| format!("écriture de {}", out.display()))?;
    Ok(secrets)
}

/// Installe un fichier `export` dans la configuration `config_path` (qui ne doit pas exister,
/// sauf `force`). Les secrets sont rechiffrés avec la protection de cette machine.
pub fn import(file: &Path, config_path: &Path, passphrase: &str, force: bool) -> Result<usize> {
    use aes_gcm::aead::{Aead, KeyInit};
    if config_path.exists() && !force {
        bail!("{} existe déjà : ajoute --force pour le remplacer", config_path.display());
    }
    let env: Envelope = serde_json::from_slice(&std::fs::read(file).with_context(|| format!("lecture de {}", file.display()))?).context("fichier de transfert abîmé")?;
    if env.format != FORMAT {
        bail!("format de transfert inconnu : {}", env.format);
    }
    let k = key(passphrase, &B64.decode(&env.salt)?, env.m_kib.min(1 << 20), env.t.min(16))?;
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&k).map_err(|_| anyhow!("clé"))?;
    let nonce = B64.decode(&env.nonce)?;
    if nonce.len() != 12 {
        bail!("fichier de transfert abîmé");
    }
    let plain = cipher
        .decrypt(aes_gcm::Nonce::from_slice(&nonce), aes_gcm::aead::Payload { msg: &B64.decode(&env.data)?, aad: FORMAT.as_bytes() })
        .map_err(|_| anyhow!("phrase secrète incorrecte, ou fichier abîmé"))?;
    let inner: Inner = serde_json::from_slice(&plain)?;
    let cfg: crate::config::Config = serde_json::from_value(inner.config).context("configuration transférée illisible")?;
    let secrets = cfg.clone().take_secrets().count();
    if let Some(dir) = config_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    cfg.save(config_path)?;
    for (name, text) in inner.files {
        if PLAIN_FILES.contains(&name.as_str()) {
            crate::protect::write_private(&config_path.with_file_name(&name), text.as_bytes())?;
        }
    }
    if let Some(faces) = inner.faces {
        crate::protect::write_file(&config_path.with_file_name(FACES), "faces", &B64.decode(faces)?)?;
    }
    if let Some(data) = inner.integrations {
        crate::protect::write_file(&crate::ha::store_path(config_path), crate::ha::STORE_AS, &B64.decode(data)?)?;
        // Celles d'avant une mise à jour allaient avec les données remplacées.
        let _ = std::fs::remove_file(crate::ha::before_path(config_path));
    }
    for p in crate::native::Protocol::ALL {
        if let Some(data) = inner.native.get(p.id()) {
            crate::protect::write_file(&crate::native::store_path(config_path, p), p.id(), &B64.decode(data)?)?;
        }
    }
    Ok(secrets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_secrets_and_files() {
        let dir = std::env::temp_dir().join(format!("hs-transfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("pc").join("homesmart.json");
        let mut cfg = crate::config::Config::default();
        cfg.devices.push(crate::config::DeviceConfig { id: "dev1".into(), key: "0123456789abcdef".into(), name: "Prise".into(), ..Default::default() });
        cfg.save(&src).unwrap();
        std::fs::write(src.with_file_name("energy.json"), "{\"devices\":{}}").unwrap();
        crate::protect::write_file(&crate::ha::store_path(&src), crate::ha::STORE_AS, b"{\"core.config_entries\":\"jeton-hue\"}").unwrap();
        let bundle = dir.join("maison.hstransfer");
        assert!(export(&src, &bundle, "court").is_err());
        assert_eq!(export(&src, &bundle, "une phrase assez longue").unwrap(), 1);
        let raw = std::fs::read_to_string(&bundle).unwrap();
        assert!(!raw.contains("0123456789abcdef") && !raw.contains("jeton-hue"), "secret en clair dans le transfert");
        let dst = dir.join("srv").join("homesmart.json");
        assert!(import(&bundle, &dst, "mauvaise phrase secrète", false).is_err());
        assert_eq!(import(&bundle, &dst, "une phrase assez longue", false).unwrap(), 1);
        assert!(import(&bundle, &dst, "une phrase assez longue", false).is_err(), "pas d'écrasement sans --force");
        let back = crate::config::Config::load(&dst).unwrap();
        assert_eq!(back.devices[0].key, "0123456789abcdef");
        assert!(!std::fs::read_to_string(&dst).unwrap().contains("0123456789abcdef"), "secret rangé à part");
        assert!(dst.with_file_name("energy.json").exists());
        let (kept, _) = crate::protect::read_file(&crate::ha::store_path(&dst), crate::ha::STORE_AS).unwrap().unwrap();
        assert!(String::from_utf8_lossy(&kept).contains("jeton-hue"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
