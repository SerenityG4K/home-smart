//! Installation du module : Python et le paquet `homeassistant`, dans un dossier à part.
//!
//! Rien n'est demandé au système (ni Python installé, ni droits d'administrateur). L'installateur
//! `uv` (Astral, MIT / Apache-2.0) est téléchargé à une version fixée ici et vérifié par son
//! empreinte SHA-256 ; il télécharge ensuite Python (python-build-standalone, empreintes qu'il
//! contient) et les paquets depuis PyPI, aux versions que fixe Home Assistant.

use super::HA_VERSION;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const UV_VERSION: &str = "0.13.1";
/// Version exacte de Python : un numéro court (« 3.14 ») passerait par un lien qui peut disparaître.
const PYTHON_VERSION: &str = "3.14.8";
/// Au-delà, ce n'est pas l'installateur attendu.
const UV_MAX: u64 = 80 << 20;

struct Tool {
    file: &'static str,
    sha256: &'static str,
}

/// L'installateur pour ce système, s'il en existe un.
fn tool() -> Option<Tool> {
    let (file, sha256) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("uv-x86_64-pc-windows-msvc.zip", "3b2661a463a5baea7f5076ea2b25ab71d77f36a6c0d809e5350651792f80a672"),
        ("linux", "x86_64") => ("uv-x86_64-unknown-linux-gnu.tar.gz", "eadd9d27c134ab5ac1ffd4473b97a741407f3ea238288f03121fc4deddf90220"),
        ("linux", "aarch64") => ("uv-aarch64-unknown-linux-gnu.tar.gz", "9041c73c99fdc5892cf128140beb354eca9231d502068cc36e6cb53a8e59ad14"),
        // Windows sur ARM : une bibliothèque de Home Assistant n'y existe pas toute prête.
        _ => return None,
    };
    Some(Tool { file, sha256 })
}

/// Le module peut-il s'installer sur ce système ?
pub fn supported() -> bool {
    tool().is_some()
}

/// Dossier du module : `HOMESMART_INTEGRATIONS`, sinon à côté des modèles d'IA.
pub fn module_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("HOMESMART_INTEGRATIONS").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    crate::vision::models::models_dir().with_file_name("homeassistant")
}

/// Ce qui est installé, écrit à la fin : une installation interrompue n'en a pas.
#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct Installed {
    homeassistant: String,
    python: String,
}

impl Installed {
    fn wanted() -> Installed {
        Installed { homeassistant: HA_VERSION.into(), python: PYTHON_VERSION.into() }
    }
}

fn marker(dir: &Path) -> PathBuf {
    dir.join("installed.json")
}

/// Le module est-il installé, à la version que veut ce HomeSmart ?
pub fn is_installed(dir: &Path) -> bool {
    let read = std::fs::read(marker(dir)).ok().and_then(|b| serde_json::from_slice::<Installed>(&b).ok());
    read == Some(Installed::wanted()) && python(dir).exists()
}

/// Python du module.
pub fn python(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        dir.join("venv").join("Scripts").join("python.exe")
    } else {
        dir.join("venv").join("bin").join("python")
    }
}

fn uv(dir: &Path) -> PathBuf {
    dir.join("uv").join(if cfg!(windows) { "uv.exe" } else { "uv" })
}

/// Installe le module (bloquant, quelques minutes la première fois). `progress` reçoit l'étape.
/// Relancé, il reprend ce qui manque ; après une mise à jour de HomeSmart, il change de version.
pub fn install(dir: &Path, progress: &dyn Fn(String)) -> Result<()> {
    let tool = tool().ok_or_else(|| anyhow!("les intégrations Home Assistant ne s'installent pas sur ce système ({} {})", std::env::consts::OS, std::env::consts::ARCH))?;
    std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    let _ = std::fs::remove_file(marker(dir));
    progress("1 sur 3 : l'installateur".into());
    if !uv_ready(dir) {
        fetch_uv(dir, &tool)?;
    }
    progress("2 sur 3 : Python".into());
    run(dir, "Python", &["python", "install", "--no-bin", PYTHON_VERSION])?;
    let base = base_python(dir)?;
    // --clear : jamais un reste d'une autre version. Les paquets déjà téléchargés sont dans le cache.
    run(dir, "Python", &["venv", "--clear", "--python", &base.to_string_lossy(), &dir.join("venv").to_string_lossy()])?;
    progress("3 sur 3 : le cœur de Home Assistant".into());
    let package = format!("homeassistant=={HA_VERSION}");
    let py = python(dir);
    // Paquets tout prêts seulement (aucun compilateur demandé), sauf pyric, en pur Python.
    run(dir, "Home Assistant", &["pip", "install", "--python", &py.to_string_lossy(), "--only-binary", ":all:", "--no-binary", "pyric", &package])?;
    let done = serde_json::to_vec(&Installed::wanted())?;
    std::fs::write(marker(dir), done).with_context(|| format!("écriture de {}", marker(dir).display()))
}

/// Retire le module : seulement ce que `install` et l'hôte y ont mis.
pub fn uninstall(dir: &Path) -> Result<()> {
    let _ = std::fs::remove_file(marker(dir));
    for name in ["venv", "python", "cache", "uv"] {
        let p = dir.join(name);
        if p.exists() {
            std::fs::remove_dir_all(&p).with_context(|| format!("suppression de {}", p.display()))?;
        }
    }
    let _ = std::fs::remove_file(dir.join("host.py"));
    // Le dossier lui-même, s'il ne contient plus rien.
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

fn uv_ready(dir: &Path) -> bool {
    let out = command(dir).arg("--version").stdin(Stdio::null()).output();
    out.is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).split_whitespace().nth(1) == Some(UV_VERSION))
}

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(uv(dir));
    super::link::clean(&mut cmd, dir);
    cmd
}

