//! `homesmart-cli release …` : la clé qui signe les releases, et ce que la CI en fait.
//!
//! - `keygen` (une seule fois, sur le PC du mainteneur) : crée la clé Ed25519, range la clé privée
//!   chiffrée sur cette machine (DPAPI, Secret Service), l'envoie sans l'afficher dans le secret
//!   `HOMESMART_RELEASE_KEY` de l'environnement GitHub « release », réservé aux tags v*, et affiche
//!   la clé publique à inscrire dans `src/update.rs` ;
//! - `manifest` et `sign` (CI) : `manifest.json` des fichiers de la release, puis sa signature ;
//! - `verify` : contrôle une release, locale ou en ligne, comme le font les programmes.

use anyhow::{bail, Context, Result};
use base64::Engine as _;
use clap::Subcommand;
use homesmart::protect::{self, Stored};
use homesmart::update;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Variable d'environnement de la clé privée (base64 du PKCS#8) : le secret GitHub de la CI.
const KEY_ENV: &str = "HOMESMART_RELEASE_KEY";
const REPO: &str = "SerenityG4K/home-smart";
/// Environnement GitHub qui garde la clé (réservé aux tags v*).
const ENVIRONMENT: &str = "release";

/// Lance `gh` (GitHub CLI) ; `input` : son entrée standard. Sa sortie n'est pas affichée.
fn gh(args: &[&str], input: Option<&[u8]>) -> Result<()> {
    let mut child = Command::new("gh")
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("gh (GitHub CLI) introuvable : installe-le et connecte-toi (gh auth login), ou relance avec --no-github")?;
    if let Some(bytes) = input {
        child.stdin.take().context("entrée de gh")?.write_all(bytes)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("gh {} : {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[derive(Subcommand)]
pub enum ReleaseCmd {
    /// Crée la clé de signature des releases (une seule fois) : clé privée rangée chiffrée ici et
    /// envoyée dans le secret GitHub HOMESMART_RELEASE_KEY (environnement « release », tags v*
    /// seulement), clé publique affichée
    Keygen {
        /// Dépôt GitHub qui reçoit le secret
        #[arg(long, default_value = REPO)]
        repo: String,
        /// Ne pas envoyer la clé à GitHub (rangée ici seulement)
        #[arg(long)]
        no_github: bool,
        /// Renvoie au secret GitHub la clé déjà rangée ici (sans en créer une autre)
        #[arg(long)]
        resend: bool,
    },
    /// Écrit le manifeste (version, tailles, empreintes) des fichiers d'une release
    Manifest {
        /// Version (tag), ex. v0.2.0
        #[arg(long)]
        version: String,
        /// Fichier à écrire
        #[arg(long, short)]
        out: PathBuf,
        files: Vec<PathBuf>,
    },
    /// Signe un manifeste (clé de HOMESMART_RELEASE_KEY, sinon celle rangée sur cette machine) ;
    /// écrit <manifeste>.sig
    Sign { manifest: PathBuf },
    /// Vérifie une release comme le font les programmes : un dossier (manifeste, signature et
    /// fichiers), sinon la dernière release en ligne
    Verify {
        dir: Option<PathBuf>,
        /// Clé publique (base64) ; par défaut celle inscrite dans ce programme
        #[arg(long)]
        key: Option<String>,
    },
}

pub fn run(cmd: ReleaseCmd, config: &Path) -> Result<()> {
    match cmd {
        ReleaseCmd::Keygen { repo, no_github, resend } => keygen(config, &repo, no_github, resend),
        ReleaseCmd::Manifest { version, out, files } => {
            if files.is_empty() {
                bail!("aucun fichier");
            }
            let published = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let m = update::build_manifest(&version, &published, &files)?;
            std::fs::write(&out, serde_json::to_vec_pretty(&m)?).with_context(|| format!("écriture de {}", out.display()))?;
            println!("{} : version {}, {} fichier(s)", out.display(), m.version, m.files.len());
            Ok(())
        }
        ReleaseCmd::Sign { manifest } => {
            let pkcs8 = private_key(config)?;
            let body = std::fs::read(&manifest).with_context(|| format!("lecture de {}", manifest.display()))?;
            let sig = update::sign(&body, &pkcs8)?;
            let out = PathBuf::from(format!("{}.sig", manifest.display()));
            std::fs::write(&out, format!("{sig}\n"))?;
            println!("{} signé (clé publique {})", manifest.display(), update::public_of(&pkcs8)?);
            Ok(())
        }
        ReleaseCmd::Verify { dir, key } => verify(dir, key),
    }
}

/// Fichier de la clé privée sur cette machine : à côté de la configuration, chiffré.
fn key_path(config: &Path) -> PathBuf {
    config.with_file_name("release-key.json")
}

fn private_key(config: &Path) -> Result<Vec<u8>> {
    if let Ok(b64) = std::env::var(KEY_ENV) {
        if !b64.trim().is_empty() {
            return base64::engine::general_purpose::STANDARD.decode(b64.trim()).context("HOMESMART_RELEASE_KEY illisible (base64)");
        }
    }
    let path = key_path(config);
    match protect::read_file(&path, "clé de release")? {
        Some((k, _)) => Ok(k),
        None => bail!("pas de clé de release : ni {KEY_ENV}, ni {} (homesmart-cli release keygen)", path.display()),
    }
}

fn keygen(config: &Path, repo: &str, no_github: bool, resend: bool) -> Result<()> {
    let path = key_path(config);
    let existing = protect::read_file(&path, "clé de release")?;
    let pkcs8 = match (existing, resend) {
        (Some((k, _)), true) => k,
        (None, true) => bail!("aucune clé rangée dans {} : lance d'abord « release keygen »", path.display()),
        (Some(_), false) => bail!(
            "une clé de release existe déjà ({}). En créer une autre empêcherait les programmes installés de vérifier les prochaines releases. Pour la renvoyer à GitHub : --resend",
            path.display()
        ),
        (None, false) => {
            let (pkcs8, _) = update::generate_key()?;
            match protect::write_file(&path, "clé de release", &pkcs8)? {
                Stored::Sealed(_) => println!("Clé privée rangée chiffrée dans {} (sauvegarde : garde une copie de ce fichier avec ce compte).", path.display()),
                _ => println!("ATTENTION : aucune protection disponible ici, clé privée rangée en clair (lisible par ton seul compte) dans {}.", path.display()),
            }
            pkcs8
        }
    };
    let public = update::public_of(&pkcs8)?;
    if !no_github {
        // Environnement « release » réservé aux tags v* : seul le travail qui signe une release
        // (.github/workflows/release.yml, sur un tag) reçoit la clé ; aucune branche, aucun
        // lancement à la main ne peut s'en servir.
        gh(&["api", "-X", "PUT", &format!("repos/{repo}/environments/{ENVIRONMENT}"), "--input", "-"], Some(br#"{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}"#))
            .context("création de l'environnement GitHub « release »")?;
        // Règle « tags v* » (déjà posée : l'erreur « existe déjà » est sans effet).
        let _ = gh(&["api", "-X", "POST", &format!("repos/{repo}/environments/{ENVIRONMENT}/deployment-branch-policies"), "-f", "name=v*", "-f", "type=tag"], None);
        // Clé envoyée par l'entrée standard de `gh` : jamais affichée ni passée en argument.
        let b64 = base64::engine::general_purpose::STANDARD.encode(&pkcs8);
        gh(&["secret", "set", KEY_ENV, "--env", ENVIRONMENT, "--repo", repo], Some(b64.as_bytes())).with_context(|| format!("enregistrement du secret {KEY_ENV}"))?;
        println!("Secret {KEY_ENV} enregistré dans l'environnement « {ENVIRONMENT} » de {repo}, réservé aux tags v* (la CI signe les releases avec).");
    }
    let pub_path = config.with_file_name("release-key.pub");
    std::fs::write(&pub_path, format!("{public}\n"))?;
    println!("Clé publique (à inscrire dans src/update.rs, OFFICIAL_KEY) : {public}");
    println!("Aussi écrite dans {}.", pub_path.display());
    Ok(())
}

fn verify(dir: Option<PathBuf>, key: Option<String>) -> Result<()> {
    let key = match key {
        Some(k) => {
            let raw = base64::engine::general_purpose::STANDARD.decode(k.trim()).context("clé publique illisible")?;
            <[u8; 32]>::try_from(raw).map_err(|_| anyhow::anyhow!("clé publique : 32 octets attendus"))?
        }
        None => update::public_key().context(update::NO_KEY)?,
    };
    let Some(dir) = dir else {
        let m = update::fetch_manifest(&update::Source::from_env())?;
        println!("Dernière release : {} ({}), signature valide, {} fichier(s).", m.version, m.published, m.files.len());
        println!("{}", if m.is_newer() { "Plus récente que ce programme." } else { "Ce programme est à jour." });
        return Ok(());
    };
    let body = std::fs::read(dir.join(update::MANIFEST))?;
    let sig = std::fs::read_to_string(dir.join(update::SIGNATURE))?;
    let m = update::verify(&body, &sig, &key)?;
    for a in &m.files {
        let f = dir.join(&a.name);
        let got = update::sha256_file(&f)?;
        if got != a.sha256 || std::fs::metadata(&f)?.len() != a.size {
            bail!("{} : ne correspond pas au manifeste", a.name);
        }
        println!("ok  {}", a.name);
    }
    println!("Release {} : signature et {} fichier(s) vérifiés.", m.version, m.files.len());
    Ok(())
}
