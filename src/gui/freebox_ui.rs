//! Page Freebox : association, connexion et débit, Wi-Fi, état de la box, appareils du réseau, appels.

use super::icons::{self, Icon};
use super::{charts, theme, widgets, App, View};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Id, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, Ui};
use homesmart::freebox::{CallKind, LanDevice, PhoneCall, WHERE_RIGHTS};
use homesmart::hub::{FreeboxPairing, FreeboxView};
use homesmart::kinds::fr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Demande à confirmer avant de l'envoyer.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    WifiOff,
    Reboot,
    Remove,
}

#[derive(Default)]
pub struct FreeboxUi {
    ask: Option<Ask>,
    /// Liste des appareils : aussi ceux qui ne sont pas connectés.
    all: bool,
    /// Commande partie, réponse attendue.
    busy: bool,
    done: Arc<Mutex<Option<Result<String, String>>>>,
    /// Capture automatique du bas de la page.
    pub(super) shot_bottom: bool,
}

/// Écart entre deux panneaux.
const GAP: f32 = 16.0;

/// Page de Freebox OS (interface de Free), pour y donner la permission.
const FREEBOX_OS: &str = "http://mafreebox.freebox.fr/";

/// « 84,2 Mbit/s » à partir d'octets par seconde.
fn rate(bytes_per_s: u64) -> String {
    bits(bytes_per_s.saturating_mul(8))
}

/// Débit en bits par seconde, dans l'unité qui se lit le mieux.
fn bits(b: u64) -> String {
    let b = b as f64;
    match b {
        x if x >= 1e9 => format!("{} Gbit/s", fr(x / 1e9, if x % 1e9 == 0.0 { 0 } else { 1 })),
        x if x >= 1e6 => format!("{} Mbit/s", fr(x / 1e6, if x >= 1e8 { 0 } else { 1 })),
        x => format!("{} kbit/s", fr(x / 1e3, 0)),
    }
}

/// Volume de données (Go, To décimaux, comme les fabricants et Free).
fn volume(b: u64) -> String {
    let b = b as f64;
    match b {
        x if x >= 1e12 => format!("{} To", fr(x / 1e12, 2)),
        x if x >= 1e9 => format!("{} Go", fr(x / 1e9, if x >= 1e11 { 0 } else { 1 })),
        x => format!("{} Mo", fr(x / 1e6, 0)),
    }
}

/// Durée en gros : « 12 jours », « 3 h », « 8 min ».
fn about(secs: u64) -> String {
    match secs {
        s if s >= 2 * 86_400 => format!("{} jours", s / 86_400),
        s if s >= 3600 => format!("{} h", s / 3600),
        s if s >= 60 => format!("{} min", s / 60),
        _ => "moins d'une minute".into(),
    }
}

/// « il y a 6 h », ou la date au-delà d'un mois.
fn ago(at: i64, now: i64) -> String {
    let s = (now - at).max(0) as u64;
    if s >= 31 * 86_400 {
        return chrono::DateTime::from_timestamp(at, 0).map(|d| d.with_timezone(&chrono::Local).format("le %d/%m/%Y").to_string()).unwrap_or_default();
    }
    format!("il y a {}", about(s))
}

fn call_when(at: i64) -> String {
    let Some(t) = chrono::DateTime::from_timestamp(at, 0).map(|d| d.with_timezone(&chrono::Local)) else { return String::new() };
    let days = (chrono::Local::now().date_naive() - t.date_naive()).num_days();
    match days {
        0 => t.format("aujourd'hui à %H:%M").to_string(),
        1 => t.format("hier à %H:%M").to_string(),
        _ => t.format("%d/%m à %H:%M").to_string(),
    }
}

/// Icône d'un appareil d'après le type donné par la box.
fn icon_of(kind: &str) -> Icon {
    match kind {
        "smartphone" | "tablet" | "watch" => Icon::Phone,
        "workstation" | "laptop" | "television" | "vg_console" | "multimedia_device" | "freebox_player" | "freebox_hd" | "freebox_crystal" | "freebox_mini" | "freebox_delta" | "freebox_one" | "freebox_pop" => Icon::Screen,
        "ip_camera" => Icon::Camera,
        "ip_phone" => Icon::Phone,
        "outlet" => Icon::Plug,
        "light" => Icon::Bulb,
        "shutter" => Icon::Blinds,
        "speaker" | "smart_speaker" => Icon::Speaker,
        "networking_device" | "freebox_wifi" => Icon::Wifi,
        _ => Icon::Dial,
    }
}

