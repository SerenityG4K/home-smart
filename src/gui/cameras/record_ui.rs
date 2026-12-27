//! Réglages de l'enregistrement vidéo d'une caméra sur le disque de HomeSmart : quand, quelle image,
//! et la place réservée, commune à toutes les caméras.

use super::super::{theme, widgets, App, Toast};
use super::CameraView;
use eframe::egui::{self, vec2, CornerRadius, Rect, RichText, Sense, Ui};
use homesmart::camera::footage::{RecordConfig, RecordMode, RecordingSettings, LIMIT_GB};
use homesmart::camera::Quality;
use homesmart::hub::{RecordState, RecordUsage, RecordingView, Source};
use homesmart::kinds::{fmt_bytes, plural_days};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Default)]
pub(in crate::gui) struct RecordUi {
    /// Section dépliée d'office (« Régler l'enregistrement », captures d'écran).
    pub open: bool,
    edit: Option<Edit>,
    /// Le serveur travaille (changement de dossier, effacement).
    busy: Arc<AtomicBool>,
    confirm_shrink: bool,
    /// Dossier dont l'effacement attend une confirmation.
    confirm_delete: Option<String>,
}

/// Réglages communs en cours d'édition.
#[derive(Clone, PartialEq)]
struct Edit {
    saved: RecordingSettings,
    limit_gb: u32,
    max_days: u32,
    folder: String,
}

impl Edit {
    fn of(s: &RecordingSettings) -> Edit {
        Edit { saved: s.clone(), limit_gb: s.limit_gb, max_days: s.max_days.unwrap_or(0), folder: s.folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default() }
    }

    fn settings(&self) -> RecordingSettings {
        let folder = self.folder.trim();
        RecordingSettings { limit_gb: self.limit_gb, max_days: (self.max_days > 0).then_some(self.max_days), folder: (!folder.is_empty()).then(|| PathBuf::from(folder)) }
    }
}

/// « Enregistre », « En attente d'un événement »… et la couleur de sa pastille.
fn state_label(c: &CameraView) -> Option<(String, egui::Color32)> {
    let r = &c.rec;
    Some(match r.state {
        RecordState::Off => return None,
        RecordState::Connecting => ("Connexion à la caméra…".into(), theme::muted()),
        RecordState::Watching => ("Prêt : enregistre au prochain événement".into(), theme::LIVE),
        RecordState::Recording if r.kbps >= 1000.0 => (format!("Enregistre · {} Mbit/s", widgets::fr(r.kbps as f64 / 1000.0, 1)), theme::crit()),
        RecordState::Recording if r.kbps >= 1.0 => (format!("Enregistre · {:.0} kbit/s", r.kbps), theme::crit()),
        RecordState::Recording => ("Enregistre".into(), theme::crit()),
        RecordState::Failing => (r.error.clone().unwrap_or_else(|| "N'enregistre pas".into()), theme::warn()),
    })
}

/// « environ 6 jours », « environ 9 heures ».
pub(super) fn lasting(days: f64) -> String {
    if days >= 2.0 {
        format!("environ {} jours", days.round() as i64)
    } else {
        let h = (days * 24.0).round().max(1.0) as i64;
        format!("environ {h} heure{}", if h > 1 { "s" } else { "" })
    }
}

