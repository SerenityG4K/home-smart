//! Intégrations Home Assistant : tuile de chaque appareil sur la page Maison, et son panneau de
//! contrôle (commandes, réglages, mesures, actions, éléments affichés, intégration). La fenêtre
//! d'ajout et les formulaires sont dans `ha_add`.
//!
//! L'hôte ramène tous les types d'appareils à quelques commandes (`HaControl`) : rien ici ne dépend
//! d'une marque. Le serveur demande lui-même confirmation quand il le faut : la commande part, il
//! répond par une question, elle repart confirmée.

use super::ha_add::{self, HaAdd, HaFormUi};
use super::icons::{self, Icon};
use super::native_ui::{NetDo, NetUi};
use super::{fx, one_line, panel, theme, widgets, App, Toast, View, TILE_H};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, Id, Label, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui};
use homesmart::ha::{self, HaAction, HaControl, HaDevice, HaEntity, HaEntry, HaForm, HaIntegration, HaOpen, HaOption, HaPrefs, HaState, HaView};
use homesmart::hub::{Level, Source};
use homesmart::kinds::fr;
use homesmart::native::{port::PortInfo, NativeView, Protocol};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Une commande : appareil, entité, clé.
type Key = (String, String, String);

/// Durée pendant laquelle une valeur envoyée s'affiche avant la réponse de l'appareil.
const OVERLAY_TTL: Duration = Duration::from_secs(5);

/// Page du panneau d'un appareil.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Page {
    #[default]
    Main,
    Settings,
    Measures,
    Actions,
    /// Choix des éléments affichés.
    Shown,
    Programs,
    /// Nom, pièce et protections.
    Options,
    Integration,
}

/// Ce qu'on envoie au serveur, et qu'il peut demander de confirmer.
#[derive(Clone, Debug)]
pub(super) enum Do {
    Set { id: String, entity: String, key: String, value: Value },
    Power { id: String, on: bool },
    Run { id: String, service: String, data: Map<String, Value> },
    Refresh { id: String },
    Show { id: String, entity: String, on: bool },
    ReloadEntry { entry: String },
    RemoveEntry { entry: String },
    Install,
    Restart,
    RemoveModule,
    CheckUpdate,
    /// Installe cette version ; `force` : même si des intégrations ne marchent plus.
    Update { version: String, force: bool },
    /// Revient à la version d'avant la dernière mise à jour.
    Rollback,
    /// Un réseau natif (Zigbee…).
    Net(Protocol, NetDo),
    /// Retire un appareil de son réseau natif.
    Forget { id: String, force: bool },
}

impl Do {
    fn device(&self) -> Option<&str> {
        match self {
            Do::Set { id, .. } | Do::Power { id, .. } | Do::Run { id, .. } | Do::Refresh { id } | Do::Show { id, .. } | Do::Forget { id, .. } => Some(id),
            _ => None,
        }
    }
}

/// Réponse d'une tâche lancée en arrière-plan.
pub(super) enum News {
    Ask(Do, String),
    Done(Do),
    Failed(Do),
    /// Formulaire demandé sous ce numéro.
    Form(u64, Result<HaForm, String>),
    Catalog(Result<Vec<HaIntegration>, String>),
    Actions(String, Result<Vec<HaAction>, String>),
    Answer(String, Option<String>),
    /// Clés branchées au serveur.
    Ports(Result<Vec<PortInfo>, String>),
    /// De quoi connecter un appareil au serveur MQTT de HomeSmart.
    Access(Result<homesmart::native::Access, String>),
}

/// Question à poser avant d'envoyer.
pub(super) struct Ask {
    pub(super) what: Do,
    pub(super) title: String,
    pub(super) text: String,
    pub(super) go: &'static str,
    pub(super) danger: bool,
}

/// Action dont on remplit les champs.
struct RunUi {
    action: HaAction,
    draft: Map<String, Value>,
    texts: HashMap<String, String>,
    answer: Option<Option<String>>,
    sending: bool,
    error: Option<String>,
}

struct PrefsUi {
    id: String,
    name: String,
    room: String,
}

#[derive(Default)]
pub struct HaUi {
    /// Relus à chaque image.
    pub(super) view: HaView,
    pub(super) devices: Vec<HaDevice>,
    /// Réseaux natifs, et leur fenêtre.
    pub(super) nets: Vec<NativeView>,
    pub(super) net: Option<NetUi>,
    /// Fenêtre des intégrations, et formulaire ouvert.
    pub(super) add: Option<HaAdd>,
    pub(super) form: Option<HaFormUi>,
    pub(super) seq: u64,
    pub(super) catalog: Option<Result<Vec<HaIntegration>, String>>,
    pub(super) page: Page,
    pub(super) ask: Option<Ask>,
    overlay: HashMap<Key, (Value, Instant)>,
    texts: HashMap<Key, String>,
    actions: Option<(String, Option<Result<Vec<HaAction>, String>>)>,
    run: Option<RunUi>,
    prefs: Option<PrefsUi>,
    inbox: Arc<Mutex<Vec<News>>>,
}

impl HaUi {
    /// Un autre appareil est ouvert : son panneau repart de sa page principale.
    pub(super) fn reset(&mut self) {
        self.page = Page::Main;
        (self.actions, self.run, self.prefs) = (None, None, None);
        self.texts.clear();
    }

    pub(super) fn device(&self, id: &str) -> Option<&HaDevice> {
        self.devices.iter().find(|d| d.id == id)
    }

    pub(super) fn entry(&self, id: &str) -> Option<&HaEntry> {
        self.view.entries.iter().find(|e| e.id == id)
    }
}

/// Icône d'un appareil, d'après son entité principale.
pub(super) fn icon_of(d: &HaDevice) -> Icon {
    let class = d.main_entity().map(|e| e.class.as_str()).unwrap_or_default();
    match (d.kind.as_str(), class) {
        ("light", _) => Icon::Bulb,
        ("switch" | "plug", _) => Icon::Plug,
        ("climate" | "water_heater" | "weather", _) | ("sensor", "temperature" | "humidity") => Icon::Thermo,
        ("cover" | "valve", _) => Icon::Blinds,
        ("media_player", "tv") | ("remote", _) => Icon::Screen,
        ("media_player", _) => Icon::Speaker,
        ("lock", _) => Icon::Lock,
        ("fan" | "humidifier", _) => Icon::Fan,
        ("vacuum" | "lawn_mower", _) => Icon::Vacuum,
        ("camera" | "image", _) => Icon::Camera,
        ("alarm_control_panel" | "siren", _) => Icon::Shield,
        ("device_tracker", _) => Icon::Phone,
        ("button" | "scene", _) => Icon::Play,
        ("sensor", "power" | "energy" | "voltage" | "current") => Icon::Bolt,
        _ => Icon::Dial,
    }
}

/// Commande d'un clic sur la tuile ; `None` : le clic ouvre le panneau (volet, serrure, capteur…).
fn tap(d: &HaDevice) -> Option<Do> {
    if !d.online {
        return None;
    }
    let id = d.id.clone();
    let e = d.main_entity()?;
    if d.switch().is_none() && d.kind == "media_player" {
        let key = ["pause", "play"].into_iter().find(|k| e.control(k).is_some())?;
        return Some(Do::Set { id, entity: e.id.clone(), key: key.into(), value: Value::Null });
    }
    if matches!(d.kind.as_str(), "cover" | "valve" | "lock") {
        return None;
    }
    let on = d.on != Some(true);
    d.power_control(on).map(|_| Do::Power { id, on })
}

