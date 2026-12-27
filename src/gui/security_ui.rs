//! Connexion au serveur, bandeaux (identifiants par défaut, serveur injoignable) et page
//! Sécurité : mon compte, sessions ouvertes, journal des connexions, serveur.

use super::icons::{self, Icon};
use super::{theme, widgets, App, View};
use eframe::egui::{self, vec2, Align, Color32, CornerRadius, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui};
use homesmart::api::Perm;
use homesmart::client::LinkState;
use homesmart::server_types::{ConnFilter, ConnRecord, SecurityInfo, SessionView};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// État de l'écran de connexion et de la page Sécurité.
pub struct SecUi {
    server: String,
    user: String,
    password: String,
    remember: bool,
    /// Code de double authentification en cours de saisie.
    code: String,
    /// Déjà connecté une fois pendant ce lancement (ensuite : bandeau de reconnexion seulement).
    pub ever_online: bool,
    /// Certificat changé : « j'ai vérifié sur le serveur ».
    checked: bool,
    // Changement d'identifiants.
    current: String,
    new_name: String,
    new_password: String,
    confirm: String,
    change: Slot<String>,
    changing: bool,
    // Données de la page.
    sessions: Slot<Vec<SessionView>>,
    conns: Slot<Vec<ConnRecord>>,
    info: Slot<SecurityInfo>,
    filter: ConnFilter,
    fetched: Option<Instant>,
}

impl SecUi {
    pub fn new(profile: &homesmart::client::Profile) -> SecUi {
        SecUi {
            server: profile.server.clone(),
            user: if profile.user.is_empty() { homesmart::api::DEFAULT_USER.into() } else { profile.user.clone() },
            password: String::new(),
            remember: profile.remember,
            code: String::new(),
            ever_online: false,
            checked: false,
            current: String::new(),
            new_name: String::new(),
            new_password: String::new(),
            confirm: String::new(),
            change: Arc::default(),
            changing: false,
            sessions: Arc::default(),
            conns: Arc::default(),
            info: Arc::default(),
            filter: ConnFilter { limit: 300, ..Default::default() },
            fetched: None,
        }
    }
}

/// Empreinte lisible : groupes de 4 octets, sur deux lignes.
fn grouped(fp: &str) -> String {
    let groups: Vec<String> = fp.split(':').collect::<Vec<_>>().chunks(4).map(|c| c.join(":")).collect();
    groups.chunks(4).map(|l| l.join("  ")).collect::<Vec<_>>().join("
")
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(theme::surface())
        .stroke(Stroke::new(1.0, theme::line()))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::same(26))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), add);
        });
}

/// Rangée de boutons alignés à droite, de hauteur fixe.
fn actions(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), add);
}

/// Formulaire en deux colonnes (libellé, champ).
fn form_grid(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id).num_columns(2).spacing([18.0, 8.0]).min_col_width(170.0).show(ui, add);
}

fn when(t: chrono::DateTime<chrono::Utc>) -> String {
    let local = t.with_timezone(&chrono::Local);
    let today = chrono::Local::now().date_naive();
    if local.date_naive() == today {
        local.format("aujourd'hui %H:%M").to_string()
    } else {
        local.format("%d/%m/%Y %H:%M").to_string()
    }
}

impl App {
    /// L'écran de connexion est-il à afficher (au lieu de la maison) ?
    pub(super) fn needs_login(&mut self) -> bool {
        let state = self.hub.state();
        if state == LinkState::Online {
            self.sec.ever_online = true;
        }
        match state {
            LinkState::Online => false,
            LinkState::Connecting | LinkState::Offline { .. } => !self.sec.ever_online,
            LinkState::LoggedOut { .. } | LinkState::Denied { .. } | LinkState::NeedCode { .. } | LinkState::Untrusted { .. } | LinkState::Changed { .. } => {
                self.sec.ever_online = false;
                true
            }
        }
    }