impl App {
    /// Section « Enregistrement vidéo » des réglages d'une caméra.
    pub(in crate::gui) fn record_section(&mut self, ui: &mut Ui, c: &CameraView) {
        let mut apply: Option<RecordConfig> = None;
        let title = match c.rec.config.mode {
            RecordMode::Off => "Enregistrement vidéo".to_string(),
            m => format!("Enregistrement vidéo : {}", m.label()),
        };
        let force = std::mem::take(&mut self.cams.record.open).then_some(true);
        egui::CollapsingHeader::new(RichText::new(title).font(theme::bold(14.0))).id_salt(("cam-record", &c.id)).open(force).show(ui, |ui| {
            ui.label(RichText::new("Garde la vidéo sur le disque de HomeSmart, telle que la caméra l'envoie. Quand la place réservée est pleine, les plus anciennes laissent la leur aux nouvelles.").size(12.5).color(theme::faint()));
            ui.add_space(6.0);
            let mut r = c.rec.config;
            let modes = ["Non", "En continu", "Sur événement"];
            if let Some(i) = widgets::segmented(ui, &modes, RecordMode::ALL.iter().position(|m| *m == r.mode), theme::accent()) {
                r.mode = RecordMode::ALL[i];
            }
            if r.mode != RecordMode::Off {
                if let Some((text, color)) = state_label(c) {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        widgets::dot(ui, color);
                        ui.label(RichText::new(text).size(12.5).color(if c.rec.state == RecordState::Failing { theme::warn() } else { theme::muted() }));
                    });
                }
                ui.add_space(4.0);
                if r.mode == RecordMode::Event {
                    ui.label(RichText::new("Un mouvement, une détection de l'IA, un bruit ou un scénario de cette caméra démarre l'enregistrement.").size(12.5).color(theme::faint()));
                    widgets::row(ui, "Garder avant", None, |ui| ui.add(egui::DragValue::new(&mut r.before_s).range(0..=30).suffix(" s")));
                    widgets::row(ui, "Garder après", None, |ui| ui.add(egui::DragValue::new(&mut r.after_s).range(5..=300).suffix(" s")));
                }
                widgets::row(ui, "Image", Some("Fluide : bien moins de place, moins de détails"), |ui| {
                    // De droite à gauche.
                    for (q, label) in [(Quality::Sub, "Fluide"), (Quality::Main, "HD")] {
                        if ui.add(egui::Button::selectable(r.quality == q, label)).clicked() {
                            r.quality = q;
                        }
                    }
                });
                ui.checkbox(&mut r.audio, "Enregistrer aussi le son");
            }
            if r != c.rec.config {
                // Une valeur qu'on fait glisser ne part qu'une fois relâchée.
                if !ui.input(|i| i.pointer.any_down()) {
                    apply = Some(r);
                }
            }
            ui.add_space(10.0);
            self.storage_ui(ui, c);
        });
        ui.add_space(6.0);
        if let Some(r) = apply {
            if let Err(e) = self.hub.set_camera_record(&c.id, r, Source::User) {
                self.toast(format!("Enregistrement : {e:#}"), true);
            }
        }
    }

    /// Place réservée, dossier et ménage : communs à toutes les caméras.
    fn storage_ui(&mut self, ui: &mut Ui, c: &CameraView) {
        ui.label(RichText::new("Place réservée, pour toutes les caméras").font(theme::bold(13.0)));
        let Some(v) = self.hub.recording() else {
            ui.spinner();
            return;
        };
        let busy = self.cams.record.busy.load(Ordering::Relaxed);
        let mine = v.cameras.iter().find(|u| u.camera.as_deref() == Some(c.id.as_str())).cloned();
        let edit = self.cams.record.edit.get_or_insert_with(|| Edit::of(&v.settings));
        // Changés ailleurs (autre appareil) : on repart de ces valeurs-là.
        if edit.saved != v.settings {
            *edit = Edit::of(&v.settings);
        }
        usage_bar(ui, &v, &c.id);
        let (mut save, mut reset) = (false, false);
        ui.add_enabled_ui(!busy, |ui| {
            widgets::row(ui, "Taille", None, |ui| ui.add(egui::DragValue::new(&mut edit.limit_gb).range(LIMIT_GB).speed(0.5).suffix(" Go")));
            widgets::row(ui, "Effacer après", Some("0 : seulement quand la place manque"), |ui| {
                ui.add(egui::DragValue::new(&mut edit.max_days).range(0..=3650).speed(0.1).custom_formatter(|n, _| if n < 1.0 { "jamais".into() } else { plural_days(n as i64) }).custom_parser(|s| s.split_whitespace().next()?.parse().ok()))
            });
            ui.label(RichText::new("Dossier (sur la machine du serveur)").size(12.5).color(theme::muted()));
            ui.add(egui::TextEdit::singleline(&mut edit.folder).hint_text(v.folder.display().to_string()).desired_width(f32::INFINITY));
        });
        let new = edit.settings();
        let changed = new != v.settings;
        if changed {
            ui.add_space(4.0);
            let shrink = new.folder == v.settings.folder && (new.limit_gb as u64) * 1_000_000_000 < v.used;
            if shrink {
                let lost = v.used - new.limit_gb as u64 * 1_000_000_000;
                ui.label(RichText::new(format!("{} sont déjà utilisés : les {} les plus anciens seront effacés tout de suite.", fmt_bytes(v.used), fmt_bytes(lost))).size(12.5).color(theme::warn()));
                ui.checkbox(&mut self.cams.record.confirm_shrink, "Oui, les effacer");
            }
            if new.folder != v.settings.folder && v.used > 0 {
                ui.label(RichText::new(format!("Les {} déjà enregistrés restent dans l'ancien dossier, sans être effacés ni relus ici.", fmt_bytes(v.used))).size(12.5).color(theme::warn()));
            }
            ui.horizontal(|ui| {
                save = ui.add_enabled(!busy && (!shrink || self.cams.record.confirm_shrink), widgets::primary_button("Appliquer", theme::accent())).clicked();
                reset = ui.button("Annuler").clicked();
                if busy {
                    ui.spinner();
                }
            });
        } else {
            self.cams.record.confirm_shrink = false;
        }
        if let Some(e) = &v.error {
            ui.label(RichText::new(e).size(12.5).color(theme::warn()));
        }
        if reset {
            self.cams.record.edit = None;
        }
        if save {
            self.cams.record.confirm_shrink = false;
            let hub = self.hub.clone();
            self.record_task(async move { hub.set_recording(new, Source::User).await.map(|_| "Réglages des enregistrements appliqués".to_string()) });
        }
        if let Some(u) = mine {
            self.delete_ui(ui, &u, busy, "Effacer les vidéos de cette caméra…");
        }
        // Caméras supprimées : leurs enregistrements restent, et s'effacent ici.
        for u in v.cameras.iter().filter(|u| u.camera.is_none()) {
            self.delete_ui(ui, u, busy, &format!("Effacer les vidéos de « {} », supprimée ({})…", u.name, fmt_bytes(u.bytes)));
        }
    }

    fn delete_ui(&mut self, ui: &mut Ui, u: &RecordUsage, busy: bool, label: &str) {
        ui.add_space(6.0);
        if self.cams.record.confirm_delete.as_ref() != Some(&u.folder) {
            if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                self.cams.record.confirm_delete = Some(u.folder.clone());
            }
            return;
        }
        ui.label(RichText::new(format!("Effacer définitivement {} de vidéo ({}) ?", fmt_bytes(u.bytes), homesmart::kinds::fmt_secs(u.secs.max(0) as u64))).size(13.0).color(theme::warn()));
        ui.horizontal(|ui| {
            if ui.add(widgets::primary_button("Tout effacer", theme::crit())).clicked() {
                self.cams.record.confirm_delete = None;
                self.delete_footage(u);
            }
            if ui.button("Annuler").clicked() {
                self.cams.record.confirm_delete = None;
            }
        });
    }

    fn delete_footage(&mut self, u: &RecordUsage) {
        let (hub, folder) = (self.hub.clone(), u.folder.clone());
        self.cams.rec.forget_days();
        self.record_task(async move { hub.delete_footage(&folder, None, Source::User).await.map(|(_, bytes)| format!("{} effacés", fmt_bytes(bytes))) });
    }

    fn record_task(&mut self, work: impl std::future::Future<Output = anyhow::Result<String>> + Send + 'static) {
        let (busy, toasts, ctx) = (self.cams.record.busy.clone(), self.toasts.clone(), self.ctx.clone());
        busy.store(true, Ordering::Relaxed);
        self.rt.spawn(async move {
            let (text, error) = match work.await {
                Ok(t) => (t, false),
                Err(e) => (format!("{e:#}"), true),
            };
            busy.store(false, Ordering::Relaxed);
            toasts.lock().unwrap().push(Toast { text, error, at: Instant::now() });
            ctx.request_repaint();
        });
    }
}

