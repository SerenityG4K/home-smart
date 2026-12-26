//! Fenêtre d'un protocole natif (Zigbee, MQTT…) : choix de la clé radio ou du serveur, ajout d'appareils avec leur
//! avancement, liste des appareils et réglages du réseau. Les appareils ont la même tuile et le même
//! panneau que ceux des intégrations (`ha_ui`).

use super::ha_add::{line, tall, window};
use super::ha_ui::{Ask, Do, News};
use super::icons::{self, Icon};
use super::{theme, widgets, App, View};
use eframe::egui::{self, vec2, Align, CornerRadius, Id, Label, Layout, Margin, RichText, Sense, Ui};
use homesmart::ha::{HaDevice, HaState};
use homesmart::kinds::fmt_secs;
use homesmart::native::{port::PortInfo, Access, NativeView, Pairing, Protocol, Setup, REGION};

/// Durée d'un ajout.
fn pair_secs(p: Protocol) -> u32 {
    // L'appareil dont on a le code est déjà sur le réseau : il répond vite, ou pas du tout.
    if p.needs_code() { 90 } else { 180 }
}

/// Ce qu'on demande à un réseau.
#[derive(Clone, Debug)]
pub(super) enum NetDo {
    Start(Setup),
    Remove,
    Pair { secs: u32, code: String },
    /// Libère un appareil lié à un autre réseau.
    Free,
    Answer(String),
    /// Région radio de la clé.
    Region(String),
    Reset,
}

pub struct NetUi {
    pub(super) protocol: Protocol,
    ports: Option<Result<Vec<PortInfo>, String>>,
    asked: bool,
    /// Choix d'une autre clé pour un réseau déjà activé.
    moving: bool,
    port: String,
    answer: String,
    /// Code de partage Matter ; `sent` : celui de l'ajout en cours.
    code: String,
    sent: bool,
    /// Serveur MQTT de la maison : utilisateur et mot de passe saisis.
    user: String,
    secret: String,
    /// Celui de HomeSmart : ce qu'il faut donner aux appareils, une fois demandé.
    access: Option<Result<Access, String>>,
}

impl NetUi {
    pub(super) fn new(protocol: Protocol) -> Self {
        NetUi { protocol, ports: None, asked: false, moving: false, port: String::new(), answer: String::new(), code: String::new(), sent: false, user: String::new(), secret: String::new(), access: None }
    }

    pub(super) fn ports_arrived(&mut self, r: Result<Vec<PortInfo>, String>) {
        self.ports = Some(r);
    }

    pub(super) fn access_arrived(&mut self, r: Result<Access, String>) {
        self.access = Some(r);
    }
}

/// Comment mettre un appareil en mode ajout.
fn how_to_pair(p: Protocol) -> &'static str {
    match p {
        Protocol::Zigbee => "Mets l'appareil en mode ajout : souvent un appui de 5 à 10 secondes sur son bouton, jusqu'à ce que son voyant clignote. S'il a déjà servi ailleurs, réinitialise-le d'abord. Commence à un ou deux mètres de la clé.",
        Protocol::Zwave => "Appuie une fois sur le bouton de l'appareil, ou trois fois vite : sa notice le précise. Commence à un ou deux mètres de la clé.",
        Protocol::Matter => "Le code se demande à l'application où l'appareil marche déjà : Apple Maison, Google Home, Alexa, SmartThings ou celle de sa marque. Dans ses réglages, cherche « Mode jumelage », « Associer à une autre app » ou « Partager ». Un appareil jamais installé s'ajoute d'abord là : c'est elle qui le met sur ton Wi-Fi.",
        Protocol::Mqtt => "Dans les réglages de l'appareil (Tasmota, ESPHome, Zigbee2MQTT…), indique ce serveur MQTT et active la découverte Home Assistant. Il apparaît dès qu'il s'annonce.",
    }
}