fn panel(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    widgets::panel_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::top_down(Align::Min), add);
    });
}

/// Ligne « libellé, valeur » d'un panneau.
fn fact(ui: &mut Ui, label: &str, value: &str) {
    widgets::row(ui, label, None, |ui| ui.label(RichText::new(value).size(14.0).color(theme::muted())));
}

/// Bandeau d'un état qui demande quelque chose : titre, explication, bouton éventuel.
fn notice(ui: &mut Ui, color: Color32, title: &str, text: &str, button: Option<&str>) -> bool {
    let mut clicked = false;
    egui::Frame::new().fill(theme::surface()).stroke(Stroke::new(1.0, theme::alpha(color, 0.6))).corner_radius(CornerRadius::same(16)).inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            icons::paint(ui.painter(), r, Icon::Alert, color);
            ui.add_space(4.0);
            let room = ui.available_width() - if button.is_some() { 190.0 } else { 0.0 };
            ui.allocate_ui_with_layout(vec2(room, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(title).font(theme::bold(15.0)));
                ui.add(egui::Label::new(RichText::new(text).size(13.5).color(theme::muted())).wrap());
            });
            if let Some(b) = button {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| clicked = ui.add(widgets::primary_button(b, theme::accent()).min_size(vec2(0.0, 36.0))).clicked());
            }
        });
    });
    ui.add_space(14.0);
    clicked
}

impl FreeboxUi {
    /// Capture automatique d'une confirmation.
    pub(super) fn shot_ask_wifi(&mut self) {
        self.ask = Some(Ask::WifiOff);
    }
}

