//! Mises à jour par les releases GitHub, pour le serveur comme pour le client de bureau.
//!
//! Chaque release publie, à côté des programmes :
//! - `manifest.json` : la version et, pour chaque fichier, sa taille et son empreinte SHA-256 ;
//! - `manifest.json.sig` : la signature Ed25519 de ce manifeste, en base64.
//!
//! La clé publique des releases est inscrite dans les programmes à la compilation : un manifeste
//! qui n'est pas signé par elle est refusé, même s'il vient de GitHub (compte ou dépôt compromis,
//! miroir). Un fichier dont la taille ou l'empreinte diffère du manifeste est refusé. Une version
//! qui n'est pas plus récente que celle qui tourne n'est jamais installée : personne ne peut
//! imposer un retour vers une version ancienne.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Page des releases.
pub const RELEASES: &str = "https://github.com/SerenityG4K/home-smart/releases";

/// Clé publique officielle des releases (Ed25519, 32 octets en base64), créée le 27/12/2026. Ne jamais
/// la remplacer simplement : les programmes installés refuseraient toutes les releases suivantes
/// (docs/RELEASES.md).
const OFFICIAL_KEY: Option<&str> = Some("+im8d6qCAP6oll036fKZyGJkhr2dJTm2rmJiesYz0KQ=");

/// Version de ce programme.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Fichiers de chaque release.
pub const MANIFEST: &str = "manifest.json";
pub const SIGNATURE: &str = "manifest.json.sig";

/// Message quand le programme n'a pas de clé de release.
pub const NO_KEY: &str = "mises à jour indisponibles : ce programme a été compilé sans clé de release";

/// Clé qui doit avoir signé le manifeste : celle des releases officielles, ou celle donnée à la
/// compilation (`HOMESMART_RELEASE_PUBKEY` : essais, versions dérivées). Jamais modifiable une fois
/// le programme compilé.
pub fn public_key() -> Option<[u8; 32]> {
    let b64 = option_env!("HOMESMART_RELEASE_PUBKEY").filter(|k| !k.trim().is_empty()).or(OFFICIAL_KEY)?;
    decode_key(b64).ok()
}

fn decode_key(b64: &str) -> Result<[u8; 32]> {
    let raw = base64::engine::general_purpose::STANDARD.decode(b64.trim()).context("clé publique illisible (base64)")?;
    raw.try_into().map_err(|_| anyhow!("clé publique de taille inattendue (32 octets attendus)"))
}

/// Une release.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Version, sans le « v » du tag (ex. 0.2.0).
    pub version: String,
    /// Date de publication (RFC 3339).
    pub published: String,
    pub files: Vec<Asset>,
}

/// Un fichier de la release.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    /// SHA-256 en hexadécimal minuscule.
    pub sha256: String,
}

impl Manifest {
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.files.iter().find(|a| a.name == name)
    }

    /// Plus récente que ce programme ?
    pub fn is_newer(&self) -> bool {
        newer(&self.version, CURRENT)
    }

    /// Page de la release (notes de version).
    pub fn page(&self) -> String {
        format!("{RELEASES}/tag/v{}", self.version)
    }

    /// Contrôle ce que la signature ne dit pas : version lisible, noms de fichiers simples (jamais
    /// de chemin), empreintes bien formées.
    fn check(&self) -> Result<()> {
        semver::Version::parse(&self.version).with_context(|| format!("version « {} » illisible", self.version))?;
        for a in &self.files {
            let simple = !a.name.is_empty()
                && a.name.len() <= 128
                && !a.name.starts_with('.')
                && a.name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if !simple {
                bail!("nom de fichier refusé dans le manifeste : {:?}", a.name);
            }
            if a.sha256.len() != 64 || !a.sha256.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
                bail!("empreinte mal formée pour {}", a.name);
            }
        }
        Ok(())
    }
}

