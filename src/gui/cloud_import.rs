//! Fenêtre « Importer depuis Smart Life » : QR code → liste des appareils → import.
//!
//! Tout se passe sur le serveur : il ouvre la session Smart Life, lit les clés locales et ajoute
//! les appareils choisis. Ce client n'affiche que le QR code et la liste, sans aucune clé.

use super::{theme, widgets, App};
use eframe::egui::{self, vec2, Align, Color32, CornerRadius, Id, Layout, Margin, RichText, Sense, Stroke};
use homesmart::server_types::{CloudChoice, CloudStep};

pub struct CloudImport {
    user_code: String,
    /// Connexion demandée au serveur (sinon : saisie du code).
    started: bool,
    selected: Vec<(String, bool)>,
    /// Étape QR pré-remplie (captures de contrôle de l'interface).
    preview: Option<String>,
}

impl CloudImport {
    pub fn new() -> Self {
        CloudImport { user_code: String::new(), started: false, selected: Vec::new(), preview: None }
    }

    /// Étape QR pré-remplie (captures de contrôle de l'interface).
    pub fn preview_qr() -> Self {
        CloudImport { started: true, preview: Some("tuyaSmart--qrLogin?token=AYpreview0123456789".into()), ..CloudImport::new() }
    }
}

/// Modules du QR code (largeur, cases noires).
pub(super) fn qr_matrix(content: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::new(content).ok()?;
    Some((code.width(), code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect()))
}

pub(super) fn paint_qr(ui: &mut egui::Ui, dark: &[bool], width: usize, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), Color32::WHITE);
    let quiet = 4.0;
    let module = size / (width as f32 + 2.0 * quiet);
    for (i, &on) in dark.iter().enumerate() {
        if on {
            let (x, y) = ((i % width) as f32, (i / width) as f32);
            let min = rect.min + vec2((x + quiet) * module, (y + quiet) * module);
            painter.rect_filled(egui::Rect::from_min_size(min, vec2(module + 0.3, module + 0.3)), 0.0, Color32::BLACK);
        }
    }
}

fn step(ui: &mut egui::Ui, n: &str, text: &str) {
    ui.horizontal(|ui| {
        widgets::pill(ui, n, theme::bg(), theme::accent());
        ui.label(RichText::new(text).size(13.5));
    });
}