/// Ce qu'on en attend, en un mot : au survol de son bouton.
pub(super) fn about(p: Protocol) -> &'static str {
    match p {
        Protocol::Zigbee => "Ampoules, capteurs et boutons Zigbee de toutes marques, sans leur passerelle",
        Protocol::Zwave => "Prises, volets et serrures Z-Wave de toutes marques, sans leur passerelle",
        Protocol::Matter => "Appareils Matter de toutes marques, partagés avec Apple Maison, Google Home ou Alexa",
        Protocol::Mqtt => "Tasmota, ESPHome, Zigbee2MQTT et tout ce qui s'annonce par MQTT",
    }
}

/// Logiciels qui pourraient tenir la clé.
fn rivals(p: Protocol) -> &'static str {
    match p {
        Protocol::Zwave => "Un réseau déjà présent sur la clé est repris. Ses appareils chiffrés par un autre logiciel (serrures, détecteurs récents) seront à retirer, puis à ajouter de nouveau. Une clé ne sert qu'à un logiciel à la fois : ferme Z-Wave JS ou Home Assistant s'ils l'utilisent.",
        _ => "Un réseau déjà présent sur la clé est repris tel quel, avec ses appareils. Une clé ne sert qu'à un logiciel à la fois : ferme Zigbee2MQTT ou Home Assistant s'ils l'utilisent.",
    }
}

fn spinner_line(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(RichText::new(text).strong());
    });
}

impl App {
    pub(super) fn network(&self, p: Protocol) -> NativeView {
        self.ha.nets.iter().find(|v| v.protocol == p).cloned().unwrap_or_else(|| NativeView::absent(p))
    }

    pub(super) fn open_network(&mut self, p: Protocol) {
        self.ha.net = Some(NetUi::new(p));
    }

