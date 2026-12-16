//! Mises à jour du client de bureau par les releases signées (voir `homesmart::update`).
//!
//! Peu après le démarrage puis chaque jour, le client regarde la dernière release. Si elle est plus
//! récente, un bandeau propose de l'installer. L'archive est vérifiée (signature du manifeste avec
//! la clé inscrite dans ce programme, puis taille et empreinte), extraite à côté, puis chaque
//! programme de ce dossier est remplacé : l'ancien est renommé en `.old` (Windows le permet même
//! pendant qu'il tourne) et effacé au démarrage suivant ; si un remplacement échoue, tout est remis
//! comme avant. Le serveur de ce PC (Windows : `homesmart-server.exe` à côté du client) redémarre
//! sur la nouvelle version, puis le client se relance. Chaque étape est notée au journal.

use super::App;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Ui};
use homesmart::api::Perm;
use homesmart::hub::{Level, Source};
use homesmart::update::{self as release, Manifest};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Première vérification après le démarrage, puis une par jour.
const FIRST_CHECK: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone, Debug, Default)]
pub enum Phase {
    #[default]
    Idle,
    Available(Manifest),
    Working { version: String, step: String, got: u64, total: u64 },
    /// Programmes remplacés : redémarrage (serveur de ce PC, puis client).
    Installed { version: String, server_replaced: bool },
    Failed { version: String, error: String },
}

pub struct ClientUpdates {
    phase: Arc<Mutex<Phase>>,
    started: Instant,
    last_check: Option<Instant>,
    /// Version remise à plus tard (jusqu'au prochain démarrage).
    later: Option<String>,
    restarting: bool,
}

impl ClientUpdates {
    pub fn new() -> Self {
        clean_old_files();
        ClientUpdates { phase: Arc::default(), started: Instant::now(), last_check: None, later: None, restarting: false }
    }
}

/// Dossier des programmes (celui du client).
fn program_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Restes d'une mise à jour précédente : anciens programmes et fichiers de travail.
fn clean_old_files() {
    let Some(dir) = program_dir() else { return };
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".old") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir.join(".homesmart-update"));
}

/// Fichiers d'une archive extraite : à la racine, ou dans son unique dossier.
fn payload_root(extracted: &Path) -> PathBuf {
    let entries: Vec<_> = std::fs::read_dir(extracted).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    match entries.as_slice() {
        [only] if only.is_dir() => only.clone(),
        _ => extracted.to_path_buf(),
    }
}

/// Remplace les fichiers de `dir` par ceux de `new` (un niveau, fichiers seulement). L'ancien
/// devient `<nom>.old` ; au moindre échec, tout est remis. Renvoie les noms remplacés ou ajoutés.
pub fn swap_files(new: &Path, dir: &Path) -> anyhow::Result<Vec<String>> {
    use anyhow::Context;
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let undo = |done: &mut Vec<(PathBuf, Option<PathBuf>)>| {
        for (dest, old) in done.drain(..).rev() {
            let _ = std::fs::remove_file(&dest);
            if let Some(old) = old {
                let _ = std::fs::rename(&old, &dest);
            }
        }
    };
    let mut names = Vec::new();
    let files: Vec<PathBuf> = std::fs::read_dir(new).context("lecture des nouveaux programmes")?.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    for src in files {
        let Some(name) = src.file_name().map(|n| n.to_owned()) else { continue };
        let dest = dir.join(&name);
        let old = if dest.exists() {
            let mut o = dest.clone().into_os_string();
            o.push(".old");
            let o = PathBuf::from(o);
            let _ = std::fs::remove_file(&o);
            if let Err(e) = std::fs::rename(&dest, &o) {
                undo(&mut done);
                return Err(e).with_context(|| format!("{} ne peut pas être remplacé (dossier en lecture seule ?)", dest.display()));
            }
            Some(o)
        } else {
            None
        };
        if let Err(e) = std::fs::rename(&src, &dest).or_else(|_| std::fs::copy(&src, &dest).map(|_| ())) {
            if let Some(o) = &old {
                let _ = std::fs::rename(o, &dest);
            }
            undo(&mut done);
            return Err(e).with_context(|| format!("mise en place de {}", dest.display()));
        }
        names.push(name.to_string_lossy().into_owned());
        done.push((dest, old));
    }
    Ok(names)
}