impl App {
    /// Lance une commande de la box ; le résultat s'affiche en bas de la fenêtre.
    fn freebox_send<F>(&mut self, said: &str, f: F)
    where
        F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        self.fbx.busy = true;
        let (slot, ctx, said) = (self.fbx.done.clone(), self.ctx.clone(), said.to_string());
        self.rt.spawn(async move {
            *slot.lock().unwrap() = Some(f.await.map(|_| said).map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
    }

    pub(super) fn freebox_view(&mut self, ui: &mut Ui) {
        // Les chiffres bougent sans qu'on touche à rien.
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let done = self.fbx.done.lock().unwrap().take();
        if let Some(r) = done {
            self.fbx.busy = false;
            match r {
                Ok(m) => self.toast(m, false),
                Err(e) => self.toast(e, true),
            }
        }
        let Some(v) = self.hub.freebox() else {
            widgets::page_header(ui, "Freebox", |_| {});
            ui.add_space(10.0);
            ui.spinner();
            return;
        };
        if !v.paired {
            self.freebox_pairing(ui, &v);
            return;
        }
        let can_change = v.online && v.rights.settings && !self.fbx.busy && !v.rebooting;
        widgets::page_header(ui, "Freebox", |ui| {
            let b = ui.add_enabled(can_change, egui::Button::new("Redémarrer").min_size(vec2(0.0, 34.0)));
            if b.on_disabled_hover_text(if v.rights.settings { "La Freebox ne répond pas" } else { "Permission manquante dans Freebox OS" }).clicked() {
                self.fbx.ask = Some(Ask::Reboot);
            }
        });
        let (strong, rest) = sentence(&v);
        widgets::lede(ui, &strong, &rest);
        ui.add_space(14.0);
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            widgets::cap_width(ui, 1080.0);
            if v.revoked {
                self.freebox_again(ui, &v);
            } else if v.rebooting {
                notice(ui, theme::warn(), "La Freebox redémarre", "Internet et le Wi-Fi reviennent d'eux-mêmes dans quelques minutes.", None);
            } else if let Some(e) = v.error.as_ref().filter(|_| !v.online) {
                notice(ui, theme::warn(), "La Freebox ne répond pas", &format!("{}. Nouvel essai automatique.", upper(e)), None);
            }
            if v.online && !v.rights.settings && notice(ui, theme::accent(), "Lecture seule pour l'instant", &format!("Pour couper le Wi-Fi ou redémarrer la box d'ici, coche « Modification des réglages de la Freebox » dans {WHERE_RIGHTS}. La page le verra toute seule."), Some("Ouvrir Freebox OS")) {
                ui.ctx().open_url(egui::OpenUrl::new_tab(FREEBOX_OS));
            }
            // Même écart entre les panneaux dans les deux sens.
            let gap = |ui: &mut Ui| ui.add_space(GAP - ui.spacing().item_spacing.y);
            panel(ui, |ui| throughput(ui, &v));
            gap(ui);
            if ui.available_width() > 720.0 {
                let before = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, GAP);
                ui.columns(2, |c| {
                    for c in c.iter_mut() {
                        c.spacing_mut().item_spacing.x = before;
                    }
                    self.freebox_network(&mut c[0], &v, can_change);
                    box_state(&mut c[1], &v);
                });
                ui.spacing_mut().item_spacing.x = before;
            } else {
                self.freebox_network(ui, &v, can_change);
                gap(ui);
                box_state(ui, &v);
            }
            gap(ui);
            self.freebox_devices_panel(ui, &v);
            gap(ui);
            self.freebox_calls_panel(ui, &v);
            ui.add_space(10.0);
            if ui.add(egui::Button::new(RichText::new("Retirer cette Freebox de HomeSmart").size(13.0).color(theme::muted())).frame(false)).clicked() {
                self.fbx.ask = Some(Ask::Remove);
            }
            ui.add_space(20.0);
            if self.fbx.shot_bottom {
                ui.scroll_to_cursor(Some(Align::Max));
            }
        });
    }

    /// Wi-Fi et connexion.
    fn freebox_network(&mut self, ui: &mut Ui, v: &FreeboxView, can_change: bool) {
        panel(ui, |ui| {
            widgets::section_title(ui, "Wi-Fi et connexion", None);
            if let Some(w) = &v.wifi {
                let hint = match (w.enabled, w.planned_off) {
                    (true, true) => "Coupé en ce moment par la programmation de Freebox OS",
                    (true, false) => "Allumé",
                    _ => "Coupé : les appareils sans fil n'ont plus de réseau",
                };
                let clicked = widgets::row(ui, "Wi-Fi de la box", Some(hint), |ui| widgets::toggle(ui, w.enabled, theme::accent(), can_change).clicked());
                if clicked && can_change {
                    if w.enabled {
                        self.fbx.ask = Some(Ask::WifiOff);
                    } else {
                        let hub = self.hub.clone();
                        self.freebox_send("Wi-Fi allumé", async move { hub.freebox_wifi(true).await });
                    }
                }
            }
            if let Some(c) = &v.connection {
                fact(ui, "Accès à Internet", c.media_label());
                if c.bandwidth_down > 0 {
                    fact(ui, "Débit possible", &format!("{} en réception, {} en envoi", bits(c.bandwidth_down), bits(c.bandwidth_up)));
                }
                if let Some(ip) = &c.ipv4 {
                    fact(ui, "Adresse publique", ip);
                }
                if let Some(ip) = &c.ipv6 {
                    fact(ui, "Adresse IPv6", ip);
                }
                if c.up {
                    fact(ui, "Échangé depuis la connexion", &format!("{} reçus, {} envoyés", volume(c.bytes_down), volume(c.bytes_up)));
                }
            }
        });
    }

    fn freebox_devices_panel(&mut self, ui: &mut Ui, v: &FreeboxView) {
        let list = self.hub.freebox_devices();
        panel(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Appareils du réseau").font(theme::bold(14.0)).color(theme::muted()));
                if v.devices_known > 0 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let labels = [format!("Connectés ({})", v.devices_active), format!("Tous ({})", v.devices_known)];
                        // Largeur fixe : le composant prend sinon toute la ligne.
                        ui.allocate_ui(vec2(260.0, 32.0), |ui| {
                            if let Some(i) = widgets::segmented(ui, &[&labels[0], &labels[1]], Some(self.fbx.all as usize), theme::accent()) {
                                self.fbx.all = i == 1;
                            }
                        });
                    });
                }
            });
            ui.add_space(4.0);
            if let Some(e) = &v.devices_error {
                ui.label(RichText::new(upper(e)).color(theme::muted()));
                return;
            }
            let now = chrono::Utc::now().timestamp();
            let shown: Vec<&LanDevice> = list.iter().filter(|d| d.active || self.fbx.all).collect();
            if shown.is_empty() {
                ui.label(RichText::new(if v.online { "Lecture de la liste…" } else { "Aucun appareil connu pour l'instant." }).color(theme::faint()));
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, d) in shown.iter().enumerate() {
                device_row(ui, d, now, i > 0);
            }
        });
    }

    fn freebox_calls_panel(&mut self, ui: &mut Ui, v: &FreeboxView) {
        if !v.rights.calls && v.online {
            return;
        }
        let calls = self.hub.freebox_calls();
        panel(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Appels du téléphone fixe").font(theme::bold(14.0)).color(theme::muted()));
                if v.missed_calls > 0 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(v.online && !self.fbx.busy, egui::Button::new("Marquer comme lus")).clicked() {
                            let hub = self.hub.clone();
                            self.freebox_send("Appels marqués comme lus", async move { hub.freebox_calls_read().await });
                        }
                    });
                }
            });
            ui.add_space(4.0);
            if calls.is_empty() {
                ui.label(RichText::new("Aucun appel dans le journal de la box.").color(theme::faint()));
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, c) in calls.iter().take(8).enumerate() {
                call_row(ui, c, i > 0);
            }
        });
    }

    // ---- Association -------------------------------------------------------------------------------

    fn freebox_start_pairing(&mut self) {
        if let Err(e) = self.hub.freebox_pair() {
            self.toast(format!("{e:#}"), true);
        }
    }

    /// Accès perdu : la même demande, sans quitter la page.
    fn freebox_again(&mut self, ui: &mut Ui, v: &FreeboxView) {
        match &v.pairing {
            Some(FreeboxPairing::Asking | FreeboxPairing::Waiting) => {
                notice(ui, theme::accent(), "Regarde l'écran de ta Freebox", "Elle demande si HomeSmart peut y accéder : réponds oui.", None);
            }
            _ => {
                let why = match &v.pairing {
                    Some(FreeboxPairing::Failed(e)) => e.clone(),
                    _ => v.error.clone().unwrap_or_default(),
                };
                if notice(ui, theme::warn(), "HomeSmart n'a plus accès à la Freebox", &format!("{}.", upper(&why)), Some("Associer de nouveau")) {
                    self.freebox_start_pairing();
                }
            }
        }
    }

    fn freebox_pairing(&mut self, ui: &mut Ui, v: &FreeboxView) {
        widgets::page_header(ui, "Freebox", |_| {});
        widgets::lede(ui, "Ta box dans HomeSmart.", " Tout passe par le réseau de la maison, sans compte Free.");
        ui.add_space(16.0);
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            widgets::cap_width(ui, 620.0);
            panel(ui, |ui| match &v.pairing {
                Some(FreeboxPairing::Asking | FreeboxPairing::Waiting) => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(22.0).color(theme::accent()));
                        ui.add_space(6.0);
                        ui.label(RichText::new("Regarde l'écran de ta Freebox").font(theme::bold(19.0)));
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("Elle demande si « HomeSmart » peut y accéder. Réponds oui sur la box elle-même : personne ne peut le faire à distance.").color(theme::muted()));
                    ui.add_space(14.0);
                    if ui.add(egui::Button::new("Annuler").min_size(vec2(0.0, 36.0))).clicked() {
                        self.hub.freebox_pair_cancel();
                    }
                }
                other => {
                    for (icon, what) in [
                        (Icon::Wifi, "Couper ou rallumer le Wi-Fi, redémarrer la box"),
                        (Icon::Bolt, "Débit en direct, coupures d'Internet notées au journal"),
                        (Icon::Phone, "Appareils connectés à la maison, et ceux qui arrivent pour la première fois"),
                        (Icon::Bell, "Appels manqués du téléphone fixe"),
                    ] {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(24.0, 30.0), Sense::hover());
                            icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(20.0, 20.0)), icon, theme::accent());
                            ui.add_space(6.0);
                            ui.label(RichText::new(what).size(14.5));
                        });
                    }
                    if let Some(FreeboxPairing::Failed(e)) = other {
                        ui.add_space(8.0);
                        ui.label(RichText::new(format!("L'association n'a pas abouti : {e}.")).color(theme::crit()));
                    }
                    ui.add_space(14.0);
                    if ui.add(widgets::primary_button(if other.is_some() { "Réessayer" } else { "Associer la Freebox" }, theme::accent()).min_size(vec2(0.0, 40.0))).clicked() {
                        self.freebox_start_pairing();
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("Sois près de la box : elle affichera une question à accepter.").size(13.0).color(theme::faint()));
                }
            });
        });
    }

    // ---- Confirmations -----------------------------------------------------------------------------

    pub(super) fn freebox_dialog(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.fbx.ask else { return };
        let (title, text, go, color) = match ask {
            Ask::WifiOff => (
                "Couper le Wi-Fi ?",
                "Téléphones, prises, lampes et caméras sans fil n'auront plus de réseau, et HomeSmart ne pourra plus les commander. Pour le rallumer, il faudra un ordinateur branché à la box par câble.",
                "Couper le Wi-Fi",
                theme::crit(),
            ),
            Ask::Reboot => ("Redémarrer la Freebox ?", "Internet, le Wi-Fi et le téléphone fixe seront coupés pendant quelques minutes.", "Redémarrer", theme::crit()),
            Ask::Remove => (
                "Retirer la Freebox ?",
                "HomeSmart oublie la box et efface son accès. Tu pourras l'associer de nouveau. Pour supprimer aussi l'autorisation dans la box : Freebox OS › Gestion des accès › Applications.",
                "Retirer",
                theme::crit(),
            ),
        };
        let mut keep = true;
        let frame = egui::Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(20)).inner_margin(Margin::same(24));
        let modal = egui::Modal::new(Id::unique("freebox-ask")).backdrop_color(theme::scrim()).frame(frame).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(title).font(theme::bold(19.0)));
            ui.add_space(6.0);
            ui.label(RichText::new(text).color(theme::muted()));
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(widgets::primary_button(go, color).min_size(vec2(0.0, 36.0))).clicked() {
                    keep = false;
                    let hub = self.hub.clone();
                    match ask {
                        Ask::WifiOff => self.freebox_send("Wi-Fi coupé", async move { hub.freebox_wifi(false).await }),
                        Ask::Reboot => self.freebox_send("La Freebox redémarre", async move { hub.freebox_reboot().await }),
                        Ask::Remove => match self.hub.freebox_remove() {
                            Ok(()) => {
                                self.toast("Freebox retirée", false);
                                self.view = View::Devices;
                            }
                            Err(e) => self.toast(format!("{e:#}"), true),
                        },
                    }
                }
                if ui.add(egui::Button::new("Annuler").min_size(vec2(0.0, 36.0))).clicked() {
                    keep = false;
                }
            });
        });
        if !keep || modal.should_close() {
            self.fbx.ask = None;
        }
    }
}

