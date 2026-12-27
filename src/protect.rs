//! Protection au repos des données sensibles : les empreintes des visages, et les clés et mots de
//! passe de la configuration (`config::Secrets`).
//!
//! - **Windows** : DPAPI (`CryptProtectData`, portée utilisateur). La clé dépend du compte Windows
//!   et de son mot de passe : les données ne se relisent qu'avec ce compte, sur ce PC.
//! - **Linux** : une clé AES-256 tirée au hasard est rangée dans le trousseau de la session
//!   (Secret Service : GNOME Keyring, KWallet, KeePassXC…) ; les données sont chiffrées en
//!   AES-256-GCM avec cette clé.
//! - **Serveur (service systemd)** : une clé AES-256 donnée par systemd au démarrage du service
//!   (`LoadCredentialEncrypted=homesmart.key:…`, chiffrée par `systemd-creds` avec la puce TPM2
//!   ou la clé de la machine, lisible par root seul), ou le fichier nommé par
//!   `HOMESMART_KEY_FILE`. Elle passe avant les deux autres : une sauvegarde du dossier de données
//!   ne se relit pas sans la machine.
//! - **Sans trousseau, ou ailleurs** : rien n'est chiffré, et l'appelant le dit. Une clé posée à
//!   côté du fichier ne protégerait de rien : on ne fait pas semblant.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Comment des données sont chiffrées.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    /// DPAPI, portée utilisateur (Windows).
    Dpapi,
    /// AES-256-GCM, clé dans le trousseau de la session (Secret Service, Linux).
    SecretService,
    /// AES-256-GCM, clé du service donnée par systemd (serveur).
    ServiceKey,
}

impl Protection {
    /// Nom rangé dans le fichier.
    pub fn id(self) -> &'static str {
        match self {
            Protection::Dpapi => "dpapi",
            Protection::SecretService => "secret-service",
            Protection::ServiceKey => "service-key",
        }
    }

    pub fn from_id(id: &str) -> Option<Protection> {
        [Protection::Dpapi, Protection::SecretService, Protection::ServiceKey].into_iter().find(|p| p.id() == id)
    }

    /// Pour le journal.
    pub fn describe(self) -> &'static str {
        match self {
            Protection::Dpapi => "DPAPI, liée à ton compte Windows",
            Protection::SecretService => "AES-256-GCM, clé dans le trousseau de ta session",
            Protection::ServiceKey => "AES-256-GCM, clé du service (systemd, TPM2 ou clé de la machine)",
        }
    }
}

/// Chiffre `plain` avec la protection de ce système. `what` nomme les données (« faces ») et
/// sépare leur clé de celle d'autres données. `Ok(None)` : aucune protection disponible.
pub fn seal(what: &str, plain: &[u8]) -> Result<Option<(Protection, Vec<u8>)>> {
    if let Some(key) = service_key::get()? {
        return aead::encrypt(&key, what, plain).map(|c| Some((Protection::ServiceKey, c)));
    }
    #[cfg(windows)]
    return dpapi::protect(what, plain).map(|c| Some((Protection::Dpapi, c)));
    #[cfg(target_os = "linux")]
    return keyring::seal(what, plain).map(|c| c.map(|c| (Protection::SecretService, c)));
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (what, plain);
        Ok(None)
    }
}

/// Déchiffre ce que `seal` a produit.
pub fn open(protection: Protection, what: &str, sealed: &[u8]) -> Result<Vec<u8>> {
    match protection {
        #[cfg(windows)]
        Protection::Dpapi => dpapi::unprotect(what, sealed),
        #[cfg(target_os = "linux")]
        Protection::SecretService => keyring::open(what, sealed),
        Protection::ServiceKey => {
            let key = service_key::get()?.ok_or_else(|| anyhow!("données chiffrées par la clé du service HomeSmart, absente : lance le serveur par son service systemd (ou indique HOMESMART_KEY_FILE)"))?;
            aead::decrypt(&key, what, sealed)
        }
        #[allow(unreachable_patterns)]
        p => {
            let _ = (what, sealed);
            bail!("données chiffrées par « {} », qui n'existe pas sur ce système", p.id())
        }
    }
}