/// `candidate` est-elle plus récente que `current` ? (versions sémantiques ; illisible : non)
pub fn newer(candidate: &str, current: &str) -> bool {
    match (semver::Version::parse(candidate.trim_start_matches('v')), semver::Version::parse(current.trim_start_matches('v'))) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

/// Vérifie la signature du manifeste puis le lit.
pub fn verify(manifest: &[u8], signature_b64: &str, key: &[u8; 32]) -> Result<Manifest> {
    let sig = base64::engine::general_purpose::STANDARD.decode(signature_b64.trim()).context("signature illisible (base64)")?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(manifest, &sig)
        .map_err(|_| anyhow!("signature du manifeste invalide : ce n'est pas une release de HomeSmart, rien n'est installé"))?;
    let m: Manifest = serde_json::from_slice(manifest).context("manifeste illisible")?;
    m.check()?;
    Ok(m)
}

/// Nouvelle clé de release : (clé privée PKCS#8, clé publique en base64).
pub fn generate_key() -> Result<(Vec<u8>, String)> {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| anyhow!("génération de la clé impossible"))?;
    let public = public_of(pkcs8.as_ref())?;
    Ok((pkcs8.as_ref().to_vec(), public))
}

/// Clé publique (base64) d'une clé privée PKCS#8.
pub fn public_of(pkcs8: &[u8]) -> Result<String> {
    use ring::signature::KeyPair as _;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| anyhow!("clé privée de release illisible"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(pair.public_key().as_ref()))
}

/// Signature (base64) de `data` par la clé privée PKCS#8.
pub fn sign(data: &[u8], pkcs8: &[u8]) -> Result<String> {
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| anyhow!("clé privée de release illisible"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(pair.sign(data).as_ref()))
}

/// Manifeste des fichiers `files` (empreintes calculées ici).
pub fn build_manifest(version: &str, published: &str, files: &[PathBuf]) -> Result<Manifest> {
    let mut out = Vec::new();
    for f in files {
        let name = f.file_name().and_then(|n| n.to_str()).with_context(|| format!("nom de fichier illisible : {}", f.display()))?.to_string();
        let size = std::fs::metadata(f).with_context(|| format!("lecture de {}", f.display()))?.len();
        out.push(Asset { name, size, sha256: sha256_file(f)? });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    let m = Manifest { version: version.trim_start_matches('v').to_string(), published: published.to_string(), files: out };
    m.check()?;
    Ok(m)
}

/// Empreinte SHA-256 d'un fichier (hexadécimal minuscule).
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).with_context(|| format!("lecture de {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Archive du serveur pour cette machine.
pub fn server_asset() -> Option<&'static str> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("homesmart-server-linux-x86_64.tar.gz")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("homesmart-server-linux-aarch64.tar.gz")
    } else {
        None
    }
}

/// Archive du client de bureau pour cette machine (sous Windows, avec le serveur local).
pub fn client_asset() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("homesmart-windows-x86_64.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("homesmart-client-linux-x86_64.tar.gz")
    } else {
        None
    }
}

/// D'où viennent les releases : GitHub, ou `HOMESMART_UPDATE_URL` (essais, miroir). La signature
/// est vérifiée de la même façon dans les deux cas.
#[derive(Clone, Debug, Default)]
pub struct Source {
    base: Option<String>,
}

impl Source {
    pub fn from_env() -> Self {
        Source { base: std::env::var("HOMESMART_UPDATE_URL").ok().map(|s| s.trim().trim_end_matches('/').to_string()).filter(|s| !s.is_empty()) }
    }

    pub fn with_base(base: &str) -> Self {
        Source { base: Some(base.trim_end_matches('/').to_string()) }
    }

    fn manifest_url(&self, name: &str) -> String {
        match &self.base {
            Some(b) => format!("{b}/{name}"),
            None => format!("{RELEASES}/latest/download/{name}"),
        }
    }

    /// Fichier d'une release précise (jamais « la dernière » : elle a pu changer entre-temps).
    fn asset_url(&self, version: &str, name: &str) -> String {
        match &self.base {
            Some(b) => format!("{b}/{name}"),
            None => format!("{RELEASES}/download/v{version}/{name}"),
        }
    }
}

/// HTTPS seulement, sauf vers cette machine (essais).
fn allowed(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:") || url.starts_with("http://[::1]:")
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .user_agent(format!("HomeSmart/{CURRENT}"))
        .build()
        .into()
}