/// La phrase d'état : ce qui compte, puis le reste.
fn sentence(v: &FreeboxView) -> (String, String) {
    let model = v.model.clone().unwrap_or_else(|| "Freebox".into());
    if v.revoked {
        return ("Accès à refaire.".into(), format!(" {model}."));
    }
    if !v.online {
        return (if v.rebooting { "Redémarrage en cours." } else { "Pas de réponse." }.into(), format!(" {model}."));
    }
    let Some(c) = &v.connection else { return ("Lecture…".into(), String::new()) };
    let strong = match (c.up, c.state.as_str()) {
        (true, _) => "Connectée à Internet.",
        (_, "going_up") => "Connexion à Internet en cours.",
        _ => "Internet est coupé.",
    };
    let up = v.system.as_ref().filter(|s| s.uptime_s > 0).map(|s| format!(", allumée depuis {}", about(s.uptime_s))).unwrap_or_default();
    let devices = match v.devices_active {
        0 => String::new(),
        1 => " 1 appareil connecté.".into(),
        n => format!(" {n} appareils connectés."),
    };
    (strong.into(), format!(" {model}{up}.{devices}"))
}

fn upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Débit : les deux valeurs du moment servent de légende à la courbe.
fn throughput(ui: &mut Ui, v: &FreeboxView) {
    widgets::section_title(ui, "Débit", Some("10 dernières minutes, en Mbit/s"));
    let (down, up) = charts::rate_colors();
    let now = v.connection.as_ref().filter(|_| v.online);
    ui.horizontal(|ui| {
        for (name, value, color) in [("Réception", now.map(|c| c.rate_down), down), ("Envoi", now.map(|c| c.rate_up), up)] {
            let (r, _) = ui.allocate_exact_size(vec2(12.0, 30.0), Sense::hover());
            ui.painter().circle_filled(pos2(r.left() + 5.0, r.center().y), 5.0, color);
            ui.label(RichText::new(name).size(14.0).color(theme::muted()));
            ui.label(RichText::new(value.map(rate).unwrap_or_else(|| "—".into())).font(theme::bold(20.0)));
            ui.add_space(22.0);
        }
    });
    ui.add_space(4.0);
    charts::rate_chart(ui, &v.rates, ui.available_width());
}

