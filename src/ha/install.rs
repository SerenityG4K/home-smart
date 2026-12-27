//! Installation du module : Python et le paquet `homeassistant`, dans un dossier à part.
//!
//! Rien n'est demandé au système (ni Python installé, ni droits d'administrateur). L'installateur
//! `uv` (Astral, MIT / Apache-2.0) est téléchargé à une version fixée ici et vérifié par son
//! empreinte SHA-256 ; il télécharge ensuite Python (python-build-standalone, empreintes qu'il
//! contient) et les paquets depuis PyPI, aux versions que fixe Home Assistant.
//!
//! Une nouvelle version s'installe toujours à côté de celle qui sert : trois emplacements (celle qui
//! sert, celle d'avant, celle qu'on prépare), et `installed.json` dit lequel est lequel. Une
//! installation ratée ou coupée ne touche donc jamais à ce qui marche.

use super::versions;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const UV_VERSION: &str = "0.13.1";
/// Version exacte de Python : un numéro court (« 3.14 ») passerait par un lien qui peut disparaître.
pub(super) const PYTHON_VERSION: &str = "3.14.8";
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

/// Emplacements possibles. Noms courts : Windows n'ouvre pas un chemin trop long.
const SLOTS: [&str; 3] = ["venv", "venv2", "venv3"];
/// Dossier de l'essai à vide d'une nouvelle version.
pub(crate) const TRIAL: &str = "essai";

fn first_slot() -> String {
    SLOTS[0].into()
}

/// Une version installée, et son emplacement.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Env {
    pub homeassistant: String,
    pub python: String,
    #[serde(default = "first_slot")]
    slot: String,
}

impl Env {
    pub fn new(version: &str, slot: &str) -> Env {
        Env { homeassistant: version.into(), python: PYTHON_VERSION.into(), slot: slot.into() }
    }

    /// Python de cette version.
    pub fn program(&self, dir: &Path) -> PathBuf {
        let env = dir.join(&self.slot);
        if cfg!(windows) { env.join("Scripts").join("python.exe") } else { env.join("bin").join("python") }
    }

    /// Faite avec le Python que veut ce HomeSmart ?
    pub fn python_is_current(&self) -> bool {
        self.python == PYTHON_VERSION
    }
}

/// Ce qui est installé, écrit à la fin : une installation interrompue n'y figure pas.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Installed {
    #[serde(flatten)]
    pub current: Env,
    /// La version d'avant, gardée pour pouvoir y revenir.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Env>,
}

impl Installed {
    pub fn new(current: Env) -> Installed {
        Installed { current, previous: None }
    }

    /// `env` devient la version qui sert.
    pub fn adopt(&mut self, env: Env) {
        self.previous = Some(std::mem::replace(&mut self.current, env));
    }

    /// Revient à la version d'avant ; l'autre est oubliée.
    pub fn back(&mut self) -> Result<()> {
        self.current = self.previous.take().ok_or_else(|| anyhow!("la version d'avant n'est plus là"))?;
        Ok(())
    }

    fn keeps(&self, slot: &str) -> bool {
        self.current.slot == slot || self.previous.as_ref().is_some_and(|p| p.slot == slot)
    }

    /// Un emplacement libre.
    pub fn free(&self) -> &'static str {
        SLOTS.into_iter().find(|s| !self.keeps(s)).unwrap_or(SLOTS[2])
    }
}

fn marker(dir: &Path) -> PathBuf {
    dir.join("installed.json")
}

/// Ce qui est installé, s'il y a quelque chose qui peut servir.
pub fn installed(dir: &Path) -> Option<Installed> {
    let mut i: Installed = serde_json::from_slice(&std::fs::read(marker(dir)).ok()?).ok()?;
    let there = |e: &Env| SLOTS.contains(&e.slot.as_str()) && e.program(dir).exists();
    if !there(&i.current) {
        return None;
    }
    i.previous = i.previous.filter(|p| there(p) && p.slot != i.current.slot);
    Some(i)
}

