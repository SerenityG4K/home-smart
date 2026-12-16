//! Mises à jour du serveur par les releases signées (voir `crate::update`).
//!
//! - Le serveur regarde chaque jour s'il existe une release plus récente, et le note au journal.
//! - Depuis la page d'administration (mot de passe et code redemandés), ou la nuit si les mises à
//!   jour automatiques sont activées, il dépose une demande : `<données>/update.request`.
//! - Le service `homesmart-update` (root, déclenché par cette demande, ou par
//!   `sudo homesmart-admin update`) fait le reste avec le programme installé : il ignore le contenu
//!   de la demande, retélécharge la dernière release, vérifie sa signature puis l'empreinte de
//!   l'archive, essaie le nouveau programme, l'installe par son `install.sh --yes` (réglages
//!   gardés), puis surveille le redémarrage : si le nouveau serveur ne tient pas, l'ancien revient.
//!   Le résultat est rangé dans `/var/lib/homesmart-update/status.json` (dossier de root), que le
//!   serveur relit pour le journal et la page.
//!
//! Le service HomeSmart lui-même ne peut rien installer (utilisateur sans droits, système en
//! lecture seule) : une demande déposée par un serveur compromis ne fait qu'installer la dernière
//! release authentique.
//!
//! Installé par un paquet (.deb, .rpm, Arch) : la mise à jour passe par le gestionnaire de paquets.
//! Sous Windows : par le client de bureau, qui remplace aussi le serveur posé à côté de lui.

use super::Server;
use crate::hub::{Level, Source};
use crate::update::{self as release, Manifest};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Demande déposée par le serveur (déclenche `homesmart-update.path`).
pub const REQUEST: &str = "update.request";
/// Dossier de root : résultat de la dernière installation, fichiers de travail.
pub const STATE_DIR: &str = "/var/lib/homesmart-update";
/// Programmes installés par le script (les paquets vont dans /usr/bin).
pub const SCRIPT_BIN: &str = "/usr/local/bin/homesmart-server";
pub const SCRIPT_CLI: &str = "/usr/local/bin/homesmart-cli";
/// Unité qui prend les demandes (installée par `install.sh`).
const PATH_UNIT: &str = "/etc/systemd/system/homesmart-update.path";

/// Comment ce serveur se met à jour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    /// Installé par le script : depuis la page (service `homesmart-update`).
    Page,
    /// Installé par un paquet : apt, dnf ou pacman.
    Package,
    /// Lancé par le client de bureau (Windows) : le client se met à jour avec lui.
    Client,
    /// Ailleurs (compilé à la main…) : remplacer le programme soi-même.
    Manual,
}

pub fn how() -> How {
    let exe = std::env::current_exe().unwrap_or_default();
    if cfg!(windows) {
        How::Client
    } else if exe == Path::new(SCRIPT_BIN) && Path::new(PATH_UNIT).exists() {
        How::Page
    } else if exe.starts_with("/usr/bin") {
        How::Package
    } else {
        How::Manual
    }
}

/// Résultat d'une installation (écrit par root, lu par le serveur).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Applied {
    /// Date (RFC 3339).
    pub at: String,
    pub from: String,
    #[serde(default)]
    pub to: Option<String>,
    pub ok: bool,
    pub message: String,
}

/// Ce que la page affiche.
#[derive(Serialize, Clone, Debug)]
pub struct Status {
    pub current: String,
    pub latest: Option<String>,
    pub published: Option<String>,
    /// Page de la release (notes).
    pub page: Option<String>,
    pub newer: bool,
    /// Dernière vérification (RFC 3339).
    pub checked: Option<String>,
    pub error: Option<String>,
    pub how: How,
    pub auto: bool,
    /// Demande déposée, pas encore prise par le service de mise à jour.
    pub pending: bool,
    pub last: Option<Applied>,
    /// Mises à jour possibles (programme compilé avec la clé des releases).
    pub signed: bool,
}

/// Version et dernier résultat déjà notés au journal (dans le dossier de données).
#[derive(Serialize, Deserialize, Default)]
struct Seen {
    version: String,
    #[serde(default)]
    applied_at: String,
    #[serde(default)]
    announced: String,
}

#[derive(Default)]
struct State {
    manifest: Option<Manifest>,
    checked: Option<chrono::DateTime<chrono::Local>>,
    checked_at: Option<Instant>,
    error: Option<String>,
}

/// État des mises à jour du serveur.
#[derive(Default)]
pub struct Updates {
    state: Mutex<State>,
}

fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn seen_path(server: &Server) -> PathBuf {
    server.paths.data.join("version.json")
}