/// Comment des données sont rangées sur le disque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    /// Pas encore de fichier.
    Nothing,
    /// En clair : ancien format, ou aucune protection sur ce système.
    Clear,
    Sealed(Protection),
}

/// Fichier chiffré sur le disque : la protection employée et le contenu chiffré (base64).
#[derive(Serialize, Deserialize)]
pub(crate) struct SealedFile {
    pub protection: String,
    pub data: String,
}

/// Enveloppe d'un contenu rangé en clair qui n'est pas du JSON (clé TLS en PEM, jeton) : sans
/// elle, `read_file` le prendrait pour un fichier abîmé.
const CLEAR_ID: &str = "none";

/// Contenu écrit quand aucune protection n'existe : le JSON tel quel (lisible, et ancien format),
/// le reste dans une enveloppe `none` en base64.
fn clear_bytes(plain: &[u8]) -> Result<Vec<u8>> {
    if serde_json::from_slice::<serde::de::IgnoredAny>(plain).is_ok() {
        return Ok(plain.to_vec());
    }
    Ok(serde_json::to_vec(&SealedFile { protection: CLEAR_ID.to_string(), data: B64.encode(plain) })?)
}

/// Lit un fichier écrit par `write_file` : son contenu en clair et comment il était rangé, `None`
/// s'il n'existe pas. Un JSON qui n'est pas une enveloppe chiffrée est rendu tel quel (`Clear` :
/// ancien format en clair). Un fichier abîmé, ou chiffré par un autre compte ou sur un autre PC,
/// est une erreur : à l'appelant de ne pas l'écraser.
pub fn read_file(path: &Path, what: &str) -> Result<Option<(Vec<u8>, Stored)>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("lecture de {}", path.display())),
    };
    let v: serde_json::Value = serde_json::from_slice(&bytes).context("fichier abîmé (JSON invalide)")?;
    if v.get("protection").is_none() {
        return Ok(Some((bytes, Stored::Clear)));
    }
    let f: SealedFile = serde_json::from_value(v).context("enveloppe chiffrée abîmée")?;
    if f.protection == CLEAR_ID {
        return Ok(Some((B64.decode(f.data.as_bytes()).context("contenu abîmé (base64)")?, Stored::Clear)));
    }
    let p = Protection::from_id(&f.protection).ok_or_else(|| anyhow!("protection inconnue « {} »", f.protection))?;
    let sealed = B64.decode(f.data.as_bytes()).context("contenu chiffré abîmé (base64)")?;
    Ok(Some((open(p, what, &sealed)?, Stored::Sealed(p))))
}