/// Barre de la place réservée : cette caméra, puis les autres ; ce qu'elle contient et le disque dessous.
fn usage_bar(ui: &mut Ui, v: &RecordingView, id: &str) {
    let limit = v.settings.limit_gb as u64 * 1_000_000_000;
    let mine: u64 = v.cameras.iter().filter(|u| u.camera.as_deref() == Some(id)).map(|u| u.bytes).sum();
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(bar, CornerRadius::same(4), theme::raised_hi());
    let part = |bytes: u64| Rect::from_min_size(bar.min, vec2(bar.width() * (bytes as f32 / limit.max(1) as f32).min(1.0), bar.height()));
    if v.used > 0 {
        p.rect_filled(part(v.used), CornerRadius::same(4), theme::alpha(theme::accent(), 0.4));
    }
    if mine > 0 {
        p.rect_filled(part(mine), CornerRadius::same(4), theme::accent());
    }
    let mut text = format!("{} sur {} Go", fmt_bytes(v.used), v.settings.limit_gb);
    if mine > 0 && mine < v.used {
        text += &format!(", dont {} pour cette caméra", fmt_bytes(mine));
    }
    if let Some(d) = v.days {
        text += &format!(" · de quoi garder {}", lasting(d));
    }
    ui.label(RichText::new(text).size(12.5).color(theme::muted()));
    if v.total > 0 {
        ui.label(RichText::new(format!("Disque : {} libres sur {}. HomeSmart y laisse toujours 2 Go.", fmt_bytes(v.free), fmt_bytes(v.total))).size(12.5).color(theme::faint()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edited_settings_come_back_the_same() {
        for s in [RecordingSettings::default(), RecordingSettings { limit_gb: 500, max_days: Some(30), folder: Some("D:\\Vidéos".into()) }] {
            assert_eq!(Edit::of(&s).settings(), s);
        }
        let mut e = Edit::of(&RecordingSettings::default());
        e.folder = "  ".into();
        assert_eq!(e.settings(), RecordingSettings::default());
    }

    #[test]
    fn how_long_it_lasts() {
        assert_eq!((lasting(6.4).as_str(), lasting(1.5).as_str(), lasting(0.01).as_str()), ("environ 6 jours", "environ 36 heures", "environ 1 heure"));
    }
}