fn get(url: &str) -> Result<ureq::http::Response<ureq::Body>> {
    if !allowed(url) {
        bail!("adresse de mise à jour refusée (HTTPS seulement) : {url}");
    }
    agent().get(url).call().map_err(|e| match e {
        ureq::Error::StatusCode(404) => anyhow!("{url} : introuvable (pas encore de release publiée ?)"),
        ureq::Error::StatusCode(c) => anyhow!("{url} : réponse HTTP {c}"),
        other => anyhow!("{url} : {other}"),
    })
}

fn get_small(url: &str, limit: u64) -> Result<Vec<u8>> {
    let mut r = get(url)?;
    r.body_mut().with_config().limit(limit).read_to_vec().with_context(|| format!("{url} : lecture"))
}

/// Dernière release, vérifiée.
pub fn fetch_manifest(src: &Source) -> Result<Manifest> {
    let key = public_key().ok_or_else(|| anyhow!(NO_KEY))?;
    let body = get_small(&src.manifest_url(MANIFEST), 256 * 1024)?;
    let sig = get_small(&src.manifest_url(SIGNATURE), 1024)?;
    verify(&body, &String::from_utf8_lossy(&sig), &key)
}

/// Télécharge `name` de la release `m` dans `dest`, vérifié (taille et empreinte du manifeste).
/// Écrit d'abord `<dest>.part`, renommé seulement si tout est conforme. `progress(reçu, total)`.
pub fn download(src: &Source, m: &Manifest, name: &str, dest: &Path, progress: &dyn Fn(u64, u64)) -> Result<()> {
    let asset = m.asset(name).with_context(|| format!("{name} absent de la release {}", m.version))?;
    let url = src.asset_url(&m.version, name);
    let mut r = get(&url)?;
    let reader = r.body_mut().with_config().limit(asset.size + 1).reader();
    save_verified(reader, asset, dest, progress)
}