    /// Écran de connexion au serveur (et confirmation du certificat).
    pub(super) fn login_screen(&mut self, ui: &mut Ui) {
        let state = self.hub.state();
        fx_background(ui);
        // Après le fond (peint sur toute la fenêtre) : une nouvelle version reste visible, utile
        // quand ce client est trop ancien pour le serveur.
        self.update_banner(ui, false);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::TRANSPARENT)).show(ui, |ui| {
            let w = 440.0_f32.min(ui.available_width() - 32.0);
            ui.add_space((ui.available_height() * 0.12).clamp(16.0, 90.0));
            ui.vertical_centered(|ui| {
                ui.set_max_width(w);
                let (r, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(15), theme::accent());
                icons::paint(ui.painter(), r.shrink(11.0), Icon::House, theme::on_accent());
                ui.add_space(10.0);
                ui.label(RichText::new("HomeSmart").font(theme::bold(26.0)));
                ui.label(RichText::new("Connexion au serveur de la maison").color(theme::muted()));
                ui.add_space(18.0);
                card(ui, |ui| match &state {
                    LinkState::Untrusted { fingerprint } => self.trust_card(ui, fingerprint, None),
                    LinkState::Changed { expected, seen } => self.trust_card(ui, seen, Some(expected)),
                    LinkState::NeedCode { reason } => self.code_card(ui, reason.as_deref()),
                    _ => self.login_form(ui, &state),
                });
            });
        });
    }

    fn login_form(&mut self, ui: &mut Ui, state: &LinkState) {
        let busy = matches!(state, LinkState::Connecting | LinkState::Offline { .. });
        ui.spacing_mut().item_spacing.y = 6.0;
        let field = |ui: &mut Ui, label: &str| {
            ui.label(RichText::new(label).size(13.0).color(theme::muted()));
        };
        field(ui, "Serveur");
        ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.sec.server).hint_text("https://192.168.1.10:8130").desired_width(f32::INFINITY));
        ui.add_space(4.0);
        field(ui, "Identifiant");
        ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.sec.user).desired_width(f32::INFINITY));
        ui.add_space(4.0);
        field(ui, "Mot de passe");
        let pw = ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.sec.password).password(true).desired_width(f32::INFINITY));
        let enter = pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if widgets::toggle(ui, self.sec.remember, theme::accent(), !busy).clicked() {
                self.sec.remember = !self.sec.remember;
            }
            ui.label(RichText::new("Rester connecté sur ce PC").size(13.0));
        });
        ui.add_space(10.0);
        match state {
            LinkState::Connecting => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Connexion…").color(theme::muted()));
                });
            }
            LinkState::Offline { reason } => {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(format!("Serveur injoignable ({reason}) : nouvel essai automatique…")).color(theme::warn()));
                });
            }
            LinkState::Denied { reason, retry_after_s } => {
                let mut t = reason.clone();
                if let Some(s) = retry_after_s {
                    t.push_str(&format!(" (réessaie dans {s} s)"));
                }
                ui.label(RichText::new(t).color(theme::crit()));
            }
            LinkState::LoggedOut { reason: Some(r) } => {
                ui.label(RichText::new(r).color(theme::warn()));
            }
            _ => {}
        }
        ui.add_space(8.0);
        actions(ui, |ui| {
            if busy {
                if ui.button("Annuler").clicked() {
                    self.hub.cancel();
                }
            } else {
                let ok = !self.sec.server.trim().is_empty() && !self.sec.user.trim().is_empty() && !self.sec.password.is_empty();
                if ui.add_enabled(ok, widgets::primary_button("Se connecter", theme::accent()).min_size(vec2(130.0, 36.0))).clicked() || (ok && enter) {
                    match self.hub.login(&self.sec.server, &self.sec.user, &self.sec.password, self.sec.remember) {
                        Ok(()) => self.sec.password.clear(),
                        Err(e) => self.toast(format!("{e:#}"), true),
                    }
                }
            }
        });
        ui.add_space(10.0);
        ui.label(
            RichText::new("Premier démarrage du serveur : identifiant admin, mot de passe admin. Change-les dès la connexion (page Sécurité).")
                .size(12.5)
                .color(theme::faint()),
        );
    }

    /// Code de double authentification, après un mot de passe accepté.
    fn code_card(&mut self, ui: &mut Ui, reason: Option<&str>) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            icons::paint(ui.painter(), r, Icon::Shield, theme::accent());
            ui.label(RichText::new("Double authentification").font(theme::bold(17.0)));
        });
        ui.add_space(8.0);
        ui.label(RichText::new("Tape le code à 6 chiffres affiché par ton application (Aegis, 2FAS, Google Authenticator…), ou l'un de tes codes de secours.").color(theme::muted()));
        ui.add_space(10.0);
        let field = ui.add(egui::TextEdit::singleline(&mut self.sec.code).hint_text("123 456").font(theme::bold(20.0)).desired_width(f32::INFINITY));
        if !field.has_focus() && self.sec.code.is_empty() {
            field.request_focus();
        }
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if let Some(r) = reason {
            ui.add_space(4.0);
            ui.label(RichText::new(r).color(theme::crit()));
        }
        ui.add_space(12.0);
        actions(ui, |ui| {
            let ok = self.sec.code.chars().filter(|c| c.is_ascii_alphanumeric()).count() >= 6;
            if ui.add_enabled(ok, widgets::primary_button("Valider", theme::accent()).min_size(vec2(110.0, 36.0))).clicked() || (ok && enter) {
                self.hub.submit_code(&self.sec.code);
                self.sec.code.clear();
            }
            if ui.button("Annuler").clicked() {
                self.sec.code.clear();
                self.hub.cancel();
            }
        });
    }

    /// Certificat inconnu (`expected` absent) ou changé (`expected` : celui retenu avant).
    fn trust_card(&mut self, ui: &mut Ui, seen: &str, expected: Option<&String>) {
        let changed = expected.is_some();
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            icons::paint(ui.painter(), r, Icon::Shield, if changed { theme::crit() } else { theme::accent() });
            ui.label(RichText::new(if changed { "Le certificat du serveur a changé" } else { "Nouveau serveur : vérifie son certificat" }).font(theme::bold(17.0)));
        });
        ui.add_space(8.0);
        ui.label(
            RichText::new(if changed {
                "Ce n'est pas le certificat accepté jusqu'ici. Si tu n'as pas réinstallé le serveur ni changé son certificat, quelqu'un se fait peut-être passer pour lui : ne continue pas."
            } else {
                "Compare cette empreinte à celle que donne le serveur (au démarrage du service, ou « homesmart-server fingerprint »). Identique : accepte-la, HomeSmart s'en souviendra et refusera tout autre certificat."
            })
            .color(theme::muted()),
        );
        ui.add_space(10.0);
        let mono = |ui: &mut Ui, label: &str, fp: &str, color: Color32| {
            ui.label(RichText::new(label).size(12.5).color(theme::faint()));
            ui.label(RichText::new(grouped(fp)).monospace().size(12.5).color(color));
        };
        if let Some(e) = expected {
            mono(ui, "Accepté jusqu'ici", e, theme::muted());
            ui.add_space(4.0);
        }
        mono(ui, if changed { "Présenté maintenant" } else { "Empreinte SHA-256 du serveur" }, seen, if changed { theme::crit() } else { theme::text() });
        ui.add_space(12.0);
        if changed {
            ui.horizontal(|ui| {
                if widgets::toggle(ui, self.sec.checked, theme::crit(), true).clicked() {
                    self.sec.checked = !self.sec.checked;
                }
                ui.label(RichText::new("J'ai vérifié cette empreinte sur le serveur lui-même").size(13.0));
            });
            ui.add_space(8.0);
        }
        actions(ui, |ui| {
            let accent = if changed { theme::crit() } else { theme::accent() };
            if ui.add_enabled(!changed || self.sec.checked, widgets::primary_button(if changed { "Accepter le nouveau certificat" } else { "Faire confiance" }, accent).min_size(vec2(0.0, 34.0))).clicked() {
                self.sec.checked = false;
                self.hub.trust(seen);
            }
            if ui.button("Annuler").clicked() {
                self.sec.checked = false;
                self.hub.cancel();
            }
        });
    }

    /// Bandeaux permanents : identifiants par défaut ; serveur injoignable.
    pub(super) fn link_banners(&mut self, ui: &mut Ui, rail: bool) {
        let pad = if rail { 22 } else { 36 };
        if let LinkState::Offline { reason } = self.hub.state() {
            egui::Panel::top("offline")
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(theme::warn()).inner_margin(Margin::symmetric(pad, 7)))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(format!("Serveur injoignable ({reason}) : reconnexion automatique… Les commandes attendront.")).strong().color(theme::ink_on(theme::warn())));
                    });
                });
        }
        if self.hub.is_online() && self.hub.default_credentials() && !self.hub.is_demo() {
            egui::Panel::top("defaults")
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(theme::crit()).inner_margin(Margin::symmetric(pad, 8)))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                        icons::paint(ui.painter(), r, Icon::Alert, Color32::WHITE);
                        ui.label(RichText::new("Identifiants par défaut (admin / admin) encore en service : n'importe qui sur ton réseau peut prendre la main.").strong().color(Color32::WHITE));
                        actions(ui, |ui| {
                            let b = egui::Button::new(RichText::new("Les changer").strong().color(theme::crit())).fill(Color32::WHITE).corner_radius(CornerRadius::same(10));
                            if ui.add(b).clicked() {
                                self.view = View::Security;
                            }
                        });
                    });
                });
        }
    }

    fn security_fetch(&mut self) {
        if self.sec.fetched.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return;
        }
        self.sec.fetched = Some(Instant::now());
        let (hub, slot) = (self.hub.clone(), self.sec.sessions.clone());
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            *slot.lock().unwrap() = Some(hub.sessions().await.map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
        let can_security = self.hub.welcome().is_some_and(|w| w.perms.contains(&Perm::Security));
        if can_security {
            let (hub, slot, ctx) = (self.hub.clone(), self.sec.info.clone(), self.ctx.clone());
            self.rt.spawn(async move {
                *slot.lock().unwrap() = Some(hub.security_info().await.map_err(|e| format!("{e:#}")));
                ctx.request_repaint();
            });
            let (hub, slot, ctx, filter) = (self.hub.clone(), self.sec.conns.clone(), self.ctx.clone(), self.sec.filter.clone());
            self.rt.spawn(async move {
                *slot.lock().unwrap() = Some(hub.connections(filter).await.map_err(|e| format!("{e:#}")));
                ctx.request_repaint();
            });
        }
    }

    /// Page Sécurité.
    pub(super) fn security_view(&mut self, ui: &mut Ui) {
        self.security_fetch();
        let welcome = self.hub.welcome().unwrap_or_default();
        let defaults = self.hub.default_credentials();
        widgets::page_header(ui, "Sécurité", |ui| {
            if ui.button("Se déconnecter").clicked() {
                self.hub.logout();
            }
        });
        widgets::lede(ui, "Ton compte et les accès au serveur.", " Les mots de passe sont hachés (Argon2id) sur le serveur ; les connexions sont chiffrées (TLS) et notées.");
        ui.add_space(12.0);
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            widgets::cap_width(ui, 900.0);
            // ----- Mon compte -----
            widgets::panel_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                widgets::section_title(ui, "Mon compte", Some(&format!("session {}", welcome.session)));
                if welcome.mfa {
                    ui.label(RichText::new("Double authentification activée : un code à 6 chiffres est demandé à chaque connexion par mot de passe.").size(12.5).color(theme::accent()));
                } else {
                    ui.label(
                        RichText::new("Double authentification pas activée : ce compte est refusé depuis Internet. Active-la dans la page d'administration web du serveur (/admin).")
                            .size(12.5)
                            .color(theme::warn()),
                    );
                }
                ui.add_space(6.0);
                if defaults {
                    ui.label(RichText::new("Identifiants par défaut : choisis un autre identifiant (ou garde « admin ») et un vrai mot de passe.").color(theme::crit()));
                    ui.add_space(6.0);
                }
                if self.sec.new_name.is_empty() {
                    self.sec.new_name = welcome.user.clone();
                }
                let w = (ui.available_width() - 200.0).clamp(160.0, 320.0);
                let sec = &mut self.sec;
                form_grid(ui, "account", |ui| {
                    ui.label("Identifiant");
                    ui.add(egui::TextEdit::singleline(&mut sec.new_name).desired_width(w));
                    ui.end_row();
                    ui.label("Mot de passe actuel");
                    ui.add(egui::TextEdit::singleline(&mut sec.current).password(true).desired_width(w));
                    ui.end_row();
                    ui.label("Nouveau mot de passe");
                    ui.add(egui::TextEdit::singleline(&mut sec.new_password).password(true).hint_text("10 caractères au moins").desired_width(w));
                    ui.end_row();
                    ui.label("Encore une fois");
                    ui.add(egui::TextEdit::singleline(&mut sec.confirm).password(true).desired_width(w));
                    ui.end_row();
                });
                let mismatch = !self.sec.confirm.is_empty() && self.sec.confirm != self.sec.new_password;
                if mismatch {
                    ui.label(RichText::new("Les deux saisies du nouveau mot de passe diffèrent.").size(12.5).color(theme::crit()));
                }
                if let Some(r) = self.sec.change.lock().unwrap().take() {
                    self.sec.changing = false;
                    match r {
                        Ok(name) => {
                            self.toast(format!("Identifiants enregistrés pour « {name} » ; tes autres sessions sont fermées"), false);
                            (self.sec.current, self.sec.new_password, self.sec.confirm) = (String::new(), String::new(), String::new());
                            self.sec.new_name = name;
                            self.sec.fetched = None;
                        }
                        Err(e) => self.toast(e, true),
                    }
                }
                ui.add_space(6.0);
                actions(ui, |ui| {
                    let ok = !self.sec.current.is_empty() && !self.sec.new_password.is_empty() && !mismatch && self.sec.confirm == self.sec.new_password && !self.sec.changing;
                    if ui.add_enabled(ok, widgets::primary_button("Enregistrer", theme::accent()).min_size(vec2(120.0, 34.0))).clicked() {
                        self.sec.changing = true;
                        let (hub, slot, ctx) = (self.hub.clone(), self.sec.change.clone(), self.ctx.clone());
                        let (cur, name, pw) = (self.sec.current.clone(), self.sec.new_name.trim().to_string(), self.sec.new_password.clone());
                        self.rt.spawn(async move {
                            *slot.lock().unwrap() = Some(hub.change_credentials(&cur, &name, &pw).await.map_err(|e| format!("{e:#}")));
                            ctx.request_repaint();
                        });
                    }
                    if self.sec.changing {
                        ui.spinner();
                    }
                });
            });
            ui.add_space(12.0);

            // ----- Sessions -----
            widgets::panel_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                widgets::section_title(ui, "Sessions ouvertes", None);
                let sessions = self.sec.sessions.lock().unwrap().clone();
                match sessions {
                    None => {
                        ui.spinner();
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).color(theme::crit()));
                    }
                    Some(Ok(list)) => {
                        let mut revoke = None;
                        for s in &list {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(if s.client.is_empty() { "?" } else { &s.client }).strong());
                                ui.label(RichText::new(format!("{} · vue {} · ouverte {}", s.ip, when(s.last_seen), when(s.created))).size(12.5).color(theme::muted()));
                                actions(ui, |ui| {
                                    if s.current {
                                        widgets::pill(ui, "cette session", theme::bg(), theme::accent());
                                    } else if ui.button("Fermer").on_hover_text("Le client devra se reconnecter").clicked() {
                                        revoke = Some(s.id.clone());
                                    }
                                    if s.remember {
                                        widgets::pill(ui, "reste connecté", theme::bg(), theme::faint());
                                    }
                                });
                            });
                            ui.add_space(2.0);
                        }
                        if let Some(id) = revoke {
                            let (hub, ctx) = (self.hub.clone(), self.ctx.clone());
                            self.sec.fetched = None;
                            self.rt.spawn(async move {
                                let _ = hub.revoke_session(&id).await;
                                ctx.request_repaint();
                            });
                        }
                    }
                }
            });
            ui.add_space(12.0);

            if !welcome.perms.contains(&Perm::Security) {
                return;
            }
            // ----- Journal des connexions -----
            widgets::panel_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                widgets::section_title(ui, "Journal des connexions", None);
                ui.horizontal_wrapped(|ui| {
                    let mut changed = false;
                    if widgets::toggle(ui, self.sec.filter.failures_only, theme::crit(), true).clicked() {
                        self.sec.filter.failures_only = !self.sec.filter.failures_only;
                        changed = true;
                    }
                    ui.label(RichText::new("Échecs seulement").size(13.0));
                    ui.add_space(12.0);
                    changed |= ui.add(egui::TextEdit::singleline(&mut self.sec.filter.user).hint_text("compte").desired_width(120.0)).changed();
                    changed |= ui.add(egui::TextEdit::singleline(&mut self.sec.filter.ip).hint_text("adresse").desired_width(140.0)).changed();
                    if ui.button("Actualiser").clicked() || changed {
                        self.sec.fetched = None;
                    }
                });
                ui.add_space(6.0);
                let conns = self.sec.conns.lock().unwrap().clone();
                match conns {
                    None => {
                        ui.spinner();
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).color(theme::crit()));
                    }
                    Some(Ok(list)) if list.is_empty() => {
                        ui.label(RichText::new("Rien à afficher.").color(theme::muted()));
                    }
                    Some(Ok(list)) => {
                        ScrollArea::vertical().id_salt("conns").max_height(340.0).show(ui, |ui| {
                            for r in &list {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(r.at.format("%d/%m %H:%M:%S").to_string()).monospace().size(12.5).color(theme::faint()));
                                    let color = if r.event.is_failure() { theme::crit() } else { theme::text() };
                                    ui.label(RichText::new(r.event.label()).strong().color(color));
                                    if !r.user.is_empty() {
                                        ui.label(RichText::new(&r.user).color(theme::text()));
                                    }
                                    let via = if r.via.is_empty() { String::new() } else { format!(" via {}", r.via) };
                                    ui.label(RichText::new(format!("{}{via}", if r.ip.is_empty() { "inconnue" } else { &r.ip })).monospace().size(12.5).color(theme::muted()));
                                    if !r.client.is_empty() {
                                        ui.label(RichText::new(&r.client).size(12.5).color(theme::muted()));
                                    }
                                    if !r.detail.is_empty() {
                                        ui.label(RichText::new(&r.detail).size(12.5).color(theme::faint()));
                                    }
                                });
                            }
                        });
                    }
                }
            });
            ui.add_space(12.0);

            // ----- Serveur -----
            widgets::panel_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                widgets::section_title(ui, "Serveur", None);
                let info = self.sec.info.lock().unwrap().clone();
                match info {
                    None => {
                        ui.spinner();
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).color(theme::crit()));
                    }
                    Some(Ok(i)) => {
                        let server = self.hub.profile().server;
                        let faint = |t: &str| RichText::new(t.to_string()).color(theme::muted());
                        form_grid(ui, "server", |ui| {
                            ui.label("Adresse");
                            ui.label(&server);
                            ui.end_row();
                            ui.label("Machine");
                            ui.label(format!("{} · HomeSmart {}", i.host, i.version));
                            ui.end_row();
                            ui.label("Écoute (HTTPS seul)");
                            ui.label(i.listen.join(", "));
                            ui.end_row();
                            ui.label("Certificat");
                            ui.horizontal(|ui| {
                                ui.label(faint(if i.tls_mode == "auto" { "auto-signé, empreinte retenue par ce client" } else { "fourni (autorité reconnue)" }));
                                if ui.small_button("Copier l'empreinte").clicked() {
                                    ui.ctx().copy_text(i.fingerprint.clone());
                                }
                            });
                            ui.end_row();
                            ui.label("");
                            ui.label(RichText::new(grouped(&i.fingerprint)).monospace().size(12.5).color(theme::muted()));
                            ui.end_row();
                            ui.label("Secrets au repos");
                            ui.label(RichText::new(&i.at_rest).size(12.5));
                            ui.end_row();
                            ui.label("Proxys de confiance");
                            ui.label(faint(&format!("{}  (seuls à pouvoir donner X-Forwarded-For)", i.trusted_proxies.join(", "))));
                            ui.end_row();
                            if let Some(p) = &i.public_url {
                                ui.label("Adresse publique");
                                ui.label(p);
                                ui.end_row();
                            }
                        });
                        egui::CollapsingHeader::new(RichText::new("Fichiers du serveur").size(13.0).color(theme::muted())).id_salt("srv-files").show(ui, |ui| {
                            ui.label(RichText::new(format!("Réglages : {}", i.settings_file)).size(12.5).color(theme::faint()));
                            ui.label(RichText::new(format!("Journal des connexions : {}", i.connections_log)).size(12.5).color(theme::faint()));
                        });
                        ui.add_space(8.0);
                        actions(ui, |ui| {
                            if ui.button("Ouvrir la page d'administration").on_hover_text("Dans ton navigateur").clicked() {
                                let base = server.trim_end_matches('/').to_string();
                                let url = if base.contains("://") { base } else { format!("https://{base}") };
                                ui.ctx().open_url(egui::OpenUrl::new_tab(format!("{url}/admin")));
                            }
                        });
                    }
                }
            });
        });
    }
}

/// Fond de l'écran de connexion (le même que l'application).
fn fx_background(ui: &mut Ui) {
    super::fx::background(ui.ctx());
}