impl App {
    pub(super) fn cloud_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut imp) = self.cloud.take() else { return };
        let mut close = false;
        let mut chosen: Option<Vec<String>> = None;
        let discovered = self.hub.discovered();
        let step_now = match &imp.preview {
            Some(p) => Some(CloudStep::Qr(p.clone())),
            None if imp.started => Some(self.hub.cloud_state().unwrap_or(CloudStep::Starting)),
            None => None,
        };
        let frame = egui::Frame::new()
            .fill(theme::surface())
            .stroke(Stroke::new(1.0, theme::line()))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(22));
        let modal = egui::Modal::new(Id::unique("cloud-import")).frame(frame).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.label(RichText::new("Importer depuis Smart Life").size(19.0).strong());
            ui.label(
                RichText::new("Une seule fois : le serveur HomeSmart lit les clés locales de tes appareils, ferme la session, puis pilote tout en Wi-Fi local. Les clés restent sur le serveur.")
                    .size(12.5)
                    .color(theme::muted()),
            );
            ui.add_space(14.0);

            match step_now {
                None => {
                    step(ui, "1", "Dans Smart Life : Moi  ›  ⚙ Paramètres  ›  Compte et sécurité");
                    step(ui, "2", "Copie le « Code utilisateur » et colle-le ici :");
                    ui.add_space(6.0);
                    let r = ui.add(egui::TextEdit::singleline(&mut imp.user_code).hint_text("Code utilisateur (sensible à la casse)").desired_width(f32::INFINITY));
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Dans l'app, la demande d'accès apparaîtra au nom de « Home Assistant » : HomeSmart utilise le même mécanisme que l'intégration Tuya officielle de Home Assistant.")
                            .size(12.5)
                            .color(theme::faint()),
                    );
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ok = !imp.user_code.trim().is_empty();
                        if ui.add_enabled(ok, widgets::primary_button("Afficher le QR code", theme::accent()).min_size(vec2(0.0, 32.0))).clicked() || (ok && enter) {
                            match self.hub.cloud_start(imp.user_code.trim()) {
                                Ok(()) => imp.started = true,
                                Err(e) => self.toast(format!("Import Smart Life : {e:#}"), true),
                            }
                        }
                        if ui.button("Annuler").clicked() {
                            close = true;
                        }
                    });
                }
                Some(CloudStep::Starting) | Some(CloudStep::Working(_)) => {
                    let msg = match &step_now {
                        Some(CloudStep::Working(m)) => m.clone(),
                        _ => "Demande d'un QR code à Smart Life…".to_string(),
                    };
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(msg);
                    });
                    ui.add_space(10.0);
                    if ui.button("Annuler").clicked() {
                        close = true;
                    }
                }
                Some(CloudStep::Qr(content)) => {
                    ui.horizontal(|ui| {
                        match qr_matrix(&content) {
                            Some((width, dark)) => paint_qr(ui, &dark, width, 220.0),
                            None => {
                                ui.label(RichText::new("QR code impossible").color(theme::crit()));
                            }
                        }
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.set_max_width(220.0);
                            step(ui, "1", "Ouvre Smart Life");
                            step(ui, "2", "Accueil  ›  « + » en haut à droite  ›  Scanner");
                            step(ui, "3", "Scanne ce code puis confirme la connexion");
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("En attente du scan…").color(theme::muted()));
                            });
                        });
                    });
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Annuler").clicked() {
                            close = true;
                        }
                    });
                }
                Some(CloudStep::Choose(list)) => {
                    if imp.selected.len() != list.len() {
                        imp.selected = list.iter().map(|d| (d.id.clone(), !d.sub && d.usable)).collect();
                    }
                    ui.label(RichText::new(format!("{} appareil(s) trouvé(s) dans ton compte :", list.len())).strong());
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for (i, d) in list.iter().enumerate() {
                            choice_row(ui, d, &mut imp.selected[i].1, discovered.iter().find(|x| x.device.id == d.id).map(|x| x.device.ip.as_str()));
                            ui.add_space(4.0);
                        }
                    });
                    ui.add_space(10.0);
                    let n = imp.selected.iter().filter(|s| s.1).count();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(n > 0, widgets::primary_button(&format!("Importer ({n})"), theme::accent()).min_size(vec2(0.0, 32.0))).clicked() {
                            chosen = Some(imp.selected.iter().filter(|s| s.1).map(|s| s.0.clone()).collect());
                        }
                        if ui.button("Annuler").clicked() {
                            close = true;
                        }
                    });
                }
                Some(CloudStep::Done(n)) => {
                    ui.label(RichText::new(format!("{n} appareil(s) importé(s), avec leurs clés locales.")).strong());
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(widgets::primary_button("Fermer", theme::accent())).clicked() {
                            close = true;
                        }
                    });
                }
                Some(CloudStep::Error(msg)) => {
                    ui.label(RichText::new(msg).color(theme::crit()));
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(widgets::primary_button("Recommencer", theme::accent())).clicked() {
                            self.hub.cloud_cancel();
                            imp.started = false;
                        }
                        if ui.button("Fermer").clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        if modal.should_close() {
            close = true;
        }
        if let Some(ids) = chosen {
            match self.hub.cloud_import(ids) {
                Ok(n) => self.toast(format!("{n} appareil(s) importé(s) depuis Smart Life"), false),
                Err(e) => self.toast(format!("Import Smart Life : {e:#}"), true),
            }
            close = true;
        }
        if close {
            if imp.started && imp.preview.is_none() {
                self.hub.cloud_cancel();
            }
        } else {
            self.cloud = Some(imp);
        }
    }
}

fn choice_row(ui: &mut egui::Ui, d: &CloudChoice, selected: &mut bool, lan_ip: Option<&str>) {
    let usable = !d.sub && d.usable;
    egui::Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.add_enabled(usable, egui::Checkbox::without_text(selected));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(RichText::new(&d.name).strong());
                let detail = [d.product_name.as_str(), d.home.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ·  ");
                ui.label(RichText::new(detail).size(12.5).color(theme::muted()));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if d.sub {
                    widgets::pill(ui, "via passerelle : non pris en charge", theme::bg(), theme::faint());
                } else if !d.usable {
                    widgets::pill(ui, "pas de clé locale", theme::bg(), theme::crit());
                } else if let Some(ip) = lan_ip {
                    widgets::pill(ui, &format!("sur le Wi-Fi · {ip}"), theme::bg(), theme::accent());
                } else {
                    widgets::pill(ui, "pas vu sur le Wi-Fi", theme::bg(), theme::accent());
                }
            });
        });
    });
}