/// Choix d'une option : contrôle segmenté s'il tient sur la largeur, liste (avec recherche quand
/// elle est longue) sinon.
pub(super) fn pick(ui: &mut Ui, id: Id, list: &[HaOption], current: &Value, enabled: bool) -> Option<Value> {
    let selected = list.iter().position(|o| ha::same(&o.v, current));
    let labels: Vec<&str> = list.iter().map(|o| o.l.as_str()).collect();
    let width = |l: &str| (ui.painter().layout_no_wrap(l.to_string(), theme::bold(13.5), theme::text()).size().x + 28.0).max(56.0);
    if list.len() <= 4 && labels.iter().map(|l| width(l)).sum::<f32>() + 6.0 <= ui.available_width() {
        let mut out = None;
        ui.add_enabled_ui(enabled, |ui| {
            out = widgets::segmented(ui, &labels, selected, theme::accent()).filter(|i| Some(*i) != selected).map(|i| list[i].v.clone());
        });
        return out;
    }
    let mut out = None;
    let shown = selected.map(|i| list[i].l.clone()).unwrap_or_else(|| if current.is_null() { "Choisir…".into() } else { ha::shown(current) });
    ui.add_enabled_ui(enabled, |ui| {
        let w = ui.available_width().min(320.0);
        egui::ComboBox::from_id_salt(id).selected_text(shown).width(w).height(280.0).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show_ui(ui, |ui| {
            ui.set_min_width(w - 16.0);
            let mut query = String::new();
            if list.len() > 15 {
                let qid = id.with("chercher");
                query = ui.data(|d| d.get_temp::<String>(qid)).unwrap_or_default();
                let r = ui.add(egui::TextEdit::singleline(&mut query).hint_text("Chercher").desired_width(w - 24.0));
                if !ui.memory(|m| m.focused().is_some()) {
                    r.request_focus();
                }
                ui.data_mut(|d| d.insert_temp(qid, query.clone()));
                ui.add_space(4.0);
            }
            let query = query.trim().to_lowercase();
            for (i, o) in list.iter().enumerate().filter(|(_, o)| query.is_empty() || o.l.to_lowercase().contains(&query)) {
                if ui.selectable_label(selected == Some(i), &o.l).clicked() {
                    out = Some(o.v.clone()).filter(|_| selected != Some(i));
                    ui.close();
                }
            }
        });
    });
    out
}

/// Nombre de décimales d'un pas de réglage.
fn decimals(step: f64) -> usize {
    match step.abs() {
        s if s == 0.0 || s.fract() == 0.0 => 0,
        s if (s * 10.0).fract().abs() < 1e-6 => 1,
        _ => 2,
    }
}

pub(super) fn parse_number(s: &str) -> Option<f64> {
    let s: String = s.chars().filter(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-')).collect();
    s.replace(',', ".").parse().ok()
}

/// Surface de couleur : la teinte en largeur, du vif (en haut) au blanc (en bas). Renvoie la couleur
/// choisie, et si le geste est fini.
fn colour_pad(ui: &mut Ui, hs: Option<[f32; 2]>, enabled: bool) -> Option<([f32; 2], bool)> {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 130.0), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let p = ui.painter();
    let mut mesh = egui::Mesh::default();
    let steps = 48;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = egui::lerp(rect.x_range(), t);
        let vivid: Color32 = egui::ecolor::Hsva::new(t, 1.0, 1.0, 1.0).into();
        mesh.colored_vertex(pos2(x, rect.top()), vivid);
        mesh.colored_vertex(pos2(x, rect.bottom()), Color32::WHITE);
        if i > 0 {
            let n = (i * 2) as u32;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n - 1, n + 1, n);
        }
    }
    p.add(egui::Shape::mesh(mesh));
    // Coins arrondis : un liseré de la couleur du panneau recouvre les angles.
    for k in 0..6 {
        p.rect_stroke(rect.expand(k as f32), CornerRadius::same(14 + k), Stroke::new(1.5, theme::surface()), StrokeKind::Outside);
    }
    let mut out = None;
    let mut at = hs;
    if let Some(pos) = resp.interact_pointer_pos() {
        let h = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * 360.0;
        let s = (1.0 - (pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0) * 100.0;
        at = Some([h, s]);
        out = Some(([h, s], resp.drag_stopped() || resp.clicked()));
    }
    if let Some([h, s]) = at {
        let c = pos2(rect.left() + h / 360.0 * rect.width(), rect.bottom() - s / 100.0 * rect.height());
        let c = pos2(c.x.clamp(rect.left() + 12.0, rect.right() - 12.0), c.y.clamp(rect.top() + 12.0, rect.bottom() - 12.0));
        p.circle_filled(c, 11.0, egui::ecolor::Hsva::new(h / 360.0, s / 100.0, 1.0, 1.0));
        p.circle_stroke(c, 11.0, Stroke::new(3.0, Color32::WHITE));
        p.circle_stroke(c, 12.5, Stroke::new(1.0, Color32::from_black_alpha(90)));
    }
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
    }
    out
}

/// Ligne « libellé, valeur » d'une mesure.
pub(super) fn measure(ui: &mut Ui, label: &str, text: &str, faded: bool) -> egui::Response {
    let r = ui.horizontal(|ui| {
        ui.set_min_height(28.0);
        ui.label(RichText::new(label).size(14.0).color(theme::muted()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(Label::new(RichText::new(text).size(14.0).color(if faded { theme::faint() } else { theme::text() })).truncate());
        });
    });
    r.response
}

/// Encadré coloré : un problème, et ce qu'on peut faire.
pub(super) fn callout(ui: &mut Ui, color: Color32, title: &str, text: &str, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(theme::alpha(color, 0.12)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong().color(color));
        if !text.is_empty() {
            ui.label(RichText::new(text).size(12.5).color(theme::muted()));
        }
        add(ui);
    });
    ui.add_space(12.0);
}

/// Icône d'une commande de lecture.
fn transport(key: &str) -> Option<(Icon, bool)> {
    Some(match key {
        "previous" => (Icon::Prev, false),
        "play" => (Icon::Play, true),
        "pause" => (Icon::Pause, true),
        "stop" => (Icon::Stop, false),
        "next" => (Icon::Next, false),
        _ => return None,
    })
}

impl App {
    // ---- Échanges avec le serveur ----------------------------------------------------------