/// État matériel de la box et stockage.
fn box_state(ui: &mut Ui, v: &FreeboxView) {
    panel(ui, |ui| {
        widgets::section_title(ui, "La box", None);
        let Some(s) = &v.system else {
            ui.label(RichText::new("Pas encore lu.").color(theme::faint()));
            return;
        };
        if let Some(hot) = s.temps.iter().max_by_key(|t| t.value) {
            let all: Vec<String> = s.temps.iter().map(|t| format!("{} : {} °C", t.name, t.value)).collect();
            widgets::row(ui, "Température", None, |ui| ui.label(RichText::new(format!("{} °C au plus chaud", hot.value)).size(14.0).color(theme::muted())).on_hover_text(all.join("\n")));
        }
        for f in &s.fans {
            fact(ui, if s.fans.len() == 1 { "Ventilateur" } else { &f.name }, &if f.value == 0 { "arrêté".into() } else { format!("{} tr/min", fr(f.value as f64, 0)) });
        }
        fact(ui, "Version", &s.firmware);
        for d in &v.disks {
            let temp = d.temp.map(|t| format!(", {t} °C")).unwrap_or_default();
            if d.partitions.is_empty() {
                fact(ui, &d.name, &format!("{}{temp}", volume(d.total)));
            }
            for p in &d.partitions {
                let hint = format!("{} libres sur {}{temp}", volume(p.free), volume(p.total));
                ui.add_space(4.0);
                widgets::row(ui, &format!("Disque « {} »", if p.label.is_empty() { &d.name } else { &p.label }), Some(&hint), |ui| {
                    let k = (p.used as f32 / p.total.max(1) as f32).clamp(0.0, 1.0);
                    ui.label(RichText::new(format!("{} %", (k * 100.0).round())).size(14.0).color(theme::muted()));
                    let (r, _) = ui.allocate_exact_size(vec2(120.0, 8.0), Sense::hover());
                    ui.painter().rect_filled(r, CornerRadius::same(4), theme::raised());
                    ui.painter().rect_filled(Rect::from_min_size(r.min, vec2((r.width() * k).max(8.0), r.height())), CornerRadius::same(4), if k > 0.92 { theme::warn() } else { theme::accent() });
                });
            }
        }
    });
}