/// Télécharge, vérifie, extrait et met en place la release `m` (fil de travail).
fn install(m: &Manifest, phase: &Arc<Mutex<Phase>>, ctx: &egui::Context) -> anyhow::Result<bool> {
    use anyhow::Context;
    let asset = release::client_asset().context("pas de client publié pour cette machine")?;
    let dir = program_dir().context("dossier du programme introuvable")?;
    let work = dir.join(".homesmart-update");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).with_context(|| format!("{} : impossible d'écrire dans le dossier du programme", work.display()))?;
    let set = |step: &str, got: u64, total: u64| {
        *phase.lock().unwrap() = Phase::Working { version: m.version.clone(), step: step.into(), got, total };
        ctx.request_repaint();
    };
    let archive = work.join(asset);
    release::download(&release::Source::from_env(), m, asset, &archive, &|got, total| set("Téléchargement", got, total))?;
    set("Vérification et installation", 0, 0);
    let extracted = work.join("new");
    release::extract(&archive, &extracted)?;
    let root = payload_root(&extracted);
    let server_name = if cfg!(windows) { "homesmart-server.exe" } else { "homesmart-server" };
    let server_replaced = root.join(server_name).exists() && dir.join(server_name).exists();
    let names = swap_files(&root, &dir)?;
    tracing::info!("mise à jour {} : {}", m.version, names.join(", "));
    let _ = std::fs::remove_dir_all(&work);
    Ok(server_replaced)
}

/// Relance ce programme (le nouveau, au même endroit) avec les mêmes arguments.
fn relaunch() {
    let Some(exe) = std::env::current_exe().ok().map(|p| {
        let s = p.to_string_lossy().into_owned();
        s.strip_suffix(".old").map(PathBuf::from).unwrap_or(p)
    }) else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1));
    let _ = cmd.spawn();
}

impl App {
    /// Vérification au démarrage puis quotidienne (fil à part : réseau).
    pub(super) fn updates_tick(&mut self) {
        let u = &mut self.upd;
        if self.demo || release::public_key().is_none() || release::client_asset().is_none() {
            return;
        }
        let due = match u.last_check {
            None => u.started.elapsed() >= FIRST_CHECK,
            Some(t) => t.elapsed() >= EVERY,
        };
        if !due || !matches!(*u.phase.lock().unwrap(), Phase::Idle | Phase::Available(_)) {
            if u.last_check.is_none() {
                self.ctx.request_repaint_after(FIRST_CHECK.saturating_sub(u.started.elapsed()) + Duration::from_millis(100));
            }
            return;
        }
        u.last_check = Some(Instant::now());
        let (phase, ctx) = (u.phase.clone(), self.ctx.clone());
        std::thread::spawn(move || match release::fetch_manifest(&release::Source::from_env()) {
            Ok(m) if m.is_newer() => {
                *phase.lock().unwrap() = Phase::Available(m);
                ctx.request_repaint();
            }
            Ok(_) => {}
            Err(e) => tracing::info!("mises à jour du client : {e:#}"),
        });
    }

    /// Bandeau : nouvelle version, progression, échec. Après l'installation : redémarrages.
    pub(super) fn update_banner(&mut self, ui: &mut Ui, rail: bool) {
        let phase = self.upd.phase.lock().unwrap().clone();
        let pad = if rail { 22 } else { 36 };
        match phase {
            Phase::Idle => {}
            Phase::Available(m) if self.upd.later.as_deref() == Some(m.version.as_str()) => {}
            Phase::Available(m) => {
                let mut act: Option<bool> = None;
                banner(ui, pad, super::theme::accent(), |ui, ink| {
                    ui.label(RichText::new(format!("HomeSmart {} est disponible (installé : {}).", m.version, release::CURRENT)).strong().color(ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let b = egui::Button::new(RichText::new("Installer et redémarrer").strong().color(super::theme::accent())).fill(Color32::WHITE).corner_radius(CornerRadius::same(10));
                        if ui.add(b).clicked() {
                            act = Some(true);
                        }
                        if ui.add(quiet_button("Plus tard", ink)).clicked() {
                            act = Some(false);
                        }
                        if ui.add(quiet_button("Notes de version", ink)).clicked() {
                            open_url(&m.page());
                        }
                    });
                });
                match act {
                    Some(true) => self.start_install(m),
                    Some(false) => self.upd.later = Some(m.version.clone()),
                    None => {}
                }
            }
            Phase::Working { version, step, got, total } => {
                banner(ui, pad, super::theme::accent(), |ui, ink| {
                    ui.spinner();
                    let pct = if total > 0 { format!(" : {} %", got * 100 / total) } else { String::new() };
                    ui.label(RichText::new(format!("Mise à jour vers HomeSmart {version} — {step}{pct}")).strong().color(ink));
                });
            }
            Phase::Installed { version, server_replaced } => {
                banner(ui, pad, super::theme::accent(), |ui, ink| {
                    ui.spinner();
                    ui.label(RichText::new(format!("HomeSmart {version} installé : redémarrage…")).strong().color(ink));
                });
                if !self.upd.restarting {
                    self.upd.restarting = true;
                    self.finish_install(version, server_replaced);
                }
            }
            Phase::Failed { version, error } => {
                let mut close = false;
                banner(ui, pad, super::theme::warn(), |ui, ink| {
                    ui.label(RichText::new(format!("Mise à jour vers {version} non installée : {error}")).strong().color(ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(quiet_button("Fermer", ink)).clicked() {
                            close = true;
                        }
                    });
                });
                if close {
                    *self.upd.phase.lock().unwrap() = Phase::Idle;
                    self.upd.later = Some(version);
                }
            }
        }
    }