/// Copie `reader` dans `dest` en vérifiant taille et empreinte.
pub fn save_verified(mut reader: impl Read, asset: &Asset, dest: &Path, progress: &dyn Fn(u64, u64)) -> Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    }
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let mut out = std::fs::File::create(&part).with_context(|| format!("écriture de {}", part.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut got = 0u64;
    let result = (|| -> Result<()> {
        loop {
            let n = reader.read(&mut buf).context("téléchargement interrompu")?;
            if n == 0 {
                break;
            }
            got += n as u64;
            if got > asset.size {
                bail!("{} : plus gros qu'annoncé, téléchargement abandonné", asset.name);
            }
            h.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            progress(got, asset.size);
        }
        out.flush()?;
        Ok(())
    })();
    drop(out);
    let ok = result.and_then(|()| {
        let digest = hex(&h.finalize());
        if got != asset.size || digest != asset.sha256 {
            bail!("{} : fichier reçu non conforme à la release (taille ou empreinte), rien n'est installé", asset.name);
        }
        Ok(())
    });
    if let Err(e) = ok {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, dest).with_context(|| format!("rangement de {}", dest.display()))?;
    Ok(())
}

/// Extrait une archive vérifiée dans `dir` : .zip (Windows) ou .tar.gz (Linux, par `tar`).
pub fn extract(archive: &Path, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    let name = archive.to_string_lossy();
    if name.ends_with(".zip") {
        let file = std::fs::File::open(archive)?;
        let mut zip = zip::ZipArchive::new(file).context("archive illisible")?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let Some(rel) = entry.enclosed_name() else { bail!("chemin refusé dans l'archive : {}", entry.name().unwrap_or_default()) };
            let out = dir.join(rel);
            if entry.is_dir() {
                std::fs::create_dir_all(&out)?;
                continue;
            }
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut f = std::fs::File::create(&out).with_context(|| format!("écriture de {}", out.display()))?;
            std::io::copy(&mut entry, &mut f)?;
        }
        Ok(())
    } else if name.ends_with(".tar.gz") {
        let st = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(dir)
            .arg("--no-same-owner")
            .status()
            .context("tar introuvable")?;
        if !st.success() {
            bail!("extraction de {} impossible (tar)", archive.display());
        }
        Ok(())
    } else {
        bail!("format d'archive inconnu : {}", archive.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une faute de frappe dans la clé couperait les mises à jour sans rien dire.
    #[test]
    fn the_official_key_is_readable() {
        assert!(OFFICIAL_KEY.is_some_and(|k| decode_key(k).is_ok()) && public_key().is_some());
    }

    fn key() -> (Vec<u8>, [u8; 32]) {
        let (pkcs8, public) = generate_key().unwrap();
        (pkcs8, decode_key(&public).unwrap())
    }

    fn manifest_bytes(version: &str) -> Vec<u8> {
        let m = Manifest { version: version.into(), published: "2026-12-16T00:00:00Z".into(), files: vec![Asset { name: "homesmart-server-linux-x86_64.tar.gz".into(), size: 5, sha256: hex(&Sha256::digest(b"salut")) }] };
        serde_json::to_vec_pretty(&m).unwrap()
    }

    #[test]
    fn signed_manifest_is_accepted() {
        let (pkcs8, public) = key();
        let body = manifest_bytes("0.2.0");
        let sig = sign(&body, &pkcs8).unwrap();
        let m = verify(&body, &sig, &public).unwrap();
        assert_eq!(m.version, "0.2.0");
        assert_eq!(m.files.len(), 1);
    }

    #[test]
    fn tampered_or_foreign_manifest_is_refused() {
        let (pkcs8, public) = key();
        let body = manifest_bytes("0.2.0");
        let sig = sign(&body, &pkcs8).unwrap();
        // Une seule lettre changée.
        let mut tampered = body.clone();
        let at = tampered.iter().position(|&b| b == b'2').unwrap();
        tampered[at] = b'9';
        assert!(verify(&tampered, &sig, &public).is_err());
        // Signé par une autre clé.
        let (other, _) = key();
        let foreign = sign(&body, &other).unwrap();
        assert!(verify(&body, &foreign, &public).is_err());
        assert!(verify(&body, "pas du base64 !", &public).is_err());
    }

    #[test]
    fn paths_in_the_manifest_are_refused() {
        let (pkcs8, public) = key();
        for bad in ["../install.sh", "a/b.tar.gz", ".hidden", "x y.zip"] {
            let m = Manifest { version: "0.2.0".into(), published: String::new(), files: vec![Asset { name: bad.into(), size: 1, sha256: "0".repeat(64) }] };
            let body = serde_json::to_vec(&m).unwrap();
            let sig = sign(&body, &pkcs8).unwrap();
            assert!(verify(&body, &sig, &public).is_err(), "{bad} accepté");
        }
    }

    #[test]
    fn versions_compare_semantically() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("v0.2.0", "0.1.0"));
        assert!(newer("0.2.0", "0.2.0-rc.1"));
        assert!(!newer("0.2.0", "0.2.0"));
        assert!(!newer("0.1.9", "0.2.0"));
        assert!(!newer("n'importe quoi", "0.1.0"));
    }

    #[test]
    fn download_is_checked_against_the_manifest() {
        let dir = std::env::temp_dir().join(format!("hs-update-{}", std::process::id()));
        let dest = dir.join("a.bin");
        let asset = Asset { name: "a.bin".into(), size: 5, sha256: hex(&Sha256::digest(b"salut")) };
        save_verified(&b"salut"[..], &asset, &dest, &|_, _| {}).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"salut");
        // Même taille, autre contenu : refusé, rien n'est laissé.
        let dest2 = dir.join("b.bin");
        assert!(save_verified(&b"salux"[..], &asset, &dest2, &|_, _| {}).is_err());
        assert!(!dest2.exists());
        // Plus gros qu'annoncé : refusé.
        assert!(save_verified(&b"salut!"[..], &asset, &dest2, &|_, _| {}).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_http_only_to_this_machine() {
        assert!(allowed("https://github.com/x"));
        assert!(allowed("http://127.0.0.1:9000/manifest.json"));
        assert!(!allowed("http://example.com/manifest.json"));
        assert!(!allowed("file:///etc/passwd"));
    }

    #[test]
    fn build_manifest_hashes_files() {
        let dir = std::env::temp_dir().join(format!("hs-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("homesmart-windows-x86_64.zip");
        std::fs::write(&f, b"salut").unwrap();
        let m = build_manifest("v0.2.0", "2026-12-16T00:00:00Z", &[f]).unwrap();
        assert_eq!(m.version, "0.2.0");
        assert_eq!(m.files[0].sha256, hex(&Sha256::digest(b"salut")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