/// Ligne de liste : filet au-dessus, icône, et de quoi écrire à gauche et à droite.
fn list_row(ui: &mut Ui, icon: Icon, tint: Color32, rule: bool) -> (Rect, egui::Response) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    let p = ui.painter();
    if rule {
        p.line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, theme::line()));
    }
    icons::paint(p, Rect::from_center_size(pos2(rect.left() + 11.0, rect.center().y), vec2(19.0, 19.0)), icon, tint);
    (Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), rect.max), resp)
}

fn device_row(ui: &mut Ui, d: &LanDevice, now: i64, rule: bool) {
    let (r, resp) = list_row(ui, icon_of(&d.kind), if d.active { theme::accent() } else { theme::off() }, rule);
    let p = ui.painter();
    let y = r.center().y;
    // À droite : l'adresse d'un appareil connecté, la dernière visite d'un absent.
    let right = match (d.active, d.last_seen) {
        (true, _) => d.ip.clone().unwrap_or_default(),
        (false, Some(t)) => format!("vu {}", ago(t, now)),
        _ => "absent".into(),
    };
    let g = p.layout_no_wrap(right, FontId::proportional(13.5), theme::muted());
    let edge = r.right() - g.size().x;
    p.galley(pos2(edge, y - g.size().y / 2.0), g, theme::muted());
    let ink = if d.active { theme::text() } else { theme::muted() };
    let name = super::one_line(p, &d.name, theme::bold(14.5), ink, edge - r.left() - 20.0);
    let mut x = r.left() + name.size().x + 10.0;
    p.galley(pos2(r.left(), y - name.size().y / 2.0), name, ink);
    if d.first_seen.is_some_and(|t| now - t < 86_400) {
        let g = p.layout_no_wrap("Nouveau".into(), theme::bold(12.0), theme::ink_on(theme::accent()));
        let pill = Rect::from_min_size(pos2(x, y - 10.0), vec2(g.size().x + 16.0, 20.0));
        if pill.right() < edge {
            p.rect_filled(pill, CornerRadius::same(10), theme::accent());
            p.galley(pill.center() - g.size() / 2.0, g, theme::text());
            x = pill.right() + 10.0;
        }
    }
    if edge - x > 60.0 && !d.vendor.is_empty() && !d.name.contains(&d.vendor) {
        let g = super::one_line(p, &d.vendor, FontId::proportional(13.0), theme::faint(), edge - x - 20.0);
        p.galley(pos2(x, y - g.size().y / 2.0), g, theme::faint());
    }
    resp.on_hover_text_at_pointer(format!("Adresse MAC : {}{}", d.mac, d.ip.as_ref().map(|i| format!("\nAdresse IP : {i}")).unwrap_or_default()));
}