    fn start_install(&mut self, m: Manifest) {
        self.hub.log(Level::Info, Source::User, "", format!("Mise à jour du client de bureau vers HomeSmart {} lancée (installé : {})", m.version, release::CURRENT));
        let (phase, ctx) = (self.upd.phase.clone(), self.ctx.clone());
        *phase.lock().unwrap() = Phase::Working { version: m.version.clone(), step: "Téléchargement".into(), got: 0, total: 0 };
        std::thread::spawn(move || {
            let next = match install(&m, &phase, &ctx) {
                Ok(server_replaced) => Phase::Installed { version: m.version.clone(), server_replaced },
                Err(e) => Phase::Failed { version: m.version.clone(), error: format!("{e:#}") },
            };
            *phase.lock().unwrap() = next;
            ctx.request_repaint();
        });
    }

    /// Programmes en place : le serveur de ce PC redémarre sur la nouvelle version (s'il vient de
    /// ce dossier et que le compte en a le droit), puis le client se relance.
    fn finish_install(&mut self, version: String, server_replaced: bool) {
        let restart_server = server_replaced && self.hub.server_on_this_pc() && self.hub.welcome().is_some_and(|w| w.perms.contains(&Perm::Security));
        self.hub.log(
            Level::Info,
            Source::User,
            "",
            format!(
                "Client de bureau mis à jour : {} → {version}{}",
                release::CURRENT,
                if restart_server { " ; le serveur de ce PC redémarre sur la nouvelle version" } else if server_replaced { " ; le serveur de ce PC passera à la nouvelle version à son prochain démarrage" } else { "" }
            ),
        );
        self.flush();
        let hub = self.hub.clone();
        self.rt.spawn(async move {
            if restart_server {
                match hub.restart_server(&format!("mise à jour vers HomeSmart {version}")).await {
                    // Le client relancé doit trouver le nouveau serveur debout.
                    Ok(()) => hub.wait_local_restart().await,
                    Err(e) => tracing::warn!("redémarrage du serveur de ce PC : {e:#}"),
                }
            } else {
                // Le temps que le journal parte.
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            relaunch();
            std::process::exit(0);
        });
    }
}

fn banner(ui: &mut Ui, pad: i8, fill: Color32, add: impl FnOnce(&mut Ui, Color32)) {
    let ink = super::theme::ink_on(fill);
    egui::Panel::top("update")
        .show_separator_line(false)
        .frame(egui::Frame::new().fill(fill).inner_margin(Margin::symmetric(pad, 8)))
        .show(ui, |ui| {
            ui.horizontal(|ui| add(ui, ink));
        });
}

/// Bouton discret sur un bandeau coloré : contour et texte de la couleur du bandeau.
fn quiet_button(text: &str, ink: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).color(ink)).fill(Color32::TRANSPARENT).stroke(egui::Stroke::new(1.0, ink)).corner_radius(CornerRadius::same(10))
}

fn open_url(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(url).spawn();
    #[cfg(not(windows))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hs-swap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn swap_keeps_the_old_files_aside() {
        let (dir, new) = (temp("dir"), temp("new"));
        std::fs::write(dir.join("homesmart.exe"), b"ancien").unwrap();
        std::fs::write(dir.join("autre.txt"), b"garde").unwrap();
        std::fs::write(new.join("homesmart.exe"), b"nouveau").unwrap();
        std::fs::write(new.join("DirectML.dll"), b"dll").unwrap();
        let mut names = swap_files(&new, &dir).unwrap();
        names.sort();
        assert_eq!(names, ["DirectML.dll", "homesmart.exe"]);
        assert_eq!(std::fs::read(dir.join("homesmart.exe")).unwrap(), b"nouveau");
        assert_eq!(std::fs::read(dir.join("homesmart.exe.old")).unwrap(), b"ancien");
        assert_eq!(std::fs::read(dir.join("autre.txt")).unwrap(), b"garde");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&new);
    }

    #[test]
    fn archive_with_one_folder_is_opened() {
        let d = temp("root");
        std::fs::create_dir_all(d.join("homesmart-client-linux-x86_64")).unwrap();
        std::fs::write(d.join("homesmart-client-linux-x86_64").join("homesmart"), b"x").unwrap();
        assert_eq!(payload_root(&d), d.join("homesmart-client-linux-x86_64"));
        std::fs::write(d.join("LICENSE"), b"x").unwrap();
        assert_eq!(payload_root(&d), d);
        let _ = std::fs::remove_dir_all(&d);
    }
}