fn read_seen(server: &Server) -> Seen {
    std::fs::read(seen_path(server)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_seen(server: &Server, s: &Seen) {
    if let Ok(b) = serde_json::to_vec_pretty(s) {
        let _ = std::fs::write(seen_path(server), b);
    }
}

/// Dernier résultat d'installation (Linux, installation par le script).
pub fn last_applied() -> Option<Applied> {
    let b = std::fs::read(Path::new(STATE_DIR).join("status.json")).ok()?;
    serde_json::from_slice(&b).ok()
}

impl Updates {
    pub fn status(&self, server: &Server) -> Status {
        let st = self.state.lock().unwrap();
        let m = st.manifest.as_ref();
        Status {
            current: release::CURRENT.to_string(),
            latest: m.map(|m| m.version.clone()),
            published: m.map(|m| m.published.clone()),
            page: m.map(|m| m.page()),
            newer: m.is_some_and(|m| m.is_newer()),
            checked: st.checked.map(|c| c.to_rfc3339_opts(chrono::SecondsFormat::Secs, false)),
            error: st.error.clone(),
            how: how(),
            auto: server.web_settings().auto_update.unwrap_or(false),
            pending: server.paths.data.join(REQUEST).exists(),
            last: last_applied(),
            signed: release::public_key().is_some(),
        }
    }

    /// Regarde la dernière release (en tâche bloquante : réseau). `force` : même si la dernière
    /// vérification est récente (au plus une par minute).
    pub async fn check(&self, server: &Arc<Server>, force: bool) {
        {
            let st = self.state.lock().unwrap();
            let min = if force { Duration::from_secs(60) } else { Duration::from_secs(20 * 3600) };
            if st.checked_at.is_some_and(|t| t.elapsed() < min) {
                return;
            }
        }
        let got = tokio::task::spawn_blocking(|| release::fetch_manifest(&release::Source::from_env())).await;
        let got = got.map_err(anyhow::Error::from).and_then(|r| r);
        let mut st = self.state.lock().unwrap();
        st.checked = Some(chrono::Local::now());
        st.checked_at = Some(Instant::now());
        match got {
            Ok(m) => {
                st.error = None;
                if m.is_newer() {
                    let mut seen = read_seen(server);
                    if seen.announced != m.version {
                        server.hub.log(
                            Level::Info,
                            Source::System,
                            "",
                            format!("Nouvelle version de HomeSmart disponible : {} (installée : {}). Notes : {}", m.version, release::CURRENT, m.page()),
                        );
                        seen.announced = m.version.clone();
                        write_seen(server, &seen);
                    }
                }
                st.manifest = Some(m);
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if st.error.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("vérification des mises à jour : {msg}");
                }
                st.error = Some(msg);
            }
        }
    }

    /// Dépose la demande d'installation (le service `homesmart-update` la prend).
    pub fn request(&self, server: &Server, by: &str, automatic: bool) -> Result<String> {
        if how() != How::Page {
            bail!("{}", not_from_page(how()));
        }
        let target = {
            let st = self.state.lock().unwrap();
            match st.manifest.as_ref() {
                Some(m) if m.is_newer() => m.version.clone(),
                _ => bail!("aucune version plus récente connue : vérifie d'abord"),
            }
        };
        let body = serde_json::json!({ "by": by, "at": now(), "version": target });
        std::fs::write(server.paths.data.join(REQUEST), serde_json::to_vec(&body)?).context("dépôt de la demande de mise à jour")?;
        let msg = if automatic {
            format!("Mise à jour automatique vers HomeSmart {target} lancée (installée : {}) : le serveur va redémarrer", release::CURRENT)
        } else {
            format!("Mise à jour vers HomeSmart {target} demandée depuis la page d'administration par « {by} » (installée : {}) : le serveur va redémarrer", release::CURRENT)
        };
        server.hub.log(Level::Warning, if automatic { Source::System } else { Source::Security }, "", msg);
        Ok(target)
    }
}

/// Pourquoi la page ne peut pas installer elle-même.
pub fn not_from_page(h: How) -> &'static str {
    match h {
        How::Page => "",
        How::Package => "installé par un paquet : mets à jour avec le gestionnaire de paquets (apt, dnf ou pacman)",
        How::Client => "sur ce PC, le serveur se met à jour avec le client de bureau HomeSmart",
        How::Manual => "programme installé à la main : remplace-le par celui de la nouvelle release (ou installe avec le script d'installation)",
    }
}