/// D'un seul coup : une coupure laisse l'ancien contenu ou le nouveau, jamais la moitié.
pub fn save(dir: &Path, i: &Installed) -> Result<()> {
    let tmp = dir.join("installed.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(i)?).and_then(|()| std::fs::rename(&tmp, marker(dir))).with_context(|| format!("écriture de {}", marker(dir).display()))
}

pub fn is_installed(dir: &Path) -> bool {
    installed(dir).is_some()
}

fn uv(dir: &Path) -> PathBuf {
    dir.join("uv").join(if cfg!(windows) { "uv.exe" } else { "uv" })
}

/// Première installation (bloquant, quelques minutes). `progress` reçoit l'étape. Relancée, elle
/// reprend ce qui est déjà téléchargé.
pub fn install(dir: &Path, version: &str, progress: &dyn Fn(String)) -> Result<()> {
    let env = prepare(dir, version, &|n, what| progress(format!("{n} sur 3 : {what}")))?;
    save(dir, &Installed::new(env))
}

/// Installe `version` dans un emplacement libre, sans rien changer à celle qui sert (bloquant).
/// `progress` reçoit le numéro de l'étape, sur 3, et son nom.
pub fn prepare(dir: &Path, version: &str, progress: &dyn Fn(u8, &str)) -> Result<Env> {
    if !versions::is_stable(version) {
        bail!("version de Home Assistant inconnue : {version}");
    }
    let tool = tool().ok_or_else(|| anyhow!("les intégrations Home Assistant ne s'installent pas sur ce système ({} {})", std::env::consts::OS, std::env::consts::ARCH))?;
    std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    progress(1, "l'installateur");
    if !uv_ready(dir) {
        fetch_uv(dir, &tool)?;
    }
    progress(2, "Python");
    run(dir, "Python", &["python", "install", "--no-bin", PYTHON_VERSION])?;
    let base = base_python(dir)?;
    let env = Env::new(version, installed(dir).map_or(SLOTS[0], |i| i.free()));
    // --clear : jamais un reste d'une autre version. Les paquets déjà téléchargés sont dans le cache.
    run(dir, "Python", &["venv", "--clear", "--python", &base.to_string_lossy(), &dir.join(&env.slot).to_string_lossy()])?;
    progress(3, "le cœur de Home Assistant");
    let package = format!("homeassistant=={version}");
    let py = env.program(dir);
    // Paquets tout prêts seulement (aucun compilateur demandé), sauf pyric, en pur Python.
    run(dir, "Home Assistant", &["pip", "install", "--python", &py.to_string_lossy(), "--only-binary", ":all:", "--no-binary", "pyric", &package])?;
    Ok(env)
}

/// Reste-t-il quelque chose à ranger ?
pub fn untidy(dir: &Path) -> bool {
    installed(dir).is_some_and(|i| SLOTS.into_iter().filter(|s| !i.keeps(s)).chain([TRIAL]).any(|s| dir.join(s).exists()))
}

/// Rend la place prise par ce qui ne sert plus : versions ni en service ni gardées, leur Python,
/// l'essai à vide. Ce qui résiste (fichier encore ouvert sous Windows) partira la fois suivante.
pub fn tidy(dir: &Path) {
    let Some(i) = installed(dir) else { return };
    let mut gone = false;
    for slot in SLOTS.into_iter().filter(|s| !i.keeps(s)) {
        let p = dir.join(slot);
        if p.exists() {
            match std::fs::remove_dir_all(&p) {
                Ok(()) => gone = true,
                Err(e) => tracing::warn!("intégrations : {} reste sur le disque : {e}", p.display()),
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir.join(TRIAL));
    if !gone {
        return;
    }
    for v in unused_pythons(dir, &i) {
        let _ = run(dir, "ménage", &["python", "uninstall", &v]);
    }
}

/// Oublie les téléchargements du cœur (les bibliothèques restent : elles servent aux deux versions).
pub fn forget_downloads(dir: &Path) {
    let _ = run(dir, "ménage", &["cache", "clean", "homeassistant"]);
}

/// Versions de Python posées par uv dont plus aucune version gardée ne se sert.
fn unused_pythons(dir: &Path, i: &Installed) -> Vec<String> {
    let used = |v: &str| v == PYTHON_VERSION || i.current.python == v || i.previous.as_ref().is_some_and(|p| p.python == v);
    let names = std::fs::read_dir(dir.join("python")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    // « cpython-3.14.8-windows-… » ; « cpython-3.14-… » n'est qu'un lien.
    names.filter_map(|n| n.strip_prefix("cpython-")?.split('-').next().map(str::to_string)).filter(|v| versions::is_stable(v) && !used(v)).collect()
}

/// Retire le module : seulement ce que `install` et l'hôte y ont mis.
pub fn uninstall(dir: &Path) -> Result<()> {
    let _ = std::fs::remove_file(marker(dir));
    for name in SLOTS.into_iter().chain([TRIAL, "python", "cache", "uv"]) {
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
        let put = |slot: &str| {
            let p = Env::new("0.0.0", slot).program(&dir);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        };
        put("venv");
        assert!(!is_installed(&dir), "pas de marque de fin");
        // Écrit avant les mises à jour : sans emplacement.
        std::fs::write(marker(&dir), r#"{"homeassistant":"2026.12.3","python":"3.14.8"}"#).unwrap();
        let mut i = installed(&dir).unwrap();
        assert_eq!((i.current.slot.as_str(), i.free(), &i.previous), ("venv", "venv2", &None));
        // Une mise à jour, puis une autre : la version d'avant reste, la plus ancienne s'en va.
        for (v, slot) in [("2027.1.0", "venv2"), ("2027.2.0", "venv3"), ("2027.3.0", "venv")] {
            assert_eq!(i.free(), slot);
            put(slot);
            i.adopt(Env::new(v, slot));
            save(&dir, &i).unwrap();
            tidy(&dir);
            assert_eq!(installed(&dir).as_ref(), Some(&i));
            assert_eq!(SLOTS.iter().filter(|s| dir.join(s).exists()).count(), 2, "{v}");
        }
        assert_eq!(i.previous.as_ref().unwrap().homeassistant, "2027.2.0");
        // Une préparation interrompue ne compte pas, et le ménage l'emporte.
        assert!(!untidy(&dir));
        put("venv2");
        assert!(untidy(&dir));
        assert_eq!(installed(&dir).unwrap().current.homeassistant, "2027.3.0");
        i.back().unwrap();
        save(&dir, &i).unwrap();
        tidy(&dir);
        assert_eq!((installed(&dir).unwrap().current.homeassistant.as_str(), dir.join("venv").exists(), dir.join("venv2").exists()), ("2027.2.0", false, false));
        assert!(i.back().is_err(), "rien avant");
        // Un emplacement venu d'ailleurs n'est ni lancé ni effacé.
        std::fs::write(marker(&dir), r#"{"homeassistant":"2027.2.0","python":"3.14.8","slot":"../ailleurs"}"#).unwrap();
        assert!(!is_installed(&dir));
        save(&dir, &i).unwrap();
        let old = |v: &str| std::fs::create_dir_all(dir.join("python").join(format!("cpython-{v}-linux-x86_64-gnu"))).unwrap();
        ["3.13.1", PYTHON_VERSION, "3.14"].into_iter().for_each(old);
        assert_eq!(unused_pythons(&dir, &i), ["3.13.1"]);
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
        let out = Command::new(installed(&module_dir()).unwrap().current.program(&module_dir())).arg("-B").arg(test).env("PYTHONIOENCODING", "utf-8").stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// L'essai à part refuse une version qui n'enregistre plus par le serveur, ou qui ouvre sa page web.
    #[test]
    #[ignore = "demande le module installé"]
    fn real_module_trial_refuses_a_dangerous_version() {
        let test = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("ha").join("trial_test.py");
        let out = Command::new(installed(&module_dir()).unwrap().current.program(&module_dir())).arg("-B").arg(test).env("PYTHONIOENCODING", "utf-8").stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }

    /// Vraie installation (plusieurs centaines de Mo) : `cargo test --lib real_install -- --ignored`
    /// avec `HOMESMART_INTEGRATIONS` vers un dossier d'essai.
    #[test]
    #[ignore = "télécharge Python et Home Assistant"]
    fn real_install() {
        assert!(std::env::var_os("HOMESMART_INTEGRATIONS").is_some(), "indique un dossier d'essai");
        let dir = module_dir();
        let t = std::time::Instant::now();
        install(&dir, super::super::HA_VERSION, &|s| println!("[{:5.1} s] {s}", t.elapsed().as_secs_f64())).unwrap();
        println!("installé en {:.0} s", t.elapsed().as_secs_f64());
        assert!(is_installed(&dir));
    }
}