/// Écrit `plain` chiffré si le système le permet, sinon en clair, de façon atomique (fichier
/// temporaire puis renommage) et lisible par ton seul compte ; renvoie ce qui a été fait.
pub fn write_file(path: &Path, what: &str, plain: &[u8]) -> Result<Stored> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let (bytes, stored) = match seal(what, plain)? {
        Some((p, sealed)) => (serde_json::to_vec(&SealedFile { protection: p.id().to_string(), data: B64.encode(sealed) })?, Stored::Sealed(p)),
        None => (clear_bytes(plain)?, Stored::Clear),
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    write_private(&tmp, &bytes).with_context(|| format!("écriture de {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("écriture de {}", path.display()))?;
    Ok(stored)
}

/// Ordre des écritures d'un même fichier. Deux fils qui l'enregistrent presque en même temps
/// photographient les données l'un après l'autre, mais peuvent écrire dans l'ordre inverse : la plus
/// ancienne photo effacerait alors le dernier réglage. Ici, une seule écriture à la fois, et jamais une
/// photo plus vieille que celle qui est déjà sur le disque.
#[derive(Default)]
pub struct SaveOrder {
    taken: AtomicU64,
    written: Mutex<u64>,
}

impl SaveOrder {
    /// Numéro d'une photo : à prendre pendant que le verrou des données est tenu.
    pub fn ticket(&self) -> u64 {
        self.taken.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Écrit cette photo. `None` : une plus récente, qui contient tout ce qu'elle contient, est déjà écrite.
    pub fn write<T>(&self, ticket: u64, save: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
        let mut last = self.written.lock().unwrap();
        if ticket <= *last {
            return Ok(None);
        }
        let done = save()?;
        *last = ticket;
        Ok(Some(done))
    }
}

/// Écrit un fichier lisible par ton seul compte (droits 600 sous Linux ; sous Windows, le
/// dossier du profil l'est déjà).
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(windows)]
mod dpapi {
    use anyhow::{Context, Result};
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    fn blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
        let len = u32::try_from(data.len()).context("données trop grandes pour DPAPI")?;
        Ok(CRYPT_INTEGER_BLOB { cbData: len, pbData: data.as_ptr().cast_mut() })
    }

    /// Entropie propre à HomeSmart et aux données : pas un secret, mais un autre programme lancé
    /// sous ton compte doit la connaître pour déchiffrer par mégarde.
    fn entropy(what: &str) -> Vec<u8> {
        format!("HomeSmart/{what}/1").into_bytes()
    }

    /// Copie le résultat de DPAPI, puis l'efface et le rend à Windows.
    ///
    /// # Safety
    /// `out` vient d'un appel DPAPI réussi (mémoire allouée par `LocalAlloc`).
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(out.pbData.cast());
        v
    }

    pub fn protect(what: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let (input, entropy) = (blob(plain)?, entropy(what));
        let label: Vec<u16> = format!("HomeSmart ({what})").encode_utf16().chain([0]).collect();
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
        // SAFETY : entrées valides pendant l'appel ; `out` est rendu à Windows par `take`.
        unsafe {
            if CryptProtectData(&input, label.as_ptr(), &blob(&entropy)?, ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) == 0 {
                return Err(std::io::Error::last_os_error()).context("chiffrement DPAPI");
            }
            Ok(take(out))
        }
    }

    pub fn unprotect(what: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let (input, entropy) = (blob(sealed)?, entropy(what));
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
        // SAFETY : comme `protect`.
        unsafe {
            if CryptUnprotectData(&input, ptr::null_mut(), &blob(&entropy)?, ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) == 0 {
                return Err(std::io::Error::last_os_error())
                    .context("déchiffrement DPAPI impossible : fichier abîmé, ou chiffré par un autre compte Windows ou sur un autre PC");
            }
            Ok(take(out))
        }
    }
}

/// Clé du service : `$CREDENTIALS_DIRECTORY/homesmart.key` (systemd), sinon `HOMESMART_KEY_FILE`.
/// 32 octets bruts, ou leur écriture hexadécimale. Lue une fois.
pub mod service_key {
    use anyhow::{anyhow, bail, Context, Result};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    /// Nom de la « credential » systemd.
    pub const NAME: &str = "homesmart.key";

    /// Où chercher la clé, s'il y a lieu.
    pub fn location() -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("CREDENTIALS_DIRECTORY").filter(|d| !d.is_empty()) {
            let p = PathBuf::from(dir).join(NAME);
            if p.exists() {
                return Some(p);
            }
        }
        std::env::var_os("HOMESMART_KEY_FILE").filter(|p| !p.is_empty()).map(PathBuf::from)
    }

    /// La clé du service, si ce processus en a une.
    pub fn get() -> Result<Option<Vec<u8>>> {
        static KEY: OnceLock<std::result::Result<Option<Vec<u8>>, String>> = OnceLock::new();
        KEY.get_or_init(|| location().map(|p| read(&p)).transpose().map_err(|e| format!("{e:#}"))).clone().map_err(|e| anyhow!(e))
    }

    /// Lit une clé : 32 octets bruts, ou 64 chiffres hexadécimaux.
    pub fn read(path: &Path) -> Result<Vec<u8>> {
        let bytes = std::fs::read(path).with_context(|| format!("clé du service ({})", path.display()))?;
        if bytes.len() == 32 {
            return Ok(bytes);
        }
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim();
        if text.len() == 64 {
            if let Ok(k) = hex::decode(text) {
                return Ok(k);
            }
        }
        bail!("clé du service ({}) invalide : 32 octets attendus, ou 64 chiffres hexadécimaux", path.display())
    }
}