fn run(dir: &Path, what: &str, args: &[&str]) -> Result<()> {
    let out = command(dir).args(args).stdin(Stdio::null()).output().with_context(|| format!("installation de {what}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    tracing::warn!("installation de {what} : {err}");
    bail!("installation de {what} : {}", reason(&err))
}

/// La ligne utile d'une erreur d'uv.
fn reason(err: &str) -> String {
    let low = err.to_lowercase();
    if low.contains("no space left") || low.contains("os error 112") || low.contains("os error 28") {
        return "plus assez de place sur le disque (compte environ 1 Go)".into();
    }
    if low.contains("dns error") || low.contains("error sending request") || low.contains("connection refused") || low.contains("timed out") {
        return "Internet ne répond pas (pypi.org et github.com sont nécessaires)".into();
    }
    let line = err.lines().map(str::trim).find(|l| l.starts_with("error:") || l.starts_with("×")).or_else(|| err.lines().map(str::trim).find(|l| !l.is_empty()));
    line.unwrap_or("échec sans explication").trim_start_matches("error:").trim_start_matches('×').trim().chars().take(300).collect()
}

/// Python installé par uv, à son chemin exact.
fn base_python(dir: &Path) -> Result<PathBuf> {
    let prefix = format!("cpython-{PYTHON_VERSION}-");
    let found = std::fs::read_dir(dir.join("python"))?.flatten().find(|e| e.file_name().to_string_lossy().starts_with(&prefix));
    let root = found.ok_or_else(|| anyhow!("Python {PYTHON_VERSION} introuvable après son installation"))?.path();
    Ok(if cfg!(windows) { root.join("python.exe") } else { root.join("bin").join("python3") })
}

/// Télécharge l'installateur, vérifie son empreinte, puis l'extrait.
fn fetch_uv(dir: &Path, tool: &Tool) -> Result<()> {
    let url = format!("https://github.com/astral-sh/uv/releases/download/{UV_VERSION}/{}", tool.file);
    let tmp = dir.join("uv.part");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let archive = tmp.join(tool.file);
    let mut res = ureq::get(&url).call().with_context(|| "Internet ne répond pas (github.com est nécessaire)")?;
    let digest = {
        let mut body = res.body_mut().as_reader().take(UV_MAX);
        let mut out = std::fs::File::create(&archive)?;
        let (mut h, mut buf) = (Sha256::new(), vec![0u8; 1 << 16]);
        loop {
            let n = body.read(&mut buf).context("téléchargement interrompu")?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
        hex::encode(h.finalize())
    };
    if digest != tool.sha256 {
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("l'installateur reçu n'est pas celui attendu (empreinte différente) : rien n'a été installé");
    }
    crate::update::extract(&archive, &tmp)?;
    let name = if cfg!(windows) { "uv.exe" } else { "uv" };
    // À la racine dans le .zip, dans un sous-dossier dans le .tar.gz.
    let sub = tool.file.trim_end_matches(".tar.gz").trim_end_matches(".zip");
    let from = [tmp.join(name), tmp.join(sub).join(name)].into_iter().find(|p| p.exists()).ok_or_else(|| anyhow!("installateur absent de l'archive"))?;
    std::fs::create_dir_all(dir.join("uv"))?;
    std::fs::rename(from, uv(dir)).context("mise en place de l'installateur")?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_install_is_not_installed() {
        let dir = std::env::temp_dir().join(format!("homesmart-ha-{}", std::process::id()));
        std::fs::create_dir_all(python(&dir).parent().unwrap()).unwrap();
        std::fs::write(python(&dir), "").unwrap();
        assert!(!is_installed(&dir), "pas de marque de fin");
        std::fs::write(marker(&dir), r#"{"homeassistant":"2020.1.0","python":"3.8.0"}"#).unwrap();
        assert!(!is_installed(&dir), "autre version : à réinstaller");
        std::fs::write(marker(&dir), serde_json::to_vec(&Installed::wanted()).unwrap()).unwrap();
        assert!(is_installed(&dir));
        // Un fichier que le module n'a pas mis reste en place.
        std::fs::write(dir.join("a-moi.txt"), "x").unwrap();
        uninstall(&dir).unwrap();
        assert!(!is_installed(&dir) && dir.join("a-moi.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn errors_say_what_to_do() {
        assert!(reason("error: Failed to fetch\n  Caused by: error sending request for url").contains("Internet"));
        assert!(reason("error: failed to write: No space left on device (os error 28)").contains("place"));
        assert_eq!(reason("warning: x\nerror: No solution found"), "No solution found");
    }

    /// Les secrets des formulaires, avec le vrai cœur de Home Assistant (`host_test.py`).
    #[test]
    #[ignore = "demande le module installé"]
    fn real_module_keeps_saved_secrets_to_itself() {
        let test = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("ha").join("host_test.py");
        let out = Command::new(python(&module_dir())).arg("-B").arg(test).env("PYTHONIOENCODING", "utf-8").stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// Vraie installation (plusieurs centaines de Mo) : `cargo test --lib real_install -- --ignored`
    /// avec `HOMESMART_INTEGRATIONS` vers un dossier d'essai.
    #[test]
    #[ignore = "télécharge Python et Home Assistant"]
    fn real_install() {
        assert!(std::env::var_os("HOMESMART_INTEGRATIONS").is_some(), "indique un dossier d'essai");
        let dir = module_dir();
        let t = std::time::Instant::now();
        install(&dir, &|s| println!("[{:5.1} s] {s}", t.elapsed().as_secs_f64())).unwrap();
        println!("installé en {:.0} s", t.elapsed().as_secs_f64());
        assert!(is_installed(&dir));
    }
}