/// Tâche du serveur : version notée au démarrage, résultats d'installation relus, vérification
/// quotidienne, installation automatique la nuit (3 h – 5 h) si elle est activée.
pub async fn watch(server: Arc<Server>) {
    startup(&server);
    tokio::time::sleep(Duration::from_secs(90)).await;
    loop {
        server.updates.check(&server, false).await;
        applied_result(&server);
        let st = server.updates.status(&server);
        let night = (3..5).contains(&chrono::Timelike::hour(&chrono::Local::now()));
        if st.auto && st.newer && !st.pending && st.how == How::Page && night {
            if let Err(e) = server.updates.request(&server, "mises à jour automatiques", true) {
                tracing::warn!("mise à jour automatique : {e:#}");
            }
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// Au démarrage : changement de version noté au journal.
fn startup(server: &Server) {
    let mut seen = read_seen(server);
    if seen.version != release::CURRENT {
        if !seen.version.is_empty() {
            server.hub.log(Level::Info, Source::System, "", format!("HomeSmart mis à jour : {} → {}", seen.version, release::CURRENT));
        }
        seen.version = release::CURRENT.to_string();
        write_seen(server, &seen);
    }
    applied_result(server);
}

/// Échec d'installation pas encore noté : au journal (le succès l'est au démarrage de la nouvelle
/// version). Une signature refusée est une alerte de sécurité : venue de GitHub, elle voudrait dire
/// qu'une release a été trafiquée.
pub fn applied_result(server: &Server) {
    let Some(a) = last_applied() else { return };
    let mut seen = read_seen(server);
    if seen.applied_at == a.at {
        return;
    }
    if !a.ok {
        let forged = a.message.contains("signature");
        server.hub.log(
            if forged { Level::Critical } else { Level::Warning },
            if forged { Source::Security } else { Source::System },
            "",
            format!("Mise à jour {} non installée : {} (HomeSmart reste en {})", a.to.as_deref().unwrap_or("dernière release"), a.message, release::CURRENT),
        );
    }
    seen.applied_at = a.at;
    write_seen(server, &seen);
}

// ---------- Côté root : `homesmart-server update apply` ----------

/// Installe la dernière release (root, service `homesmart-update` ou `homesmart-admin update`).
/// Écrit toujours le résultat dans `STATE_DIR/status.json`.
#[cfg(target_os = "linux")]
pub fn apply(data: &Path) -> Result<Applied> {
    // La demande n'est qu'un déclencheur : son contenu (écrit par le service) n'est pas lu.
    let _ = std::fs::remove_file(data.join(REQUEST));
    let from = release::CURRENT.to_string();
    let result = apply_inner();
    // Fichiers de travail effacés quoi qu'il arrive (archive, programmes extraits).
    let _ = std::fs::remove_dir_all(Path::new(STATE_DIR).join("work"));
    let applied = match result {
        Ok((to, message)) => Applied { at: now(), from, to, ok: true, message },
        Err((to, e)) => Applied { at: now(), from, to, ok: false, message: format!("{e:#}") },
    };
    let _ = write_status(&applied);
    Ok(applied)
}

#[cfg(target_os = "linux")]
fn write_status(a: &Applied) -> Result<()> {
    let dir = Path::new(STATE_DIR);
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join("status.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(a)?)?;
    std::fs::rename(&tmp, dir.join("status.json"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn effective_uid() -> Option<u32> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines().find_map(|l| l.strip_prefix("Uid:")).and_then(|v| v.split_whitespace().nth(1)).and_then(|v| v.parse().ok())
}

#[cfg(target_os = "linux")]
type Failure = (Option<String>, anyhow::Error);

#[cfg(target_os = "linux")]
fn apply_inner() -> std::result::Result<(Option<String>, String), Failure> {
    use std::process::Command;
    let fail = |to: Option<&str>, e: anyhow::Error| -> Failure { (to.map(str::to_string), e) };
    if effective_uid() != Some(0) {
        return Err(fail(None, anyhow::anyhow!("à lancer en root : sudo homesmart-admin update")));
    }
    let exe = std::env::current_exe().unwrap_or_default();
    if exe != Path::new(SCRIPT_BIN) {
        return Err(fail(None, anyhow::anyhow!("{}", not_from_page(if exe.starts_with("/usr/bin") { How::Package } else { How::Manual }))));
    }
    let src = release::Source::from_env();
    let m = release::fetch_manifest(&src).map_err(|e| fail(None, e))?;
    let to = m.version.clone();
    if !m.is_newer() {
        return Ok((None, format!("déjà à jour (dernière release : {to})")));
    }
    let to_ = Some(to.as_str());
    let asset = release::server_asset().ok_or_else(|| fail(to_, anyhow::anyhow!("pas de serveur publié pour cette machine")))?;
    let work = Path::new(STATE_DIR).join("work");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| fail(to_, e.into()))?;
    let archive = work.join(asset);
    tracing::info!("téléchargement de {asset} ({to})");
    release::download(&src, &m, asset, &archive, &|_, _| {}).map_err(|e| fail(to_, e))?;
    release::extract(&archive, &work).map_err(|e| fail(to_, e))?;
    let dir = work.join(asset.trim_end_matches(".tar.gz"));
    let new_bin = dir.join("homesmart-server");
    let new_cli = dir.join("homesmart-cli");
    // Le nouveau programme doit démarrer ici (bibliothèque C trop ancienne, mauvaise machine…)
    // avant que rien ne soit touché.
    let out = Command::new(&new_bin).arg("--version").output().map_err(|e| fail(to_, anyhow::anyhow!("le nouveau programme ne démarre pas sur cette machine : {e}")))?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !said.contains(&to) {
        return Err(fail(to_, anyhow::anyhow!("le nouveau programme ne démarre pas sur cette machine ({}{})", said.trim(), String::from_utf8_lossy(&out.stderr).trim())));
    }
    // Ancienne version gardée pour revenir en arrière.
    let keep = |p: &str| -> Result<()> {
        if Path::new(p).exists() {
            std::fs::copy(p, format!("{p}.prev")).with_context(|| format!("copie de {p}"))?;
        }
        Ok(())
    };
    keep(SCRIPT_BIN).and_then(|()| keep(SCRIPT_CLI)).map_err(|e| fail(to_, e))?;
    let st = Command::new("bash").arg(dir.join("install.sh")).arg(&new_bin).arg(&new_cli).arg("--yes").status().map_err(|e| fail(to_, e.into()))?;
    // `install.sh` vient de redémarrer le service : tout redémarrage automatique à partir d'ici
    // veut dire que le nouveau serveur tombe.
    let healthy = st.success() && stays_up(n_restarts());
    if !healthy {
        let back = restore();
        let why = if st.success() { "le nouveau serveur ne tient pas" } else { "l'installation a échoué" };
        return Err(fail(
            to_,
            anyhow::anyhow!("{why} ; {} (détails : journalctl -u homesmart-update -u homesmart)", match back {
                Ok(()) => format!("version {} remise en place", release::CURRENT),
                Err(e) => format!("retour à la version {} impossible : {e:#}", release::CURRENT),
            }),
        ));
    }
    let _ = std::fs::remove_dir_all(&work);
    Ok((Some(to.clone()), format!("HomeSmart {to} installé")))
}

#[cfg(target_os = "linux")]
fn n_restarts() -> u64 {
    std::process::Command::new("systemctl")
        .args(["show", "-p", "NRestarts", "--value", "homesmart.service"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(0)
}

/// Le service doit rester actif 15 s d'affilée sans redémarrer (dans la minute).
#[cfg(target_os = "linux")]
fn stays_up(restarts_before: u64) -> bool {
    let start = Instant::now();
    let mut up_since: Option<Instant> = None;
    while start.elapsed() < Duration::from_secs(75) {
        let active = std::process::Command::new("systemctl").args(["is-active", "--quiet", "homesmart.service"]).status().is_ok_and(|s| s.success());
        let restarted = n_restarts() > restarts_before;
        if active && !restarted {
            let since = *up_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(15) {
                return true;
            }
        } else {
            up_since = None;
            if restarted {
                return false;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

/// Remet l'ancienne version (copie puis renommage : jamais d'écriture dans un programme qui tourne).
#[cfg(target_os = "linux")]
fn restore() -> Result<()> {
    for p in [SCRIPT_BIN, SCRIPT_CLI] {
        let prev = format!("{p}.prev");
        if Path::new(&prev).exists() {
            let tmp = format!("{p}.restore");
            std::fs::copy(&prev, &tmp)?;
            std::fs::rename(&tmp, p)?;
        }
    }
    let st = std::process::Command::new("systemctl").args(["restart", "homesmart.service"]).status()?;
    if !st.success() {
        bail!("systemctl restart homesmart a échoué");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applied_round_trips() {
        let a = Applied { at: "2026-12-16T04:00:00+01:00".into(), from: "0.1.0".into(), to: Some("0.2.0".into()), ok: false, message: "x".into() };
        let b: Applied = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn page_explains_other_ways() {
        assert!(not_from_page(How::Package).contains("paquet"));
        assert!(not_from_page(How::Client).contains("client"));
        assert_eq!(not_from_page(How::Page), "");
    }
}