fn call_row(ui: &mut Ui, c: &PhoneCall, rule: bool) {
    let missed = c.kind == CallKind::Missed;
    let (r, _) = list_row(ui, Icon::Phone, if missed && c.new { theme::crit() } else { theme::off() }, rule);
    let p = ui.painter();
    let y = r.center().y;
    let what = match c.kind {
        CallKind::Missed => "manqué".to_string(),
        CallKind::Accepted => format!("reçu, {}", homesmart::kinds::fmt_secs(c.duration_s)),
        CallKind::Outgoing => format!("passé, {}", homesmart::kinds::fmt_secs(c.duration_s)),
    };
    let right = p.text(pos2(r.right(), y), Align2::RIGHT_CENTER, call_when(c.at), FontId::proportional(13.5), theme::muted());
    let who = match (c.name.is_empty(), c.number.is_empty()) {
        (true, true) => "Numéro masqué",
        (true, false) => &c.number,
        _ => &c.name,
    };
    let name = super::one_line(p, who, if missed && c.new { theme::bold(14.5) } else { FontId::proportional(14.5) }, theme::text(), right.left() - r.left() - 120.0);
    let x = r.left() + name.size().x + 10.0;
    p.galley(pos2(r.left(), y - name.size().y / 2.0), name, theme::text());
    p.text(pos2(x, y), Align2::LEFT_CENTER, what, FontId::proportional(13.0), if missed && c.new { theme::crit() } else { theme::faint() });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn figures_read_in_french() {
        assert_eq!(rate(10_525_000), "84,2 Mbit/s");
        assert_eq!(rate(9_000), "72 kbit/s");
        assert_eq!((bits(8_000_000_000), bits(940_000_000), bits(2_500_000_000)), ("8 Gbit/s".into(), "940 Mbit/s".into(), "2,5 Gbit/s".into()));
        assert_eq!((volume(1_000_204_886_016), volume(412_316_860_416), volume(41_000_000_000)), ("1,00 To".into(), "412 Go".into(), "41,0 Go".into()));
        assert_eq!((about(12 * 86_400 + 5), about(3700), about(20)), ("12 jours".into(), "1 h".into(), "moins d'une minute".into()));
        assert_eq!(ago(1000, 1000 + 6 * 3600), "il y a 6 h");
        assert!(ago(0, 90 * 86_400).starts_with("le "));
    }

    #[test]
    fn sentence_tells_what_matters_first() {
        let mut v = FreeboxView { paired: true, online: true, model: Some("Freebox v9 (r1)".into()), devices_active: 1, ..Default::default() };
        v.connection = Some(homesmart::freebox::Connection { up: true, state: "up".into(), ..Default::default() });
        assert_eq!(sentence(&v), ("Connectée à Internet.".into(), " Freebox v9 (r1). 1 appareil connecté.".into()));
        v.connection.as_mut().unwrap().up = false;
        assert_eq!(sentence(&v).0, "Internet est coupé.");
        v.online = false;
        assert_eq!(sentence(&v).0, "Pas de réponse.");
        v.revoked = true;
        assert_eq!(sentence(&v).0, "Accès à refaire.");
    }
}