    pub(super) fn network_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut n) = self.ha.net.take() else { return };
        let v = self.network(n.protocol);
        let choosing = n.moving || matches!(v.state, HaState::Absent | HaState::Failed);
        if choosing && n.protocol.needs_stick() && !n.asked {
            n.asked = true;
            let hub = self.hub.clone();
            self.ha_task(async move { News::Ports(hub.native_ports().await.map_err(|e| format!("{e:#}"))) });
        }
        let (mut close, mut open) = (false, None);
        let modal = egui::Modal::new(Id::unique("native-net")).backdrop_color(theme::scrim()).frame(window()).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(n.protocol.name()).font(theme::bold(21.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = widgets::round_button(ui, Icon::Close, false).on_hover_text("Fermer (Échap)").clicked();
                });
            });
            ui.add_space(8.0);
            // La barre de défilement a sa place : elle ne passe pas sur les boutons.
            ui.spacing_mut().scroll.floating_allocated_width = 12.0;
            tall(ctx, 170.0).id_salt(("native-net", n.protocol.id())).show(ui, |ui| match v.state {
                _ if n.moving => self.net_choose(ui, &mut n, &v),
                HaState::Absent => self.net_choose(ui, &mut n, &v),
                HaState::Starting | HaState::Installing => {
                    spinner_line(ui, "Ouverture du réseau…");
                    ui.add_space(6.0);
                    let wait = match n.protocol {
                        Protocol::Matter => "Quelques secondes suffisent. La première fois, HomeSmart télécharge la liste des fabricants.",
                        Protocol::Mqtt => "Quelques secondes suffisent.",
                        _ => "Quelques secondes suffisent, une minute si la clé doit créer son réseau.",
                    };
                    ui.add(Label::new(RichText::new(wait).color(theme::muted())).wrap());
                }
                HaState::Failed => {
                    ui.label(RichText::new("Le réseau ne marche pas").strong().color(theme::warn()));
                    ui.add(Label::new(RichText::new(v.error.clone().unwrap_or_else(|| "Raison inconnue.".into())).color(theme::muted())).wrap());
                    ui.add_space(4.0);
                    ui.label(RichText::new("HomeSmart réessaie tout seul. Rien n'est perdu : tes appareils sont gardés.").size(13.0).color(theme::faint()));
                    ui.add_space(16.0);
                    self.net_choose(ui, &mut n, &v);
                    ui.add_space(16.0);
                    if ui.add(egui::Button::new(RichText::new("Retirer ce réseau…").color(theme::crit())).min_size(vec2(0.0, 34.0))).clicked() {
                        self.net_ask_remove(&v);
                    }
                }
                HaState::Ready => open = self.net_ready(ui, &mut n, &v),
            });
        });
        if let Some(id) = open {
            self.view = View::Devices;
            self.select(&id);
            return;
        }
        if modal.should_close() || close {
            return;
        }
        self.ha.net = Some(n);
    }

    fn net_do(&mut self, p: Protocol, what: NetDo) {
        self.ha_do(Do::Net(p, what), false);
    }

    /// Choix de la clé, ou de l'adresse d'un pont.
    fn net_choose(&mut self, ui: &mut Ui, n: &mut NetUi, v: &NativeView) {
        let p = n.protocol;
        if p == Protocol::Mqtt {
            return self.net_choose_mqtt(ui, n, v);
        }
        if p == Protocol::Matter {
            return self.net_choose_matter(ui, v);
        }
        let name = p.name();
        if v.state == HaState::Absent {
            ui.add(Label::new(RichText::new(format!("HomeSmart parle directement à tes appareils {name}, sans la passerelle ni l'application de leur marque. Il faut une clé {name} branchée au serveur, ou un pont {name} relié au réseau.")).color(theme::muted())).wrap());
            ui.add_space(12.0);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Clés branchées au serveur").font(theme::bold(14.0)).color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match n.ports {
                None => drop(ui.spinner()),
                Some(_) => {
                    if ui.small_button("Chercher à nouveau").clicked() {
                        (n.asked, n.ports) = (false, None);
                    }
                }
            });
        });
        let mut chosen = None;
        match &n.ports {
            None => {}
            Some(Err(e)) => drop(ui.label(RichText::new(e).color(theme::crit()))),
            Some(Ok(list)) if list.is_empty() => {
                ui.label(RichText::new("Aucune pour l'instant. Branche la clé, puis cherche à nouveau.").size(13.0).color(theme::faint()));
            }
            Some(Ok(list)) => {
                for port in list {
                    let title = if port.name.is_empty() { port.path.clone() } else { port.name.clone() };
                    let detail = match port.guess {
                        Some(g) if g == p => format!("Clé {name}, sur {}", port.path),
                        Some(g) => format!("Sans doute une clé {}, sur {}", g.name(), port.path),
                        None if port.name.is_empty() => String::new(),
                        None => port.path.clone(),
                    };
                    if line(ui, &title, &detail, if v.port == port.path { "Réessayer" } else { "Utiliser" }, true) {
                        chosen = Some(port.path.clone());
                    }
                }
            }
        }
        ui.add_space(14.0);
        ui.label(RichText::new("Ou un pont réseau").font(theme::bold(14.0)).color(theme::muted()));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let w = ui.available_width() - 96.0;
            ui.add(egui::TextEdit::singleline(&mut n.port).hint_text("tcp://192.168.1.20:6638").desired_width(w).margin(Margin::symmetric(10, 7)));
            if ui.add_enabled(!n.port.trim().is_empty(), widgets::primary_button("Utiliser", theme::accent()).min_size(vec2(84.0, 34.0))).clicked() {
                chosen = Some(n.port.trim().to_string());
            }
        });
        ui.add_space(10.0);
        ui.add(Label::new(RichText::new(rivals(p)).size(12.5).color(theme::faint())).wrap());
        if n.moving {
            ui.add_space(10.0);
            if ui.button("Garder la clé actuelle").clicked() {
                n.moving = false;
            }
        }
        if let Some(port) = chosen {
            n.moving = false;
            self.net_do(p, NetDo::Start(Setup { port, ..Default::default() }));
        }
    }

    /// Matter : rien à choisir, il suffit de l'activer.
    fn net_choose_matter(&mut self, ui: &mut Ui, v: &NativeView) {
        let absent = v.state == HaState::Absent;
        if absent {
            ui.add(Label::new(RichText::new("HomeSmart commande directement tes appareils Matter, par le réseau local et sans cloud. Ils restent aussi dans Apple Maison, Google Home ou Alexa : un appareil Matter peut servir plusieurs applications à la fois.").color(theme::muted())).wrap());
            ui.add_space(14.0);
        }
        if ui.add(widgets::primary_button(if absent { "Activer Matter" } else { "Réessayer" }, theme::accent()).min_size(vec2(ui.available_width(), 38.0))).clicked() {
            self.net_do(Protocol::Matter, NetDo::Start(Setup::default()));
        }
        if absent {
            ui.add_space(10.0);
            ui.add(Label::new(RichText::new("La première fois, HomeSmart télécharge le registre public des fabricants Matter, pour reconnaître les vrais appareils des copies.").size(12.5).color(theme::faint())).wrap());
        }
    }

    /// Ajout avec un code : le champ, puis où trouver ce code.
    fn net_code(&mut self, ui: &mut Ui, n: &mut NetUi) {
        ui.label(RichText::new("Ajouter un appareil").font(theme::bold(14.0)).color(theme::muted()));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let w = ui.available_width() - 100.0;
            let field = ui.add(egui::TextEdit::singleline(&mut n.code).hint_text("Code de partage, par exemple 1234-567-8901").desired_width(w).margin(Margin::symmetric(10, 7)));
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ready = !n.code.trim().is_empty();
            if ui.add_enabled(ready, widgets::primary_button("Ajouter", theme::accent()).min_size(vec2(88.0, 34.0))).clicked() || (enter && ready) {
                n.sent = true;
                self.net_do(n.protocol, NetDo::Pair { secs: pair_secs(n.protocol), code: n.code.trim().into() });
            }
        });
        ui.add_space(6.0);
        ui.add(Label::new(RichText::new(how_to_pair(n.protocol)).size(12.5).color(theme::faint())).wrap());
    }

    /// MQTT : le serveur de HomeSmart, ou celui de la maison.
    fn net_choose_mqtt(&mut self, ui: &mut Ui, n: &mut NetUi, v: &NativeView) {
        let faint = |ui: &mut Ui, text: &str| drop(ui.add(Label::new(RichText::new(text).size(13.0).color(theme::faint())).wrap()));
        if v.state == HaState::Absent {
            ui.add(Label::new(RichText::new("Tasmota, ESPHome, Zigbee2MQTT et bien d'autres se parlent par un serveur MQTT. HomeSmart y trouve leurs appareils et les commande, sans compte ni Internet.").color(theme::muted())).wrap());
            ui.add_space(14.0);
        }
        let mut chosen = None;
        let own = v.state != HaState::Absent && v.port.is_empty();
        ui.label(RichText::new("Serveur de HomeSmart").font(theme::bold(14.0)).color(theme::muted()));
        ui.add_space(2.0);
        faint(ui, "Rien à installer : tu donnes ensuite son adresse et son mot de passe à tes appareils.");
        ui.add_space(8.0);
        if ui.add(widgets::primary_button(if own { "Relancer" } else { "Utiliser ce serveur" }, theme::accent()).min_size(vec2(ui.available_width(), 38.0))).clicked() {
            chosen = Some(Setup::default());
        }
        ui.add_space(20.0);
        ui.label(RichText::new("Ou un serveur MQTT déjà chez toi").font(theme::bold(14.0)).color(theme::muted()));
        ui.add_space(2.0);
        faint(ui, "Mosquitto, ou celui d'un Zigbee2MQTT ou d'un Home Assistant déjà en place : ses appareils arrivent d'eux-mêmes.");
        ui.add_space(8.0);
        let asked = n.asked;
        if !asked {
            // Ce qui est déjà réglé se retouche, sans tout retaper.
            (n.asked, n.port, n.user) = (true, v.port.clone(), v.user.clone());
        }
        egui::Grid::new("mqtt-server").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            let w = 370.0;
            for (label, text, hint, hidden) in [("Adresse", &mut n.port, "192.168.1.20", false), ("Utilisateur", &mut n.user, "facultatif", false), ("Mot de passe", &mut n.secret, if v.user.is_empty() { "facultatif" } else { "inchangé" }, true)] {
                ui.label(label);
                ui.add(egui::TextEdit::singleline(text).hint_text(hint).password(hidden).desired_width(w).margin(Margin::symmetric(10, 7)));
                ui.end_row();
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!n.port.trim().is_empty(), egui::Button::new("Se connecter").min_size(vec2(0.0, 34.0))).clicked() {
                chosen = Some(Setup { port: n.port.trim().into(), user: n.user.trim().into(), secret: std::mem::take(&mut n.secret), sim: false });
            }
            if n.moving && ui.add(egui::Button::new("Garder le serveur actuel").min_size(vec2(0.0, 34.0))).clicked() {
                n.moving = false;
            }
        });
        if let Some(setup) = chosen {
            (n.moving, n.access) = (false, None);
            self.net_do(n.protocol, NetDo::Start(setup));
        }
    }

    /// Le mot de passe du serveur MQTT de HomeSmart, montré à la demande.
    fn net_access(&mut self, ui: &mut Ui, n: &mut NetUi) {
        let mut ask = false;
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            ui.label(RichText::new("Mot de passe").size(14.0).color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match &n.access {
                None => ask = ui.small_button("Afficher").clicked(),
                Some(Err(e)) => drop(ui.add(Label::new(RichText::new(e).size(14.0).color(theme::crit())).truncate())),
                Some(Ok(a)) => {
                    if ui.small_button("Copier").clicked() {
                        ui.ctx().copy_text(a.password.clone());
                    }
                    ui.add(Label::new(RichText::new(&a.password).size(14.0).monospace()).selectable(true));
                }
            });
        });
        if ask {
            let (hub, p) = (self.hub.clone(), n.protocol);
            self.ha_task(async move { News::Access(hub.native_access(p).await.map_err(|e| format!("{e:#}"))) });
        }
    }

    /// Le réseau marche : ajouter, ouvrir un appareil, régler. Rend l'appareil à ouvrir.
    fn net_ready(&mut self, ui: &mut Ui, n: &mut NetUi, v: &NativeView) -> Option<String> {
        let p = n.protocol;
        let mut open = None;
        let pairing = v.pairing.clone().unwrap_or_default();
        if n.sent && pairing.found.iter().any(|f| f.done) {
            (n.sent, n.code) = (false, String::new());
        }
        // Une question reste à l'écran même quand la porte s'est refermée derrière l'appareil.
        if pairing.left > 0 || pairing.ask.is_some() {
            egui::Frame::new().fill(theme::alpha(theme::accent(), 0.12)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spinner();
                    let title = match (pairing.left, pairing.removing) {
                        (0, _) => "Un appareil arrive".to_string(),
                        (left, true) => format!("Retrait ouvert encore {}", fmt_secs(left.into())),
                        (left, false) if p == Protocol::Mqtt => format!("Recherche encore {}", fmt_secs(left.into())),
                        (_, false) if p.needs_code() => "Ajout en cours".to_string(),
                        (left, false) => format!("Ajout ouvert encore {}", fmt_secs(left.into())),
                    };
                    ui.label(RichText::new(title).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Arrêter").clicked() {
                            self.net_do(p, NetDo::Pair { secs: 0, code: String::new() });
                        }
                    });
                });
                if pairing.left > 0 {
                    let how = if p.needs_code() {
                        "Laisse l'appareil allumé : l'échange prend quelques secondes."
                    } else if pairing.removing { "Appuie une fois sur le bouton de l'appareil, ou trois fois vite : il quitte le réseau auquel il était lié." } else { how_to_pair(p) };
                    ui.add_space(4.0);
                    ui.add(Label::new(RichText::new(how).size(13.0).color(theme::muted())).wrap());
                }
                self.net_question(ui, n, &pairing);
            });
        } else if p.needs_code() {
            self.net_code(ui, n);
        } else if ui.add(widgets::primary_button("Ajouter un appareil", theme::accent()).min_size(vec2(ui.available_width(), 40.0))).clicked() {
            self.net_do(p, NetDo::Pair { secs: pair_secs(p), code: String::new() });
        }
        if p.leaves_by_hand() && pairing.left == 0 && pairing.ask.is_none() {
            ui.add_space(6.0);
            if ui.button("Libérer un appareil qui a servi ailleurs").on_hover_text("Un appareil Z-Wave reste lié à son ancien réseau : il refuse d'être ajouté tant qu'on ne l'a pas libéré.").clicked() {
                self.net_do(p, NetDo::Free);
            }
        }
        for f in &pairing.found {
            ui.add_space(4.0);
            if f.done && !f.device.is_empty() {
                let name = self.ha.device(&f.device).map_or(&f.name, |d| &d.name);
                if line(ui, name, &f.step, "Ouvrir", true) {
                    open = Some(f.device.clone());
                }
                continue;
            }
            ui.horizontal(|ui| {
                ui.set_min_height(44.0);
                if f.failed {
                    let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Alert, theme::warn());
                } else if f.done {
                    let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Check, theme::accent());
                } else {
                    ui.spinner();
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(RichText::new(&f.name).size(14.5));
                    ui.add(Label::new(RichText::new(&f.step).size(12.5).color(if f.failed { theme::warn() } else { theme::muted() })).wrap());
                });
            });
        }
        ui.add_space(16.0);
        // Celui qui arrive est déjà montré plus haut.
        let coming = |id: &str| pairing.found.iter().any(|f| f.device == id && !f.done);
        let mine: Vec<HaDevice> = self.ha.devices.iter().filter(|d| Protocol::of(&d.id) == Some(p) && !coming(&d.id)).cloned().collect();
        let count = mine.len().to_string();
        widgets::section_title(ui, "Appareils", (!mine.is_empty()).then_some(count.as_str()));
        if mine.is_empty() {
            let none = match p {
                Protocol::Mqtt => "Aucun pour l'instant. Un appareil apparaît dès qu'il s'annonce sur ce serveur.",
                Protocol::Matter => "Aucun pour l'instant.",
                _ => "Aucun pour l'instant. Un appareil déjà sur ce réseau apparaît dès qu'il parle.",
            };
            ui.label(RichText::new(none).size(13.0).color(theme::faint()));
            if let Some(r) = v.region() {
                ui.add(Label::new(RichText::new(format!("La clé est réglée sur la région radio « {r} ». Un appareil n'entend que celle du pays où il est vendu : change-la plus bas si ce n'est pas la tienne.")).size(13.0).color(theme::faint())).wrap());
            }
        }
        for d in &mine {
            let state = if d.online { d.summary.as_str() } else { "Hors ligne" };
            let detail = match (&d.room, d.hidden) {
                (_, true) => format!("{state}, retiré de l'accueil"),
                (Some(r), _) => format!("{state}, {r}"),
                (None, _) => state.to_string(),
            };
            if line(ui, &d.name, &detail, "Ouvrir", true) {
                open = Some(d.id.clone());
            }
        }
        ui.add_space(16.0);
        widgets::section_title(ui, if p == Protocol::Mqtt { "Serveur MQTT" } else { "Réseau" }, None);
        for i in &v.info {
            ui.horizontal(|ui| {
                ui.set_min_height(26.0);
                ui.label(RichText::new(&i.label).size(14.0).color(theme::muted()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if i.label == REGION && !v.regions.is_empty() {
                        self.net_region(ui, v, &i.text);
                    } else {
                        ui.add(Label::new(RichText::new(&i.text).size(14.0)).truncate());
                    }
                });
            });
        }
        if p == Protocol::Mqtt && v.port.is_empty() {
            self.net_access(ui, n);
        }
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            if p == Protocol::Mqtt && ui.button("Changer de serveur").clicked() {
                (n.moving, n.asked) = (true, false);
            }
            if p.needs_stick() && ui.button("Changer de clé").clicked() {
                (n.moving, n.asked, n.ports) = (true, false, None);
            }
            if p.needs_stick() && ui.button(RichText::new("Repartir d'un réseau neuf…").color(theme::crit())).clicked() {
                self.ha.ask = Some(Ask {
                    what: Do::Net(p, NetDo::Reset),
                    title: "Repartir d'un réseau neuf ?".into(),
                    text: format!("Le réseau {} de la clé est remplacé. Tous ses appareils sont oubliés, avec leurs réglages et leurs programmes : il faudra réinitialiser et ajouter chacun d'eux.", p.name()),
                    go: "Repartir de zéro",
                    danger: true,
                });
            }
            if ui.button(RichText::new("Retirer…").color(theme::crit())).clicked() {
                self.net_ask_remove(v);
            }
        });
        open
    }

    /// Région radio de la clé, à choisir.
    fn net_region(&mut self, ui: &mut Ui, v: &NativeView, now: &str) {
        let mut picked = None;
        egui::ComboBox::from_id_salt("net-region").width(220.0).height(420.0).selected_text(now).show_ui(ui, |ui| {
            for r in &v.regions {
                if ui.selectable_label(r == now, r).clicked() && r != now {
                    picked = Some(r.clone());
                }
            }
        });
        let Some(r) = picked else { return };
        let stay = if v.devices > 0 { " Les appareils déjà ajoutés ne répondront plus s'ils ont été vendus pour une autre région." } else { "" };
        self.ha.ask = Some(Ask {
            title: format!("Régler la clé sur « {r} » ?"),
            text: format!("Prends la région de ton pays : émettre sur les fréquences d'une autre y est interdit. La clé redémarre, puis le réseau revient avec ses appareils.{stay}"),
            what: Do::Net(v.protocol, NetDo::Region(r)),
            go: "Changer",
            danger: v.devices > 0,
        });
    }

    /// Question posée par le protocole pendant un ajout (code écrit sur l'appareil…).
    fn net_question(&mut self, ui: &mut Ui, n: &mut NetUi, pairing: &Pairing) {
        let Some(q) = &pairing.ask else { return };
        ui.add_space(8.0);
        ui.add(Label::new(RichText::new(&q.text).strong()).wrap());
        ui.add_space(4.0);
        let mut answer = None;
        ui.horizontal(|ui| {
            if q.kind == "yes" {
                if ui.add(widgets::primary_button("Oui", theme::accent()).min_size(vec2(70.0, 34.0))).clicked() {
                    answer = Some("oui".to_string());
                }
                if ui.add(egui::Button::new("Non").min_size(vec2(70.0, 34.0))).clicked() {
                    answer = Some("non".to_string());
                }
                return;
            }
            ui.add(egui::TextEdit::singleline(&mut n.answer).hint_text(&q.hint).desired_width(ui.available_width() - 90.0).margin(Margin::symmetric(10, 7)));
            if ui.add_enabled(!n.answer.trim().is_empty(), widgets::primary_button("Valider", theme::accent()).min_size(vec2(78.0, 34.0))).clicked() {
                answer = Some(std::mem::take(&mut n.answer));
            }
        });
        if let Some(a) = answer {
            self.net_do(n.protocol, NetDo::Answer(a));
        }
    }

    fn net_ask_remove(&mut self, v: &NativeView) {
        let p = v.protocol;
        let gone = match v.devices {
            0 => "Aucun appareil n'en dépend.".to_string(),
            1 => "Son appareil quitte HomeSmart, avec ses réglages et ses programmes.".to_string(),
            n => format!("Ses {n} appareils quittent HomeSmart, avec leurs réglages et leurs programmes."),
        };
        let stays = match p {
            _ if p.needs_stick() => " Le réseau, lui, reste sur la clé : si tu la remets, ses appareils reviennent sans être ajoutés de nouveau.",
            Protocol::Matter if v.devices > 0 => " Ils continuent de marcher avec leurs autres applications.",
            Protocol::Mqtt if v.port.is_empty() => " Le serveur MQTT s'arrête et son mot de passe est oublié : si tu le remets, il faudra donner le nouveau à tes appareils.",
            _ => "",
        };
        self.ha.ask = Some(Ask { what: Do::Net(p, NetDo::Remove), title: format!("Retirer {} ?", if p.needs_stick() { format!("le réseau {}", p.name()) } else { p.name().into() }), text: format!("{gone}{stays}"), go: "Retirer", danger: true });
    }

    /// Demande confirmation avant d'oublier un appareil d'un réseau natif.
    pub(super) fn net_ask_forget(&mut self, id: &str, name: &str, force: bool) {
        let p = Protocol::of(id);
        let by_hand = p.is_some_and(Protocol::leaves_by_hand);
        let text = match force {
            _ if p == Some(Protocol::Mqtt) => "Il quitte HomeSmart, avec ses réglages et ses programmes. S'il s'annonce toujours, il reviendra à la prochaine recherche d'appareils.",
            false if p == Some(Protocol::Matter) => "Il quitte HomeSmart, avec ses réglages et ses programmes ; ceux d'un pont partent avec lui. Il continue de marcher avec ses autres applications. Pour le remettre, il faudra un nouveau code de partage.",
            true if p == Some(Protocol::Matter) => "Il n'a pas répondu. HomeSmart peut l'oublier sans lui ; il gardera seulement une place prise pour HomeSmart jusqu'à sa réinitialisation.",
            false if by_hand => "Confirme, puis appuie une fois sur le bouton de l'appareil, ou trois fois vite, dans les 40 secondes. Il quitte le réseau, avec ses réglages et ses programmes.",
            true if by_hand => "Personne n'a appuyé sur son bouton. S'il est cassé ou perdu, HomeSmart peut l'oublier sans lui.",
            false => "Il quitte le réseau, avec ses réglages et ses programmes. Pour le remettre, il faudra l'ajouter de nouveau.",
            true => "Il n'a pas répondu : il se croira encore sur le réseau, et pourra réapparaître tant qu'il n'est pas réinitialisé.",
        };
        self.ha.ask = Some(Ask {
            what: Do::Forget { id: id.into(), force },
            title: if force { format!("Oublier « {name} » quand même ?") } else { format!("Retirer « {name} » ?") },
            text: text.into(),
            go: if force { "Oublier" } else { "Retirer" },
            danger: true,
        });
    }

    /// Page « Réseau » du panneau d'un appareil natif.
    pub(super) fn net_device_page(&mut self, ui: &mut Ui, d: &HaDevice, p: Protocol) {
        for (k, v) in [("Réseau", d.integration.as_str()), ("Fabricant", &d.maker), ("Modèle", &d.model), ("Version", &d.version), ("Identifiant", d.id.trim_start_matches(p.prefix()))] {
            if !v.is_empty() {
                super::ha_ui::measure(ui, k, v, false);
            }
        }
        ui.add_space(14.0);
        if widgets::nav_row(ui, &format!("Ouvrir le réseau {}", p.name()), "").clicked() {
            self.selected = None;
            self.open_network(p);
        }
        let bridge = Protocol::bridge_of(&d.id).map(str::to_string);
        if let Some(b) = &bridge {
            let name = self.ha.device(b).map_or("son pont", |b| b.name.as_str()).to_string();
            if widgets::nav_row(ui, &format!("Relié par {name}"), "").clicked() {
                self.select(b);
            }
        }
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new("Relire son état").min_size(vec2(0.0, 34.0))).clicked() {
                self.ha_do(Do::Refresh { id: d.id.clone() }, false);
            }
            // Un appareil relié ne part qu'avec son pont, ou depuis l'application de ce pont.
            if bridge.is_none() && ui.add(egui::Button::new(RichText::new("Retirer du réseau…").color(theme::crit())).min_size(vec2(0.0, 34.0))).clicked() {
                self.net_ask_forget(&d.id, &d.name, false);
            }
        });
    }

    /// Captures automatiques : « +zigbee », « +zigbee!ajout », « +zigbee!cle ».
    pub(super) fn net_shot(&mut self, sel: &str) -> bool {
        let Some((id, what)) = sel.strip_prefix('+').map(|s| s.split_once('!').unwrap_or((s, ""))) else { return false };
        let Some(p) = Protocol::ALL.into_iter().find(|p| p.id() == id) else { return false };
        self.open_network(p);
        match what {
            "ajout" => self.net_do(p, NetDo::Pair { secs: pair_secs(p), code: if p.needs_code() { homesmart::native::DEMO_CODE.into() } else { String::new() } }),
            "cle" => self.ha.net.iter_mut().for_each(|n| n.moving = true),
            _ => {}
        }
        true
    }
}