/// AES-256-GCM : nonce aléatoire de 12 octets en tête, `what` authentifié avec le contenu.
pub(crate) mod aead {
    use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};
    use anyhow::{anyhow, bail, Result};

    const NONCE: usize = 12;
    const TAG: usize = 16;

    fn aad(what: &str) -> Vec<u8> {
        format!("HomeSmart/{what}/1").into_bytes()
    }

    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub fn new_key() -> Vec<u8> {
        Aes256Gcm::generate_key(OsRng).to_vec()
    }

    pub fn encrypt(key: &[u8], what: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("clé AES-256 invalide"))?;
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let sealed = cipher.encrypt(&nonce, Payload { msg: plain, aad: &aad(what) }).map_err(|_| anyhow!("chiffrement AES-GCM"))?;
        Ok([nonce.as_slice(), sealed.as_slice()].concat())
    }

    pub fn decrypt(key: &[u8], what: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("clé AES-256 invalide"))?;
        if sealed.len() < NONCE + TAG {
            bail!("données chiffrées tronquées");
        }
        let (nonce, body) = sealed.split_at(NONCE);
        cipher
            .decrypt(Nonce::from_slice(nonce), Payload { msg: body, aad: &aad(what) })
            .map_err(|_| anyhow!("déchiffrement impossible : fichier abîmé, ou clé du trousseau différente"))
    }

    /// Essaie chaque clé : le contenu, authentifié, ne s'ouvre qu'avec celle qui l'a chiffré.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub fn decrypt_any(keys: &[Vec<u8>], what: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let mut last = anyhow!("aucune clé");
        for key in keys {
            match decrypt(key, what, sealed) {
                Ok(plain) => return Ok(plain),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

#[cfg(target_os = "linux")]
mod keyring {
    use super::aead;
    use anyhow::{anyhow, bail, Context, Result};
    use secret_service::blocking::SecretService;
    use secret_service::{EncryptionType, Error};
    use std::collections::HashMap;

    fn attributes(what: &str) -> HashMap<&str, &str> {
        HashMap::from([("application", "homesmart"), ("purpose", what)])
    }

    /// Pas de trousseau : pas de bus de session, ou personne pour répondre au nom
    /// `org.freedesktop.secrets` (aucun service installé, ou qui ne démarre pas).
    fn absent(e: &Error) -> bool {
        use zbus::DBusError;
        let name = match e {
            // Bus de session injoignable (SSH, service systemd, cron) : zbus le dit ainsi depuis
            // la 5.19, que secret-service ne traduit pas en `Unavailable`.
            Error::Unavailable | Error::Zbus(zbus::Error::Connection(..)) => return true,
            Error::Zbus(zbus::Error::MethodError(name, ..)) => name.to_string(),
            Error::Zbus(zbus::Error::FDO(e)) => e.name().to_string(),
            Error::ZbusFdo(e) => e.name().to_string(),
            _ => return false,
        };
        let name = name.trim_start_matches("org.freedesktop.DBus.Error.");
        name == "ServiceUnknown" || name == "NameHasNoOwner" || name.starts_with("Spawn.")
    }

    /// Clés de `what` rangées dans le trousseau par défaut ; si `create`, une clé tirée au hasard et
    /// rangée quand il n'y en a aucune. Il peut y en avoir plusieurs : deux premiers enregistrements
    /// simultanés (deux fils, ou l'appli et la ligne de commande) trouvent le trousseau vide et
    /// rangent chacun la leur. `Ok(None)` : pas de trousseau sur ce système.
    fn keys(what: &str, create: bool) -> Result<Option<Vec<Vec<u8>>>> {
        let ss = match SecretService::connect(EncryptionType::Dh) {
            Ok(ss) => ss,
            Err(e) if absent(&e) => return Ok(None),
            Err(e) => return Err(e).context("trousseau (Secret Service)"),
        };
        // Le trousseau par défaut (« login ») survit à la session, contrairement à « session ».
        let collection = match ss.get_default_collection() {
            Ok(c) => c,
            Err(Error::NoResult) => return Ok(None),
            Err(e) => return Err(e).context("trousseau par défaut"),
        };
        if collection.is_locked()? {
            collection.unlock().context("trousseau verrouillé")?;
        }
        let mut keys = Vec::new();
        for item in collection.search_items(attributes(what))? {
            if item.is_locked()? {
                item.unlock().context("clé verrouillée dans le trousseau")?;
            }
            let key = item.get_secret()?;
            if key.len() != 32 {
                bail!("clé de « {what} » abîmée dans le trousseau");
            }
            keys.push(key);
        }
        if !keys.is_empty() {
            return Ok(Some(keys));
        }
        if !create {
            bail!("clé de « {what} » introuvable dans le trousseau (trousseau réinitialisé, ou autre compte ?)");
        }
        let key = aead::new_key();
        let label = format!("HomeSmart : clé de chiffrement ({what})");
        collection.create_item(&label, attributes(what), &key, false, "application/octet-stream").context("rangement de la clé dans le trousseau")?;
        Ok(Some(vec![key]))
    }

    pub fn seal(what: &str, plain: &[u8]) -> Result<Option<Vec<u8>>> {
        match keys(what, true)? {
            Some(keys) => aead::encrypt(&keys[0], what, plain).map(Some),
            None => Ok(None),
        }
    }

    /// Chaque clé de `what` est essayée : les données ont pu être chiffrées avec n'importe laquelle.
    pub fn open(what: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let keys = keys(what, false)?.ok_or_else(|| anyhow!("aucun trousseau (Secret Service) sur ce système : la clé de ces données y est rangée"))?;
        aead::decrypt_any(&keys, what, sealed)
    }

    /// Retire du trousseau les clés de `what` (essais).
    #[cfg(test)]
    pub fn forget(what: &str) {
        let Ok(ss) = SecretService::connect(EncryptionType::Dh) else { return };
        let Ok(collection) = ss.get_default_collection() else { return };
        for item in collection.search_items(attributes(what)).unwrap_or_default() {
            let _ = item.delete();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sans protection (serveur lancé hors systemd, Linux sans trousseau) : du JSON reste lisible
    /// tel quel, le reste (PEM, jeton) se relit aussi.
    #[test]
    fn clear_storage_reads_back_json_and_text() {
        let dir = std::env::temp_dir().join(format!("hs-clear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for plain in [&b"{\"devices\":{\"a\":\"0123456789abcdef\"}}"[..], b"-----BEGIN PRIVATE KEY-----\nMIGH\n-----END PRIVATE KEY-----\n", b"jeton-de-session", b""] {
            let bytes = clear_bytes(plain).unwrap();
            if plain.starts_with(b"{") {
                assert_eq!(bytes, plain, "JSON en clair : tel quel");
            }
            let f = dir.join("f.json");
            std::fs::write(&f, &bytes).unwrap();
            assert_eq!(read_file(&f, "t").unwrap(), Some((plain.to_vec(), Stored::Clear)), "{}", String::from_utf8_lossy(plain));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_snapshot_never_replaces_a_newer_one() {
        let order = SaveOrder::default();
        let (old, new) = (order.ticket(), order.ticket());
        assert!(order.write::<()>(new, || Err(anyhow!("disque plein"))).is_err());
        assert_eq!(order.write(old, || Ok("ancien")).unwrap(), Some("ancien"), "la plus récente n'a pas été écrite : celle-ci vaut mieux que rien");
        assert_eq!(order.write(new, || Ok("nouveau")).unwrap(), Some("nouveau"));
        assert_eq!(order.write(old, || Ok("ancien")).unwrap(), None);
    }

    #[test]
    fn aead_round_trip_and_tamper() {
        let key = aead::new_key();
        let sealed = aead::encrypt(&key, "faces", b"empreintes").unwrap();
        assert!(!sealed.windows(10).any(|w| w == b"empreintes"));
        assert_eq!(aead::decrypt(&key, "faces", &sealed).unwrap(), b"empreintes");
        // Autre clé, autres données, contenu modifié ou tronqué : refusés.
        assert!(aead::decrypt(&aead::new_key(), "faces", &sealed).is_err());
        assert!(aead::decrypt(&key, "autre", &sealed).is_err());
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(aead::decrypt(&key, "faces", &bad).is_err());
        assert!(aead::decrypt(&key, "faces", &sealed[..20]).is_err());
    }

    #[test]
    fn any_of_several_keys_opens() {
        let (k1, k2) = (aead::new_key(), aead::new_key());
        let sealed = aead::encrypt(&k2, "secrets", b"cles").unwrap();
        assert_eq!(aead::decrypt_any(&[k1.clone(), k2], "secrets", &sealed).unwrap(), b"cles");
        let e = aead::decrypt_any(&[k1, aead::new_key()], "secrets", &sealed).unwrap_err();
        assert!(e.to_string().contains("déchiffrement impossible"), "{e}");
        assert!(aead::decrypt_any(&[], "secrets", &sealed).is_err());
    }

    /// Premiers chiffrements simultanés, trousseau encore vide pour ces données : chacun ayant pu
    /// ranger sa propre clé, chacun relit pourtant ce qu'il a écrit.
    #[cfg(target_os = "linux")]
    #[test]
    fn simultaneous_first_seals_all_open() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let what = format!("homesmart-test-race-{}-{nanos}", std::process::id());
        let sealed: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8).map(|i| s.spawn({
                let what = &what;
                move || seal(what, format!("données {i}").as_bytes())
            })).collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let opened: Vec<_> = sealed.into_iter().map(|r| r.unwrap().map(|(p, s)| open(p, &what, &s))).collect();
        keyring::forget(&what);
        for (i, r) in opened.into_iter().enumerate() {
            let Some(r) = r else {
                eprintln!("aucun trousseau ici : chiffrements simultanés non vérifiés");
                return;
            };
            assert_eq!(r.unwrap(), format!("données {i}").as_bytes());
        }
    }

    /// Chiffrement réel du système (DPAPI ; trousseau sous Linux s'il y en a un).
    #[test]
    fn system_round_trip() {
        let Some((p, sealed)) = seal("homesmart-test", b"empreintes").unwrap() else {
            assert!(!cfg!(windows), "DPAPI existe toujours sous Windows");
            eprintln!("aucune protection disponible ici : aller-retour non vérifié");
            return;
        };
        if cfg!(windows) {
            assert_eq!(p, Protection::Dpapi);
        }
        assert!(!sealed.windows(10).any(|w| w == b"empreintes"));
        assert_eq!(open(p, "homesmart-test", &sealed).unwrap(), b"empreintes");
        let mut bad = sealed.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 1;
        assert!(open(p, "homesmart-test", &bad).is_err());
        assert_eq!(Protection::from_id(p.id()), Some(p));
    }

    /// Clé du service (systemd) : 32 octets bruts ou 64 chiffres hexadécimaux ; le reste refusé.
    #[test]
    fn service_key_file_formats() {
        let dir = std::env::temp_dir().join(format!("hs-svckey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("raw");
        std::fs::write(&raw, [7u8; 32]).unwrap();
        assert_eq!(service_key::read(&raw).unwrap(), vec![7u8; 32]);
        let hex = dir.join("hex");
        std::fs::write(&hex, format!("{}
", "ab".repeat(32))).unwrap();
        assert_eq!(service_key::read(&hex).unwrap(), vec![0xab; 32]);
        let bad = dir.join("bad");
        std::fs::write(&bad, b"trop court").unwrap();
        assert!(service_key::read(&bad).is_err());
        // Chiffrement avec cette clé, relu avec elle seule.
        let sealed = aead::encrypt(&[7u8; 32], "accounts", b"comptes").unwrap();
        assert_eq!(aead::decrypt(&[7u8; 32], "accounts", &sealed).unwrap(), b"comptes");
        assert!(aead::decrypt(&[8u8; 32], "accounts", &sealed).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

}