    /// Relit le module et ses appareils, et traite les réponses arrivées.
    pub(super) fn ha_tick(&mut self) {
        let view = self.hub.ha().unwrap_or_default();
        if view.version != self.ha.view.version {
            // Une autre version a un autre catalogue.
            self.ha.catalog = None;
            if let Some(a) = &mut self.ha.add {
                a.asked = false;
            }
        }
        self.ha.view = view;
        self.ha.devices = self.hub.ha_devices();
        self.ha.nets = self.hub.native();
        let devices = &self.ha.devices;
        self.ha.overlay.retain(|(id, entity, key), (v, at)| {
            let now = devices.iter().find(|d| d.id == *id).and_then(|d| d.entities.iter().find(|e| e.id == *entity)).and_then(|e| e.control(key));
            at.elapsed() < OVERLAY_TTL && now.is_some_and(|c| !ha::same(&c.value, v))
        });
        if !self.ha.overlay.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }
        let news = std::mem::take(&mut *self.ha.inbox.lock().unwrap());
        for n in news {
            match n {
                News::Ask(what, question) => {
                    self.ha_forget(&what);
                    let text = "Tu as demandé à HomeSmart de confirmer pour cet appareil. Vérifie que ça ne présente pas de risque.";
                    let go = match &what {
                        Do::Power { on: false, .. } => "Éteindre",
                        Do::Power { .. } => "Allumer",
                        _ => "Continuer",
                    };
                    self.ha.ask = Some(Ask { what, title: question, text: text.into(), go, danger: false });
                }
                News::Failed(what) => {
                    self.ha_forget(&what);
                    if let (Do::Run { .. }, Some(r)) = (&what, &mut self.ha.run) {
                        r.sending = false;
                    }
                    // Il n'a pas confirmé son départ : proposer de l'oublier quand même.
                    if let Do::Forget { id, force: false } = &what {
                        let name = self.ha.device(id).map(|d| d.name.clone());
                        if let Some(name) = name {
                            self.net_ask_forget(id, &name, true);
                        }
                    }
                }
                News::Done(what) => match what {
                    Do::RemoveEntry { .. } => {
                        self.toast("Intégration retirée", false);
                        self.selected = None;
                    }
                    Do::RemoveModule => self.toast("Module des intégrations retiré", false),
                    Do::Forget { .. } => {
                        self.toast("Appareil retiré du réseau", false);
                        self.selected = None;
                    }
                    Do::Net(p, NetDo::Remove) => {
                        self.toast(format!("{} retiré", p.name()), false);
                        self.ha.net = None;
                    }
                    Do::Net(p, NetDo::Reset) => self.toast(format!("Réseau {} neuf : ajoute tes appareils", p.name()), false),
                    Do::Net(_, NetDo::Region(r)) => self.toast(format!("Région radio : {r}"), false),
                    Do::ReloadEntry { .. } => self.toast("Intégration relancée", false),
                    _ => {}
                },
                News::Form(seq, r) => self.ha_form_arrived(seq, r),
                News::Catalog(r) => self.ha.catalog = Some(r),
                News::Ports(r) => {
                    if let Some(n) = &mut self.ha.net {
                        n.ports_arrived(r);
                    }
                }
                News::Access(r) => {
                    if let Some(n) = &mut self.ha.net {
                        n.access_arrived(r);
                    }
                }
                News::Actions(id, r) => {
                    if let Some((_, slot)) = self.ha.actions.as_mut().filter(|(of, _)| *of == id) {
                        *slot = Some(r);
                    }
                }
                News::Answer(service, answer) => {
                    if let Some(r) = self.ha.run.as_mut().filter(|r| r.action.service == service) {
                        (r.sending, r.answer) = (false, Some(answer));
                    }
                }
            }
        }
    }

    /// Une commande qui n'est pas partie ne reste pas affichée.
    fn ha_forget(&mut self, what: &Do) {
        if let Do::Set { id, entity, key, .. } = what {
            self.ha.overlay.remove(&(id.clone(), entity.clone(), key.clone()));
        }
    }

    /// Lance une tâche dont la réponse revient dans la boîte.
    pub(super) fn ha_task(&self, work: impl std::future::Future<Output = News> + Send + 'static) {
        let (inbox, ctx) = (self.ha.inbox.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let n = work.await;
            inbox.lock().unwrap().push(n);
            ctx.request_repaint();
        });
    }

    /// Envoie une commande (origine : toi) ; un échec s'affiche en notification.
    pub(super) fn ha_do(&mut self, what: Do, confirmed: bool) {
        if let Do::Set { id, entity, key, value } = &what {
            if !value.is_null() {
                self.ha.overlay.insert((id.clone(), entity.clone(), key.clone()), (value.clone(), Instant::now()));
            }
        }
        let name = what.device().and_then(|id| self.ha.device(id)).map(|d| d.name.clone()).unwrap_or_else(|| match &what {
            Do::Net(p, _) => p.name().into(),
            _ => "Intégrations".into(),
        });
        let (hub, toasts, inbox) = (self.hub.clone(), self.toasts.clone(), self.ha.inbox.clone());
        self.ha_task(async move {
            let r = match &what {
                Do::Set { id, entity, key, value } => hub.ha_set(id, entity, key, value, confirmed).await,
                Do::Power { id, on } => hub.ha_power(id, *on, confirmed).await,
                Do::Run { id, service, data } => hub.ha_run(id, service, data, confirmed).await.map(|r| {
                    if r.ask.is_none() {
                        inbox.lock().unwrap().push(News::Answer(service.clone(), r.answer));
                    }
                    r.ask
                }),
                Do::Refresh { id } => hub.ha_refresh(id).await.map(|_| None),
                Do::Show { id, entity, on } => hub.ha_show(id, entity, *on).await.map(|_| None),
                Do::ReloadEntry { entry } => hub.ha_reload_entry(entry).await.map(|_| None),
                Do::RemoveEntry { entry } => hub.ha_remove_entry(entry).await.map(|_| None),
                Do::Install => hub.ha_install().await.map(|_| None),
                Do::Restart => hub.ha_restart().await.map(|_| None),
                Do::RemoveModule => hub.ha_remove_module().await.map(|_| None),
                Do::CheckUpdate => hub.ha_check_update().await.map(|_| None),
                Do::Update { version, force } => hub.ha_update(version, *force).await.map(|_| None),
                Do::Rollback => hub.ha_rollback().await.map(|_| None),
                Do::Forget { id, force } => hub.native_forget(id, *force).await.map(|_| None),
                Do::Net(p, what) => match what {
                    NetDo::Start(setup) => hub.native_start(*p, setup).await,
                    NetDo::Remove => hub.native_remove(*p).await,
                    NetDo::Pair { secs, code } => hub.native_pair(*p, *secs, code).await,
                    NetDo::Free => hub.native_free(*p, 60).await,
                    NetDo::Answer(text) => hub.native_answer(*p, text).await,
                    NetDo::Region(r) => hub.native_region(*p, r).await,
                    NetDo::Reset => hub.native_reset(*p).await,
                }
                .map(|_| None),
            };
            match r {
                Ok(None) => News::Done(what),
                Ok(Some(q)) => News::Ask(what, q),
                Err(e) => {
                    toasts.lock().unwrap().push(Toast { text: format!("{name} : {e:#}"), error: true, at: Instant::now() });
                    News::Failed(what)
                }
            }
        });
    }

    fn ha_set(&mut self, d: &HaDevice, e: &HaEntity, c: &HaControl, value: Value) {
        self.ha_do(Do::Set { id: d.id.clone(), entity: e.id.clone(), key: c.key.clone(), value }, false);
    }

    /// Valeur affichée : celle qu'on vient d'envoyer, sinon celle de l'appareil.
    fn ha_value(&self, d: &HaDevice, e: &HaEntity, c: &HaControl) -> Value {
        self.ha.overlay.get(&(d.id.clone(), e.id.clone(), c.key.clone())).map(|(v, _)| v.clone()).unwrap_or_else(|| c.value.clone())
    }

    /// Demande confirmation avant de retirer une intégration et ses appareils.
    pub(super) fn ha_ask_remove(&mut self, entry: &HaEntry) {
        let n = self.ha.devices.iter().filter(|d| d.entry == entry.id).count();
        let what = match n {
            0 => "Aucun appareil n'en dépend.".to_string(),
            1 => "Son appareil quitte l'accueil.".to_string(),
            n => format!("Ses {n} appareils quittent l'accueil."),
        };
        self.ha.ask = Some(Ask {
            what: Do::RemoveEntry { entry: entry.id.clone() },
            title: format!("Retirer « {} » ?", entry.title),
            text: format!("{what} HomeSmart oublie aussi son accès ({}) ; les programmes qui l'utilisent ne marcheront plus.", entry.integration),
            go: "Retirer",
            danger: true,
        });
    }

    pub(super) fn ha_ask_remove_module(&mut self) {
        let n = self.ha.view.entries.len();
        let gone = match n {
            0 => "Aucune intégration n'est ajoutée.".to_string(),
            1 => "Ton intégration et ses appareils sont oubliés, avec son accès.".to_string(),
            n => format!("Tes {n} intégrations et leurs appareils sont oubliés, avec leurs accès."),
        };
        self.ha.ask = Some(Ask {
            what: Do::RemoveModule,
            title: "Retirer le module des intégrations ?".into(),
            text: format!("{gone} L'espace disque est libéré. Le reste de HomeSmart ne change pas."),
            go: "Retirer",
            danger: true,
        });
    }

    pub(super) fn ha_ask_rollback(&mut self, version: &str) {
        let since = self.ha.view.update.since.as_deref().map(ha::when).unwrap_or_default();
        self.ha.ask = Some(Ask {
            what: Do::Rollback,
            title: format!("Revenir à la version {version} ?"),
            text: format!("Tes intégrations redeviennent comme elles étaient le {since}. Celles ajoutées ou changées depuis seront à refaire."),
            go: "Revenir",
            danger: true,
        });
    }

    /// Question posée par le serveur, ou avant de retirer quelque chose.
    pub(super) fn ha_ask_dialog(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.ha.ask.take() else { return };
        let (mut go, mut cancel) = (false, false);
        let color = if ask.danger { theme::crit() } else { theme::accent() };
        let frame = egui::Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(20)).inner_margin(Margin::same(24));
        let modal = egui::Modal::new(Id::unique("ha-ask")).backdrop_color(theme::scrim()).frame(frame).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(&ask.title).font(theme::bold(19.0)));
            ui.add_space(6.0);
            ui.label(RichText::new(&ask.text).color(theme::muted()));
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                go = ui.add(widgets::primary_button(ask.go, color).min_size(vec2(0.0, 36.0))).clicked();
                cancel = ui.add(egui::Button::new("Annuler").min_size(vec2(0.0, 36.0))).clicked();
            });
        });
        if go {
            self.ha_do(ask.what, true);
        } else if cancel || modal.should_close() {
            if let Some(id) = ask.what.device() {
                self.hub.log(Level::Info, Source::User, id, format!("Annulé : {}", ask.title.trim_end_matches(" ?")));
            }
            if let Some(r) = &mut self.ha.run {
                r.sending = false;
            }
        } else {
            self.ha.ask = Some(ask);
        }
    }

    // ---- Page Maison -----------------------------------------------------------------------

    /// Une ligne au-dessus des tuiles quand le module ou une intégration a besoin de toi.
    pub(super) fn ha_banner(&mut self, ui: &mut Ui) {
        let view = &self.ha.view;
        let net = self.ha.nets.iter().find(|v| v.state == HaState::Failed);
        let (color, text, button) = match view.state {
            _ if net.is_some() => {
                let v = net.expect("vu juste avant");
                (theme::warn(), format!("Le réseau {} ne marche pas : {}", v.protocol.name(), v.error.clone().unwrap_or_default()), "Voir")
            }
            HaState::Installing => (theme::accent(), format!("Installation du module des intégrations : {}", view.step.clone().unwrap_or_else(|| "en cours".into())), "Voir"),
            HaState::Failed => (theme::warn(), "Le module des intégrations ne marche pas : ses appareils ne répondent plus.".to_string(), "Voir"),
            _ => match view.entries.iter().find(|e| !e.problem.is_empty() || e.reauth.is_some()) {
                Some(e) if e.reauth.is_some() => (theme::warn(), format!("« {} » demande à être reconnectée.", e.title), "Reconnecter"),
                Some(e) => (theme::warn(), format!("« {} » ne marche pas : {}", e.title, e.problem), "Voir"),
                None => return,
            },
        };
        let net = net.map(|v| v.protocol);
        let reauth = view.entries.iter().find(|e| e.reauth.is_some()).map(|e| e.id.clone()).filter(|_| button == "Reconnecter");
        ui.add_space(12.0);
        let mut clicked = false;
        egui::Frame::new().fill(theme::alpha(color, 0.12)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(14, 9)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Puzzle, color);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    clicked = ui.button(button).clicked();
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(RichText::new(text).size(14.0)).truncate());
                    });
                });
            });
        });
        if clicked {
            match reauth {
                _ if net.is_some() => self.ha.net = net.map(NetUi::new),
                Some(entry) => self.ha_open_form(HaOpen::Reauth { entry }),
                None => self.ha.add = Some(HaAdd::default()),
            }
        }
    }

    /// Tuile d'un appareil d'intégration : mêmes gestes que les autres. Un volet, une serrure ou un
    /// capteur ouvrent leur panneau.
    pub(super) fn ha_tile(&mut self, ui: &mut Ui, d: &HaDevice, w: f32) {
        let lit = d.online && d.lit();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, TILE_H), Sense::click());
        let id = Id::unique(("ha-tile", &d.id));
        let t = ui.ctx().animate_bool_with_time(id.with("on"), lit, 0.2);
        let h = ui.ctx().animate_bool_with_time(id.with("h"), resp.hovered(), 0.12);
        let selected = self.selected.as_deref() == Some(d.id.as_str());
        let p = ui.painter();
        if d.online {
            if t > 0.01 {
                fx::shadow(p, rect, 22, -0.2 + 0.4 * h);
            }
            p.rect_filled(rect, CornerRadius::same(22), theme::mix(theme::tile_hover(h), theme::tile_on(), t));
        } else {
            p.rect_stroke(rect, CornerRadius::same(22), Stroke::new(1.5, theme::line()), StrokeKind::Inside);
        }
        if selected {
            p.rect_stroke(rect.expand(3.0), CornerRadius::same(25), Stroke::new(2.5, theme::accent()), StrokeKind::Outside);
        }
        let disc = Rect::from_min_size(rect.min + vec2(16.0, 16.0), vec2(42.0, 42.0));
        let disc_off = if theme::is_light() { Color32::from_rgb(0xd0, 0xd7, 0xdf) } else { theme::raised() };
        let faded = if d.online { 1.0 } else { 0.5 };
        p.circle_filled(disc.center(), 21.0, theme::alpha(theme::mix(disc_off, theme::sun(), t), faded));
        icons::paint(p, disc.shrink(10.5), icon_of(d), theme::alpha(theme::mix(theme::muted(), theme::ink_on(theme::sun()), t), faded));
        let ink = theme::mix(theme::text(), theme::tile_ink(), t);
        let ink2 = theme::mix(theme::muted(), theme::tile_ink_2(), t);
        let state = if d.online { d.summary.as_str() } else { "Hors ligne" };
        let state_color = if d.online { ink2 } else { theme::off() };
        let name = one_line(p, &d.name, theme::bold(15.0), theme::alpha(ink, faded), w - 32.0);
        let st = one_line(p, state, egui::FontId::proportional(13.0), state_color, w - 32.0);
        p.galley(pos2(rect.left() + 16.0, rect.bottom() - 16.0 - st.size().y - 2.0 - name.size().y), name, ink);
        p.galley(pos2(rect.left() + 16.0, rect.bottom() - 16.0 - st.size().y), st, state_color);
        let dots = super::tile_dots(p, rect, t, if selected { 1.0 } else { h }, ink, ink2);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let todo = tap(d);
        let on_dots = resp.interact_pointer_pos().is_some_and(|pos| dots.contains(pos));
        if resp.secondary_clicked() || (resp.clicked() && on_dots) {
            self.select(&d.id);
        } else if resp.clicked() {
            match todo.clone() {
                Some(what) => self.ha_do(what, false),
                None => self.select(&d.id),
            }
        }
        let tip = match (&todo, d.kind.as_str()) {
            (None, _) => "Clic : ouvrir ses commandes",
            (Some(_), "media_player") if d.switch().is_none() => "Clic : lecture ou pause · clic droit ou trois points : détails",
            (Some(_), "vacuum" | "lawn_mower") => "Clic : lancer ou arrêter · clic droit ou trois points : détails",
            (Some(_), "scene" | "button") => "Clic : lancer · clic droit ou trois points : détails",
            _ => "Clic : allumer ou éteindre · clic droit ou trois points : détails",
        };
        resp.on_hover_text(tip);
    }

    // ---- Panneau ---------------------------------------------------------------------------

    /// Panneau de contrôle d'un appareil d'intégration, posé à droite comme celui des autres.
    pub(super) fn ha_sheet(&mut self, ctx: &egui::Context) {
        let open = matches!(self.view, View::Devices | View::House) && self.selected.as_deref().is_some_and(ha::is_id);
        let t = ctx.animate_bool_with_time(Id::unique("ha-sheet-open"), open, 0.18);
        if !open {
            return;
        }
        let Some(d) = self.selected.clone().and_then(|id| self.ha.device(&id).cloned()) else { return };
        let screen = ctx.content_rect();
        let width = if screen.width() < 720.0 { screen.width() - 24.0 } else { 440.0 };
        let height = screen.height() - 24.0;
        let area = egui::Modal::default_area(Id::unique("ha-sheet")).anchor(Align2::RIGHT_TOP, vec2(-12.0 + (1.0 - t) * 48.0, 12.0));
        let mut frame = egui::Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(26)).inner_margin(Margin::symmetric(24, 22));
        frame = frame.shadow(egui::epaint::Shadow { offset: [-12, 0], blur: 48, spread: 0, color: Color32::from_black_alpha(if theme::is_light() { 40 } else { 120 }) });
        if !theme::is_light() {
            frame = frame.stroke(Stroke::new(1.0, theme::line()));
        }
        let page = self.ha.page;
        let modal = egui::Modal::new(Id::unique("ha-sheet")).area(area).backdrop_color(theme::scrim()).frame(frame).show(ctx, |ui| {
            ui.set_opacity(0.4 + 0.6 * t);
            ui.set_width(width - 48.0);
            ui.set_max_width(width - 48.0);
            ui.set_height(height - 44.0);
            ScrollArea::vertical().id_salt(("ha-page", page as u8)).auto_shrink([false; 2]).show(ui, |ui| {
                // La barre de défilement ne passe pas sur les valeurs.
                ui.set_max_width(ui.available_width() - 10.0);
                match page {
                    Page::Main => self.ha_main(ui, &d),
                    _ => self.ha_page(ui, &d),
                }
            });
        });
        if modal.should_close() {
            if self.ha.page != Page::Main && !modal.backdrop_response.clicked() {
                self.ha.page = Page::Main;
            } else {
                self.selected = None;
            }
        }
    }

    fn ha_main(&mut self, ui: &mut Ui, d: &HaDevice) {
        let lit = d.online && d.lit();
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
            let t = ui.ctx().animate_bool_with_time(Id::unique(("ha-sheet-on", &d.id)), lit, 0.18);
            widgets::paint_bubble(ui, r, icon_of(d), t, theme::sun());
            ui.allocate_ui(vec2(ui.available_width() - 48.0, 52.0), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(Label::new(RichText::new(&d.name).font(theme::bold(22.0))).truncate());
                    let place = d.room.as_deref().unwrap_or("Sans pièce");
                    ui.add(Label::new(RichText::new(format!("{place}, par {}", d.integration)).size(13.5).color(theme::muted())).truncate());
                });
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::round_button(ui, Icon::Close, false).on_hover_text("Fermer (Échap)").clicked() {
                    self.selected = None;
                }
            });
        });
        ui.add_space(18.0);
        self.ha_trouble(ui, d);
        ui.visuals_mut().selection.bg_fill = theme::sun();
        let main_id = d.main.clone().unwrap_or_default();
        if let Some(e) = d.main_entity() {
            self.ha_main_entity(ui, d, e);
        }
        // Les autres commandes d'usage courant (deuxième sortie, veilleuse…).
        for e in d.entities.iter().filter(|e| e.cat.is_empty() && !e.disabled && e.id != main_id && !e.controls.is_empty()) {
            self.ha_entity(ui, d, e);
        }
        let measures: Vec<&HaEntity> = d.entities.iter().filter(|e| e.cat.is_empty() && !e.disabled && e.id != main_id && e.controls.is_empty()).collect();
        if !measures.is_empty() {
            ui.add_space(10.0);
            for e in measures.iter().take(6) {
                measure(ui, &e.name, if e.ok { &e.text } else { "indisponible" }, !e.ok);
            }
        }
        ui.add_space(16.0);
        ui.visuals_mut().selection.bg_fill = theme::accent();
        let settings = d.entities.iter().filter(|e| !e.cat.is_empty() && !e.disabled && !e.controls.is_empty()).count();
        let values = d.entities.iter().filter(|e| !e.disabled && e.controls.is_empty()).count();
        let hidden = d.entities.iter().filter(|e| e.disabled).count();
        let programs = self.hub.schedules().iter().filter(|s| s.device == d.id && s.enabled).count();
        let some = |n: usize| if n == 0 { String::new() } else { n.to_string() };
        let mut to = None;
        if settings > 0 && widgets::nav_row(ui, "Réglages de l'appareil", &some(settings)).clicked() {
            to = Some(Page::Settings);
        }
        if values > 0 && widgets::nav_row(ui, "Mesures et diagnostic", &some(values)).clicked() {
            to = Some(Page::Measures);
        }
        let native = Protocol::of(&d.id);
        if native.is_none() && widgets::nav_row(ui, "Actions avancées", "").clicked() {
            to = Some(Page::Actions);
        }
        if d.can_power() {
            let value = match programs {
                0 => "aucun".to_string(),
                1 => "1 actif".to_string(),
                n => format!("{n} actifs"),
            };
            if widgets::nav_row(ui, "Programmes", &value).clicked() {
                to = Some(Page::Programs);
            }
        }
        if native.is_none() && d.entities.len() > 1 {
            let value = match hidden {
                0 => String::new(),
                1 => "1 masqué".into(),
                n => format!("{n} masqués"),
            };
            if widgets::nav_row(ui, "Éléments affichés", &value).clicked() {
                to = Some(Page::Shown);
            }
        }
        if widgets::nav_row(ui, "Nom, pièce et protections", "").clicked() {
            to = Some(Page::Options);
        }
        if widgets::nav_row(ui, if native.is_some() { "Réseau" } else { "Intégration" }, &d.integration).clicked() {
            to = Some(Page::Integration);
        }
        if let Some(p) = to {
            self.ha.page = p;
        }
    }

    /// Ce qui empêche l'appareil de marcher.
    fn ha_trouble(&mut self, ui: &mut Ui, d: &HaDevice) {
        if let Some(p) = Protocol::of(&d.id) {
            let net = self.network(p);
            if net.state == HaState::Failed {
                callout(ui, theme::warn(), &format!("Le réseau {} ne marche pas", p.name()), net.error.as_deref().unwrap_or_default(), |_| {});
            } else if !d.online {
                callout(ui, theme::off(), "Hors ligne", "L'appareil ne répond pas : vérifie son alimentation ou sa pile, et qu'il est à portée du réseau.", |_| {});
            }
            return;
        }
        let entry = self.ha.entry(&d.entry).cloned().unwrap_or_default();
        if entry.reauth.is_some() {
            let mut open = false;
            callout(ui, theme::warn(), "À reconnecter", &format!("{} refuse l'accès enregistré : le mot de passe ou l'autorisation a changé.", entry.integration), |ui| {
                ui.add_space(6.0);
                open = ui.button("Reconnecter").clicked();
            });
            if open {
                self.ha_open_form(HaOpen::Reauth { entry: entry.id });
            }
        } else if !entry.problem.is_empty() {
            callout(ui, theme::warn(), "L'intégration ne marche pas", &entry.problem, |_| {});
        } else if !d.online {
            callout(ui, theme::off(), "Hors ligne", "L'appareil ne répond pas : vérifie qu'il est branché et sur le réseau.", |_| {});
        }
    }

    /// L'entité principale, en grand : interrupteur ou état, puis toutes ses commandes.
    fn ha_main_entity(&mut self, ui: &mut Ui, d: &HaDevice, e: &HaEntity) {
        let live = d.online && e.ok;
        if let Some(c) = e.control("on") {
            let on = self.ha_value(d, e, c) == Value::Bool(true);
            if let Some(v) = widgets::power_switch(ui, on, live) {
                self.ha_set(d, e, c, json!(v));
            }
            ui.add_space(14.0);
        }
        let text = if !live {
            String::new()
        } else if e.kind == "climate" || e.controls.is_empty() {
            d.summary.clone()
        } else if e.control("on").is_none() && !matches!(e.kind.as_str(), "button" | "scene" | "select" | "number" | "text") {
            e.text.clone()
        } else {
            String::new()
        };
        if !text.is_empty() {
            ui.add(Label::new(RichText::new(text).font(theme::bold(22.0))).wrap());
            ui.add_space(4.0);
        }
        for i in &e.info {
            measure(ui, &i.label, &i.text, false);
        }
        if !e.info.is_empty() || e.control("on").is_none() {
            ui.add_space(8.0);
        }
        self.ha_controls(ui, d, e, |c| c.key != "on");
    }

    /// Une entité secondaire : sur une ligne si elle n'a qu'une commande, sinon sous son nom.
    fn ha_entity(&mut self, ui: &mut Ui, d: &HaDevice, e: &HaEntity) {
        let live = d.online && e.ok;
        if let [c] = e.controls.as_slice() {
            let named = HaControl { label: if matches!(c.kind.as_str(), "button" | "code") { c.label.clone() } else { e.name.clone() }, ..c.clone() };
            if c.kind == "button" {
                let hint = (!live).then_some("indisponible");
                let clicked = widgets::row(ui, &e.name, hint, |ui| ui.add_enabled(live, egui::Button::new(&c.label).min_size(vec2(0.0, 30.0))).clicked());
                if clicked {
                    self.ha_set(d, e, c, Value::Null);
                }
            } else {
                self.ha_control(ui, d, e, &named);
            }
            ui.add_space(4.0);
            return;
        }
        ui.add_space(8.0);
        widgets::section_title(ui, &e.name, Some(if e.ok { e.text.as_str() } else { "indisponible" }));
        self.ha_controls(ui, d, e, |_| true);
        ui.add_space(6.0);
    }

    /// Les commandes d'une entité ; les boutons qui se suivent partagent une ligne.
    fn ha_controls(&mut self, ui: &mut Ui, d: &HaDevice, e: &HaEntity, keep: impl Fn(&HaControl) -> bool) {
        let live = d.online && e.ok;
        let list: Vec<&HaControl> = e.controls.iter().filter(|c| keep(c)).collect();
        let mut i = 0;
        // Un seul champ « Code » pour toutes les commandes qui en demandent un.
        if list.iter().any(|c| c.kind == "code") {
            let key = (d.id.clone(), e.id.clone(), "code".to_string());
            let mut text = self.ha.texts.get(&key).cloned().unwrap_or_default();
            ui.add(egui::TextEdit::singleline(&mut text).password(true).hint_text("Code").desired_width(ui.available_width()));
            self.ha.texts.insert(key, text);
            ui.add_space(6.0);
        }
        while i < list.len() {
            let is_button = |c: &HaControl| matches!(c.kind.as_str(), "button" | "code");
            if !is_button(list[i]) {
                self.ha_control(ui, d, e, list[i]);
                i += 1;
                continue;
            }
            let n = list[i..].iter().take_while(|c| is_button(c)).count();
            let run = &list[i..i + n];
            i += n;
            let mut sent = None;
            let round = e.kind == "media_player" && run.iter().all(|c| transport(&c.key).is_some());
            if round {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.add_space(((ui.available_width() - n as f32 * 42.0 - (n as f32 - 1.0) * 12.0) / 2.0).max(0.0));
                    for c in run {
                        let (icon, primary) = transport(&c.key).unwrap_or((Icon::Dots, false));
                        ui.add_enabled_ui(live, |ui| {
                            if widgets::round_button(ui, icon, primary).on_hover_text(&c.label).clicked() {
                                sent = Some(*c);
                            }
                        });
                    }
                });
            } else {
                // Trois par ligne au plus, de même largeur.
                for line in run.chunks(3) {
                    let w = (ui.available_width() - 8.0 * (line.len() as f32 - 1.0)) / line.len() as f32;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        for c in line {
                            if ui.add_enabled(live, egui::Button::new(&c.label).truncate().corner_radius(CornerRadius::same(12)).min_size(vec2(w, 40.0))).on_hover_text(&c.label).clicked() {
                                sent = Some(*c);
                            }
                        }
                    });
                }
            }
            if let Some(c) = sent {
                let value = match c.kind.as_str() {
                    "code" => self.ha.texts.remove(&(d.id.clone(), e.id.clone(), "code".to_string())).filter(|t| !t.is_empty()).map(Value::from).unwrap_or_default(),
                    _ => Value::Null,
                };
                self.ha_set(d, e, c, value);
            }
            ui.add_space(10.0);
        }
    }

    /// Une commande avec son libellé.
    fn ha_control(&mut self, ui: &mut Ui, d: &HaDevice, e: &HaEntity, c: &HaControl) {
        let live = d.online && e.ok;
        let value = self.ha_value(d, e, c);
        let key = (d.id.clone(), e.id.clone(), c.key.clone());
        match c.kind.as_str() {
            "switch" => {
                let on = value == Value::Bool(true);
                if widgets::row(ui, &c.label, None, |ui| widgets::toggle(ui, on, theme::sun(), live).clicked()) {
                    self.ha_set(d, e, c, json!(!on));
                }
            }
            "range" => {
                let (lo, hi) = (c.min.unwrap_or(0.0), c.max.unwrap_or(100.0));
                let step = c.step.filter(|s| *s > 0.0).unwrap_or(1.0);
                let digits = decimals(step);
                let suffix = c.unit.as_deref().map(|u| format!(" {u}")).unwrap_or_default();
                let mut v = value.as_f64().unwrap_or(lo);
                let shown = move |x: f64| format!("{}{suffix}", fr(x, digits));
                let boxed = c.style.as_deref() == Some("box") || (hi - lo) / step > 5000.0;
                let r = if boxed {
                    widgets::row(ui, &c.label, None, |ui| {
                        let w = egui::DragValue::new(&mut v).range(lo..=hi).speed(step).update_while_editing(false).custom_formatter(move |x, _| shown(x)).custom_parser(parse_number);
                        ui.add_enabled(live, w)
                    })
                } else {
                    ui.label(RichText::new(&c.label).size(14.0));
                    ui.spacing_mut().slider_width = ui.available_width() - 86.0;
                    let w = egui::Slider::new(&mut v, lo..=hi).step_by(step).trailing_fill(c.style.is_none()).update_while_editing(false).custom_formatter(move |x, _| shown(x)).custom_parser(parse_number);
                    ui.add_enabled(live, w)
                };
                // Un seul envoi, au relâchement : chaque commande est inscrite au journal.
                let v = if digits == 0 { json!(v.round() as i64) } else { json!((v / step).round() * step) };
                if r.dragged() {
                    self.ha.overlay.insert(key, (v, Instant::now()));
                } else if r.drag_stopped() || r.changed() {
                    self.ha_set(d, e, c, v);
                }
                ui.add_space(6.0);
            }
            "choice" => {
                ui.label(RichText::new(&c.label).size(14.0));
                ui.add_space(2.0);
                if let Some(v) = pick(ui, Id::unique(("ha-pick", &key)), &c.options, &value, live) {
                    self.ha_set(d, e, c, v);
                }
                ui.add_space(8.0);
            }
            "color" => {
                ui.label(RichText::new(&c.label).size(14.0));
                ui.add_space(4.0);
                let hs = value.as_array().and_then(|a| Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32]));
                if let Some(([h, s], done)) = colour_pad(ui, hs, live) {
                    let v = json!([h.round(), s.round()]);
                    if done {
                        self.ha_set(d, e, c, v);
                    } else {
                        self.ha.overlay.insert(key, (v, Instant::now()));
                    }
                }
                ui.add_space(12.0);
            }
            "button" => {
                if ui.add_enabled(live, egui::Button::new(&c.label).min_size(vec2(0.0, 34.0))).clicked() {
                    self.ha_set(d, e, c, Value::Null);
                }
            }
            // text, date, time, datetime, et tout ce qu'une version future ajouterait.
            kind => {
                let hint = match kind {
                    "date" => "2026-12-31",
                    "time" => "18:30",
                    "datetime" => "2026-12-31 18:30",
                    _ => "",
                };
                let mut text = self.ha.texts.get(&key).cloned().unwrap_or_else(|| if c.secret { String::new() } else { ha::shown(&value) });
                ui.label(RichText::new(&c.label).size(14.0));
                let mut send = false;
                ui.horizontal(|ui| {
                    let w = ui.available_width() - 90.0;
                    let r = ui.add_enabled(live, egui::TextEdit::singleline(&mut text).password(c.secret).hint_text(hint).desired_width(w));
                    send = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    send |= ui.add_enabled(live && !text.is_empty(), egui::Button::new("Envoyer")).clicked();
                    if r.changed() {
                        self.ha.texts.insert(key.clone(), text.clone());
                    }
                });
                if send && !text.is_empty() {
                    self.ha.texts.remove(&key);
                    self.ha_set(d, e, c, json!(text));
                }
                ui.add_space(8.0);
            }
        }
    }

    // ---- Pages du panneau --------------------------------------------------------------------

    fn ha_page(&mut self, ui: &mut Ui, d: &HaDevice) {
        let title = match self.ha.page {
            Page::Settings => "Réglages de l'appareil",
            Page::Measures => "Mesures et diagnostic",
            Page::Actions => "Actions avancées",
            Page::Shown => "Éléments affichés",
            Page::Programs => "Programmes",
            Page::Options => "Nom, pièce et protections",
            Page::Integration if Protocol::of(&d.id).is_some() => "Réseau",
            Page::Integration => "Intégration",
            Page::Main => "",
        };
        ui.horizontal(|ui| {
            if widgets::round_button(ui, Icon::Back, false).on_hover_text("Retour").clicked() {
                self.ha.page = Page::Main;
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new(title).font(theme::bold(21.0)));
                ui.add(Label::new(RichText::new(&d.name).size(12.5).color(theme::muted())).truncate());
            });
        });
        ui.add_space(16.0);
        ui.visuals_mut().selection.bg_fill = theme::accent();
        match self.ha.page {
            Page::Settings => {
                for e in d.entities.iter().filter(|e| !e.cat.is_empty() && !e.disabled && !e.controls.is_empty()) {
                    self.ha_entity(ui, d, e);
                }
            }
            Page::Measures => self.ha_measures(ui, d),
            Page::Actions => self.ha_actions_page(ui, d),
            Page::Shown => self.ha_shown_page(ui, d),
            Page::Programs => self.programs_tab(ui, &d.id, false, theme::accent()),
            Page::Options => self.ha_options_page(ui, d),
            Page::Integration => match Protocol::of(&d.id) {
                Some(p) => self.net_device_page(ui, d, p),
                None => self.ha_integration_page(ui, d),
            },
            Page::Main => {}
        }
    }

    fn ha_measures(&mut self, ui: &mut Ui, d: &HaDevice) {
        for (title, diag) in [("Mesures", false), ("Diagnostic", true)] {
            let list: Vec<&HaEntity> = d.entities.iter().filter(|e| !e.disabled && e.controls.is_empty() && e.cat.is_empty() != diag).collect();
            if list.is_empty() {
                continue;
            }
            widgets::section_title(ui, title, None);
            for e in list {
                let r = measure(ui, &e.name, if e.ok { &e.text } else { "indisponible" }, !e.ok);
                if !e.info.is_empty() {
                    r.on_hover_text(e.info.iter().map(|i| format!("{} : {}", i.label, i.text)).collect::<Vec<_>>().join("\n"));
                }
            }
            ui.add_space(12.0);
        }
        if ui.add_enabled(d.online, egui::Button::new("Relire l'appareil").min_size(vec2(0.0, 34.0))).clicked() {
            self.ha_do(Do::Refresh { id: d.id.clone() }, false);
        }
    }

    /// Actions propres à l'intégration : chacune avec ses champs.
    fn ha_actions_page(&mut self, ui: &mut Ui, d: &HaDevice) {
        if self.ha.actions.as_ref().is_none_or(|(of, _)| *of != d.id) {
            self.ha.actions = Some((d.id.clone(), None));
            let (hub, id) = (self.hub.clone(), d.id.clone());
            self.ha_task(async move {
                let r = hub.ha_actions(&id).await.map_err(|e| format!("{e:#}"));
                News::Actions(id, r)
            });
        }
        if let Some(mut run) = self.ha.run.take() {
            if self.ha_run_form(ui, d, &mut run) {
                self.ha.run = Some(run);
            }
            return;
        }
        let list = match self.ha.actions.as_ref().and_then(|(_, l)| l.clone()) {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Lecture des actions…").color(theme::muted()));
                });
                return;
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(theme::crit()));
                return;
            }
            Some(Ok(l)) => l,
        };
        if list.is_empty() {
            ui.label(RichText::new(format!("{} n'a pas d'action à elle : tout ce que l'appareil sait faire est déjà dans son panneau.", d.integration)).color(theme::muted()));
            return;
        }
        for a in list {
            let r = widgets::nav_row(ui, &a.name, "");
            let r = if a.help.is_empty() { r } else { r.on_hover_text(&a.help) };
            if r.clicked() {
                self.ha.run = Some(RunUi { draft: ha::initial_answers(&a.fields), texts: HashMap::new(), answer: None, sending: false, error: None, action: a });
            }
        }
    }

    /// Champs d'une action et sa réponse ; `false` : on revient à la liste.
    fn ha_run_form(&mut self, ui: &mut Ui, d: &HaDevice, run: &mut RunUi) -> bool {
        ui.label(RichText::new(&run.action.name).font(theme::bold(17.0)));
        if !run.action.help.is_empty() {
            ui.label(RichText::new(&run.action.help).size(13.0).color(theme::muted()));
        }
        if !run.action.target {
            ui.label(RichText::new(format!("Cette action concerne toute l'intégration {}, pas seulement cet appareil.", d.integration)).size(12.5).color(theme::faint()));
        }
        ui.add_space(12.0);
        ha_add::fields_ui(ui, &run.action.fields, &mut run.draft, &mut run.texts, &Default::default(), "run");
        if let Some(e) = &run.error {
            ui.label(RichText::new(e).color(theme::crit()));
        }
        let mut keep = true;
        ui.horizontal(|ui| {
            if ui.add_enabled(!run.sending, widgets::primary_button("Lancer", theme::accent()).min_size(vec2(90.0, 36.0))).clicked() {
                run.error = ha::missing(&run.action.fields, &run.draft).map(|f| format!("Il manque « {} ».", f.label));
                if run.error.is_none() {
                    (run.sending, run.answer) = (true, None);
                    self.ha_do(Do::Run { id: d.id.clone(), service: run.action.service.clone(), data: run.draft.clone() }, false);
                }
            }
            if ui.add(egui::Button::new("Toutes les actions").min_size(vec2(0.0, 36.0))).clicked() {
                keep = false;
            }
            if run.sending {
                ui.spinner();
            }
        });
        if let Some(answer) = &run.answer {
            ui.add_space(12.0);
            match answer {
                None => {
                    ui.label(RichText::new("C'est lancé.").color(theme::accent()));
                }
                Some(text) => {
                    widgets::section_title(ui, "Réponse", None);
                    let mut text = text.as_str();
                    ui.add(egui::TextEdit::multiline(&mut text).code_editor().desired_width(ui.available_width()));
                }
            }
        }
        keep
    }

    /// Ce que l'appareil montre dans HomeSmart ; une partie est masquée d'origine par l'intégration.
    fn ha_shown_page(&mut self, ui: &mut Ui, d: &HaDevice) {
        ui.label(RichText::new("Beaucoup d'intégrations masquent d'origine leurs éléments les plus techniques. Les afficher relance l'intégration : compte quelques secondes.").size(12.5).color(theme::muted()));
        ui.add_space(10.0);
        let mut todo = None;
        for e in &d.entities {
            let what = match (e.cat.as_str(), e.controls.is_empty()) {
                ("config", _) => "réglage",
                ("diagnostic", _) => "diagnostic",
                (_, true) => "mesure",
                _ => "commande",
            };
            if widgets::row(ui, &e.name, Some(what), |ui| widgets::toggle(ui, !e.disabled, theme::accent(), true).clicked()) {
                todo = Some(Do::Show { id: d.id.clone(), entity: e.id.clone(), on: e.disabled });
            }
            ui.add_space(4.0);
        }
        if let Some(t) = todo {
            self.ha_do(t, false);
        }
    }

    fn ha_options_page(&mut self, ui: &mut Ui, d: &HaDevice) {
        if self.ha.prefs.as_ref().is_none_or(|p| p.id != d.id) {
            self.ha.prefs = Some(PrefsUi { id: d.id.clone(), name: d.name.clone(), room: d.room.clone().unwrap_or_default() });
        }
        let Some(mut p) = self.ha.prefs.take() else { return };
        let mut patch: Option<HaPrefs> = None;
        egui::Grid::new(("ha-prefs", &d.id)).num_columns(2).spacing([12.0, 9.0]).show(ui, |ui| {
            let w = 270.0;
            ui.label("Nom");
            ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(w));
            ui.end_row();
            ui.label("Pièce");
            ui.add(egui::TextEdit::singleline(&mut p.room).hint_text("Salon").desired_width(w));
            ui.end_row();
        });
        ui.add_space(4.0);
        let changed = p.name.trim() != d.name || p.room.trim() != d.room.as_deref().unwrap_or_default();
        if ui.add_enabled(changed, widgets::primary_button("Enregistrer", theme::accent()).min_size(vec2(0.0, 34.0))).clicked() {
            patch = Some(HaPrefs { name: Some(p.name.clone()), room: Some(p.room.clone()), ..Default::default() });
        }
        ui.add_space(4.0);
        let native = Protocol::of(&d.id);
        let source = if native.is_some() { "l'appareil" } else { "l'intégration" };
        ui.label(RichText::new(format!("Un nom ou une pièce vide reprend ce que donne {source}.")).size(12.5).color(theme::faint()));
        ui.add_space(16.0);
        widgets::section_title(ui, "Protections", None);
        let mut switch = |ui: &mut Ui, label: &str, hint: &str, on: bool, make: fn(bool) -> HaPrefs| {
            if widgets::row(ui, label, Some(hint), |ui| widgets::toggle(ui, on, theme::accent(), true).clicked()) {
                patch = Some(make(!on));
            }
            ui.add_space(6.0);
        };
        switch(ui, "Demander avant d'allumer", "Chauffage, plaque, outil : le serveur refuse sans ton accord.", d.confirm_on, |v| HaPrefs { confirm_on: Some(v), ..Default::default() });
        switch(ui, "Demander avant d'éteindre", "Prise qui alimente un PC, un congélateur, une box…", d.confirm_off, |v| HaPrefs { confirm_off: Some(v), ..Default::default() });
        ui.label(RichText::new("Un programme que tu as créé n'a pas besoin de confirmation.").size(12.5).color(theme::faint()));
        ui.add_space(16.0);
        widgets::section_title(ui, "Accueil", None);
        let place = format!("Retiré, il reste dans « + », {}.", native.map_or("Intégrations Home Assistant", Protocol::name));
        switch(ui, "Afficher sur l'accueil", &place, !d.hidden, |v| HaPrefs { hidden: Some(!v), ..Default::default() });
        if let Some(patch) = patch {
            let renamed = patch.name.is_some();
            let (hub, toasts, ctx, id) = (self.hub.clone(), self.toasts.clone(), self.ctx.clone(), d.id.clone());
            self.rt.spawn(async move {
                if let Err(e) = hub.ha_prefs(&id, &patch).await {
                    toasts.lock().unwrap().push(Toast { text: format!("{e:#}"), error: true, at: Instant::now() });
                }
                ctx.request_repaint();
            });
            if renamed {
                return;
            }
        }
        self.ha.prefs = Some(p);
    }

    fn ha_integration_page(&mut self, ui: &mut Ui, d: &HaDevice) {
        let entry = self.ha.entry(&d.entry).cloned().unwrap_or_default();
        self.ha_trouble(ui, d);
        for (k, v) in [("Intégration", &d.integration), ("Ajoutée comme", &entry.title), ("Fabricant", &d.maker), ("Modèle", &d.model), ("Version", &d.version)] {
            if !v.is_empty() {
                measure(ui, k, v, false);
            }
        }
        ui.add_space(14.0);
        let mut open = None;
        if entry.options && widgets::nav_row(ui, "Réglages de l'intégration", "").clicked() {
            open = Some(HaOpen::Options { entry: entry.id.clone() });
        }
        if entry.reconfigure && widgets::nav_row(ui, "Changer l'adresse ou le compte", "").clicked() {
            open = Some(HaOpen::Reconfigure { entry: entry.id.clone() });
        }
        for a in &entry.adds {
            if widgets::nav_row(ui, &a.l, "").clicked() {
                open = Some(HaOpen::Subentry { entry: entry.id.clone(), what: ha::shown(&a.v) });
            }
        }
        if let Some(o) = open {
            self.ha_open_form(o);
        }
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new("Relancer l'intégration").min_size(vec2(0.0, 34.0))).clicked() {
                self.ha_do(Do::ReloadEntry { entry: entry.id.clone() }, false);
            }
            if ui.add(egui::Button::new(RichText::new("Retirer…").color(theme::crit())).min_size(vec2(0.0, 34.0))).clicked() {
                self.ha_ask_remove(&entry);
            }
        });
    }

    /// Captures automatiques : « Nom » ou « Nom#page ».
    pub(super) fn ha_shot(&mut self, sel: &str) -> bool {
        if let Some(what) = sel.strip_prefix("+ha") {
            // « +ha » : la fenêtre ; « +ha:hue » : une recherche ; « +ha!hue » : le formulaire d'ajout ;
            // « +ha@maj » : une mise à jour lancée.
            if what == "@maj" {
                let Some(version) = self.ha.view.update.version.clone().filter(|_| self.ha.view.state == HaState::Ready) else { return false };
                self.ha.add = Some(HaAdd::default());
                self.ha_do(Do::Update { version, force: false }, false);
                return true;
            }
            self.ha.add = Some(HaAdd::search(what.strip_prefix(':').unwrap_or_default()));
            if let Some(domain) = what.strip_prefix('!') {
                self.ha_open_form(HaOpen::Add { domain: domain.into() });
            }
            return true;
        }
        if self.net_shot(sel) {
            return true;
        }
        let (name, page) = sel.split_once('#').unwrap_or((sel, ""));
        let Some(id) = self.ha.devices.iter().find(|d| d.name == name).map(|d| d.id.clone()) else { return false };
        self.select(&id);
        self.ha.page = match page {
            "reglages" => Page::Settings,
            "mesures" => Page::Measures,
            "actions" => Page::Actions,
            "affiches" => Page::Shown,
            "programs" => Page::Programs,
            "options" => Page::Options,
            "integration" => Page::Integration,
            _ => Page::Main,
        };
        if page == "allumer" {
            self.ha_do(Do::Power { id, on: true }, false);
        }
        true
    }

    /// Appareils qu'un programme peut allumer ou éteindre.
    pub(super) fn ha_programs(&self) -> Vec<panel::Target> {
        self.ha.devices.iter().filter(|d| d.can_power()).map(|d| panel::Target { id: d.id.clone(), name: d.name.clone(), vacuum: false }).collect()
    }
}
