//! Fenêtre « Intégrations Home Assistant » : installation du module, appareils trouvés sur le réseau,
//! recherche dans le catalogue, intégrations déjà ajoutées ; et les formulaires que chaque
//! intégration demande de remplir, dessinés d'après la description de leurs champs.

use super::ha_ui::{parse_number, pick, Do, News};
use super::icons::{self, Icon};
use super::{cloud_import, theme, widgets, App};
use eframe::egui::{self, vec2, Align, CornerRadius, CursorIcon, Id, Label, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui};
use homesmart::ha::{self, HaEntry, HaField, HaForm, HaIntegration, HaOpen, HaState, HA_VERSION};
use homesmart::kinds::fr;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

/// Un secret déjà enregistré ne revient jamais du serveur : il montre ces points à la place.
const MASK: &str = "••••••••";

/// Fenêtre des intégrations.
#[derive(Default)]
pub struct HaAdd {
    query: String,
    pub(super) asked: bool,
}

impl HaAdd {
    pub(super) fn search(query: &str) -> Self {
        HaAdd { query: query.into(), asked: false }
    }
}

/// Formulaire d'une intégration, étape par étape.
pub struct HaFormUi {
    /// Numéro de la demande : une réponse à un formulaire déjà fermé est écartée.
    seq: u64,
    form: Option<HaForm>,
    draft: Map<String, Value>,
    texts: HashMap<String, String>,
    sending: bool,
    error: Option<String>,
}

pub(super) fn window() -> egui::Frame {
    egui::Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(22)).inner_margin(Margin::same(24))
}

/// Défilement d'une fenêtre dont le contenu arrive peu à peu : elle grandit avec lui, jusqu'au bord de
/// l'écran (`margin` : place du titre et des boutons).
pub(super) fn tall(ctx: &egui::Context, margin: f32) -> ScrollArea {
    let h = (ctx.content_rect().height() - margin).max(120.0);
    ScrollArea::vertical().max_height(h).min_scrolled_height(h)
}

/// Sans accents ni majuscules, pour la recherche.
fn plain(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

/// Les intégrations qui répondent à la recherche, les plus proches d'abord.
fn matches<'a>(list: &'a [HaIntegration], query: &str) -> Vec<&'a HaIntegration> {
    let q = plain(query.trim());
    let mut out: Vec<(u8, &HaIntegration)> = list
        .iter()
        .filter_map(|i| {
            let (name, brand) = (plain(&i.name), plain(&i.brand));
            let rank = if name == q {
                0
            } else if name.starts_with(&q) {
                1
            } else if brand.starts_with(&q) {
                2
            } else if name.contains(&q) || brand.contains(&q) || i.domain.contains(&q) {
                3
            } else {
                return None;
            };
            Some((rank, i))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
    out.into_iter().map(|(_, i)| i).collect()
}

/// Ce qu'il faut savoir avant de l'ajouter, et si on peut l'ajouter.
fn remark(i: &HaIntegration) -> (String, bool) {
    if let Some(n) = &i.native {
        return (format!("HomeSmart le fait déjà lui-même : {n}"), true);
    }
    if i.browser {
        return ("Connexion par la page web du fabricant : pas possible ici".into(), false);
    }
    if let Some(r) = &i.radio {
        let what = match r.as_str() {
            "bluetooth" => "Bluetooth",
            "zigbee" => "une clé Zigbee",
            "zwave" => "une clé Z-Wave",
            "thread" => "un routeur Thread",
            _ => "un appareil USB",
        };
        return (format!("Demande {what} sur le serveur"), true);
    }
    match i.local {
        Some(true) => ("En local, sans Internet".into(), true),
        Some(false) => ("Passe par Internet, chez le fabricant".into(), true),
        None => (String::new(), true),
    }
}

/// Ligne cliquable : titre, détail, et ce qu'elle fait à droite.
pub(super) fn line(ui: &mut Ui, title: &str, detail: &str, right: &str, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), if enabled { Sense::click() } else { Sense::hover() });
    let h = ui.ctx().animate_bool_with_time(resp.id, enabled && resp.hovered(), 0.12);
    let p = ui.painter();
    if h > 0.0 {
        p.rect_filled(rect.expand2(vec2(8.0, 0.0)), CornerRadius::same(12), theme::alpha(theme::raised(), h));
    }
    p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, theme::line()));
    let r = p.layout_no_wrap(right.to_string(), theme::bold(13.0), theme::accent());
    let w = rect.width() - r.size().x - 18.0;
    let (ink, ink2) = if enabled { (theme::text(), theme::muted()) } else { (theme::faint(), theme::faint()) };
    let a = super::one_line(p, title, egui::FontId::proportional(14.5), ink, w);
    let b = super::one_line(p, detail, egui::FontId::proportional(12.5), ink2, w);
    let y = if detail.is_empty() { rect.center().y - a.size().y / 2.0 } else { rect.center().y - (a.size().y + b.size().y) / 2.0 };
    let below = y + a.size().y;
    p.galley(egui::pos2(rect.left(), y), a, ink);
    if !detail.is_empty() {
        p.galley(egui::pos2(rect.left(), below), b, ink2);
    }
    p.galley(egui::pos2(rect.right() - r.size().x, rect.center().y - r.size().y / 2.0), r, theme::accent());
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Durée d'un champ : objet, « h:mm:ss » ou secondes.
fn duration_of(v: &Value) -> [i64; 3] {
    let part = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0) as i64;
    match v {
        Value::Object(_) => [part("hours") + part("days") * 24, part("minutes"), part("seconds")],
        Value::String(s) if s.contains(':') => {
            let p: Vec<i64> = s.split(':').map(|x| x.trim().parse::<f64>().unwrap_or(0.0) as i64).collect();
            [p.first().copied().unwrap_or(0), p.get(1).copied().unwrap_or(0), p.get(2).copied().unwrap_or(0)]
        }
        v => {
            let s = v.as_f64().or_else(|| v.as_str().and_then(parse_number)).unwrap_or(0.0) as i64;
            [s / 3600, s % 3600 / 60, s % 60]
        }
    }
}

/// Les champs d'un formulaire. `draft` reçoit les réponses ; `texts` garde ce qui est en train d'être
/// tapé, champ par champ (`path` : où l'on est, pour les sections).
pub(super) fn fields_ui(ui: &mut Ui, fields: &[HaField], draft: &mut Map<String, Value>, texts: &mut HashMap<String, String>, errors: &BTreeMap<String, String>, path: &str) {
    for f in fields {
        let id = format!("{path}/{}", f.key);
        let wide = ui.available_width();
        if f.kind == "section" {
            let mut inner = draft.get(&f.key).and_then(Value::as_object).cloned().unwrap_or_default();
            egui::CollapsingHeader::new(RichText::new(&f.label).size(14.0)).id_salt(&id).default_open(f.open).show(ui, |ui| {
                if !f.help.is_empty() {
                    ui.label(RichText::new(&f.help).size(12.5).color(theme::faint()));
                }
                fields_ui(ui, &f.fields, &mut inner, texts, errors, &id);
            });
            draft.insert(f.key.clone(), Value::Object(inner));
            ui.add_space(6.0);
            continue;
        }
        let value = draft.get(&f.key).cloned().unwrap_or_default();
        if f.kind == "bool" {
            let on = value == Value::Bool(true);
            if widgets::row(ui, &f.label, Some(f.help.as_str()).filter(|h| !h.is_empty()), |ui| widgets::toggle(ui, on, theme::accent(), true).clicked()) {
                draft.insert(f.key.clone(), json!(!on));
            }
        } else {
            if !f.label.is_empty() {
                let optional = !f.required && !matches!(f.kind.as_str(), "qr" | "constant" | "unsupported");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(&f.label).size(14.0));
                    if optional {
                        ui.label(RichText::new("facultatif").size(12.5).color(theme::faint()));
                    }
                });
            }
            if let Some(v) = field_input(ui, f, &value, texts, &id, wide) {
                match v {
                    Value::Null => draft.remove(&f.key),
                    v => draft.insert(f.key.clone(), v),
                };
            }
            if !f.help.is_empty() {
                ui.label(RichText::new(&f.help).size(12.5).color(theme::faint()));
            }
        }
        if let Some(e) = errors.get(&f.key) {
            ui.label(RichText::new(e).size(13.0).color(theme::crit()));
        }
        ui.add_space(10.0);
    }
}

/// Le contrôle d'un champ ; renvoie la réponse si elle vient de changer (`Null` : plus de réponse).
fn field_input(ui: &mut Ui, f: &HaField, value: &Value, texts: &mut HashMap<String, String>, id: &str, wide: f32) -> Option<Value> {
    // Champ de texte : ce qui est tapé reste tel quel, même quand ce n'est pas encore une valeur.
    let typed = |ui: &mut Ui, texts: &mut HashMap<String, String>, first: String, hint: &str, long: bool| {
        let text = texts.entry(id.to_string()).or_insert(first);
        let edit = if long { egui::TextEdit::multiline(text).desired_rows(3) } else { egui::TextEdit::singleline(text) };
        ui.add(edit.hint_text(hint).desired_width(wide)).changed().then(|| Value::String(text.clone()))
    };
    let nothing = |v: Value| if v.as_str().is_some_and(str::is_empty) { Value::Null } else { v };
    match f.kind.as_str() {
        "text" if f.secret => {
            let see = format!("{id}#voir");
            let mut show = texts.contains_key(&see);
            let saved = f.value.as_str() == Some(MASK);
            let text = texts.entry(id.to_string()).or_insert_with(|| ha::shown(value));
            let mut out = None;
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(text).password(!show).desired_width(wide - 70.0));
                // Un secret déjà enregistré se remplace en entier ; laissé vide, il ne change pas.
                if saved && r.gained_focus() && text == MASK {
                    text.clear();
                    out = Some(Value::Null);
                } else if saved && r.lost_focus() && text.is_empty() {
                    *text = MASK.into();
                    out = Some(json!(MASK));
                } else if r.changed() {
                    out = Some(json!(*text));
                }
                ui.checkbox(&mut show, "voir");
            });
            match show {
                true => texts.insert(see, String::new()),
                false => texts.remove(&see),
            };
            out.map(nothing)
        }
        "text" => typed(ui, texts, ha::shown(value), "", f.long).map(nothing),
        "json" => typed(ui, texts, ha::shown(value), "{ }", true).map(nothing),
        "date" => typed(ui, texts, ha::shown(value), "2026-12-31", false).map(nothing),
        "time" => typed(ui, texts, ha::shown(value), "18:30:00", false).map(nothing),
        "datetime" => typed(ui, texts, ha::shown(value), "2026-12-31 18:30:00", false).map(nothing),
        "list" => {
            let first = value.as_array().map(|a| a.iter().map(ha::shown).collect::<Vec<_>>().join("\n")).unwrap_or_else(|| ha::shown(value));
            typed(ui, texts, first, "une valeur par ligne", true).map(nothing)
        }
        "number" => {
            let suffix = f.unit.as_deref().map(|u| format!(" {u}")).unwrap_or_default();
            if let (true, Some(lo), Some(hi)) = (f.slider, f.min, f.max) {
                let step = f.step.filter(|s| *s > 0.0).unwrap_or(1.0);
                let mut v = value.as_f64().unwrap_or(lo);
                ui.spacing_mut().slider_width = wide - 86.0;
                let digits = usize::from(step.fract() != 0.0);
                let s = egui::Slider::new(&mut v, lo..=hi).step_by(step).trailing_fill(true).custom_formatter(move |x, _| format!("{}{suffix}", fr(x, digits))).custom_parser(parse_number);
                return ui.add(s).changed().then(|| if f.whole || digits == 0 { json!(v.round() as i64) } else { json!(v) });
            }
            let first = ha::shown(value).replace('.', ",");
            let text = texts.entry(id.to_string()).or_insert(first);
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.add(egui::TextEdit::singleline(text).desired_width(140.0)).changed() {
                    // Un texte qui n'est pas un nombre part tel quel : l'intégration dira pourquoi.
                    out = Some(json!(text.trim()));
                }
                let bounds = match (f.min, f.max) {
                    (Some(a), Some(b)) => format!("de {} à {}{suffix}", ha::shown(&json!(a)).trim_end_matches(".0"), ha::shown(&json!(b)).trim_end_matches(".0")),
                    _ => suffix.trim().to_string(),
                };
                ui.label(RichText::new(bounds).size(13.0).color(theme::muted()));
            });
            out.map(nothing)
        }
        "choice" => {
            let mut out = pick(ui, Id::unique(("ha-field", id)), &f.options, value, true);
            if let Some(v) = &out {
                texts.insert(id.to_string(), ha::shown(v));
            }
            if f.custom {
                ui.label(RichText::new("ou une autre valeur :").size(12.5).color(theme::faint()));
                out = out.or(typed(ui, texts, ha::shown(value), "", false).map(nothing));
            }
            out
        }
        "multi" => {
            let mut chosen: Vec<Value> = value.as_array().cloned().unwrap_or_default();
            let mut changed = false;
            let tall = f.options.len() > 8;
            ScrollArea::vertical().id_salt(id).max_height(if tall { 200.0 } else { f32::INFINITY }).auto_shrink([false, true]).show(ui, |ui| {
                for o in &f.options {
                    let mut on = chosen.iter().any(|v| ha::same(v, &o.v));
                    if ui.checkbox(&mut on, &o.l).changed() {
                        changed = true;
                        chosen.retain(|v| !ha::same(v, &o.v));
                        if on {
                            chosen.push(o.v.clone());
                        }
                    }
                }
            });
            changed.then(|| Value::Array(chosen))
        }
        "duration" => {
            let [mut h, mut m, mut s] = duration_of(value);
            let mut changed = false;
            ui.horizontal(|ui| {
                for (v, max, unit) in [(&mut h, 9999, " h"), (&mut m, 59, " min"), (&mut s, 59, " s")] {
                    changed |= ui.add(egui::DragValue::new(v).range(0..=max).suffix(unit)).changed();
                }
            });
            changed.then(|| json!({ "hours": h, "minutes": m, "seconds": s }))
        }
        "rgb" => {
            let part = |i: usize| value.get(i).and_then(Value::as_u64).unwrap_or(255) as u8;
            let mut c = [part(0), part(1), part(2)];
            ui.color_edit_button_srgb(&mut c).changed().then(|| json!(c))
        }
        "location" => {
            let mut v = value.as_object().cloned().unwrap_or_default();
            let mut changed = false;
            ui.horizontal(|ui| {
                for (k, label) in [("latitude", "Latitude"), ("longitude", "Longitude"), ("radius", "Rayon (m)")] {
                    let text = texts.entry(format!("{id}#{k}")).or_insert_with(|| v.get(k).map(ha::shown).unwrap_or_default().replace('.', ","));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(label).size(12.5).color(theme::faint()));
                        if ui.add(egui::TextEdit::singleline(text).desired_width((wide - 24.0) / 3.0)).changed() {
                            changed = true;
                            match parse_number(text) {
                                Some(n) => v.insert(k.into(), json!(n)),
                                None => v.remove(k),
                            };
                        }
                    });
                }
            });
            changed.then(|| Value::Object(v))
        }
        "qr" => {
            if let Some((width, dark)) = value.as_str().and_then(cloud_import::qr_matrix) {
                cloud_import::paint_qr(ui, &dark, width, 220.0);
            }
            None
        }
        "unsupported" => {
            ui.label(RichText::new("Ce réglage n'existe que dans Home Assistant : il garde sa valeur.").size(13.0).color(theme::muted()));
            None
        }
        _ => None,
    }
}

impl App {
    // ---- Formulaires ---------------------------------------------------------------------------

    pub(super) fn ha_open_form(&mut self, what: HaOpen) {
        self.ha.seq += 1;
        let seq = self.ha.seq;
        self.ha.form = Some(HaFormUi { seq, form: None, draft: Map::new(), texts: HashMap::new(), sending: true, error: None });
        let hub = self.hub.clone();
        self.ha_task(async move { News::Form(seq, hub.ha_open(&what).await.map_err(|e| format!("{e:#}"))) });
    }

    /// Envoie les réponses, ou demande la suite d'une étape qui avance toute seule.
    fn ha_send_form(&mut self, f: &mut HaFormUi, input: Option<Value>) {
        let Some(flow) = f.form.as_ref().map(|x| x.flow.clone()) else { return };
        (f.sending, f.error) = (true, None);
        let (hub, seq) = (self.hub.clone(), f.seq);
        self.ha_task(async move { News::Form(seq, hub.ha_next(&flow, input.as_ref()).await.map_err(|e| format!("{e:#}"))) });
    }

    pub(super) fn ha_form_arrived(&mut self, seq: u64, r: Result<HaForm, String>) {
        let Some(f) = self.ha.form.as_mut().filter(|f| f.seq == seq) else {
            // Fenêtre fermée entre-temps : le serveur n'attend plus de réponse.
            if let Ok(form) = r.as_ref() {
                if !form.over() {
                    self.hub.ha_abort(&form.flow);
                }
            }
            return;
        };
        f.sending = false;
        match r {
            Ok(form) => {
                let again = f.form.as_ref().is_some_and(|old| old.kind == form.kind && !form.errors.is_empty() && old.fields.iter().map(|x| &x.key).eq(form.fields.iter().map(|x| &x.key)));
                if !again {
                    f.draft = ha::initial_answers(&form.fields);
                    f.texts.clear();
                }
                f.form = Some(form);
            }
            Err(e) => f.error = Some(e),
        }
    }

    /// Le formulaire ouvert, par-dessus la fenêtre des intégrations ou le panneau d'un appareil.
    pub(super) fn ha_form_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.ha.form.take() else { return };
        let form = f.form.clone().unwrap_or_default();
        let (mut close, mut send, mut open) = (false, None, None);
        let modal = egui::Modal::new(Id::unique("ha-form")).backdrop_color(theme::scrim()).frame(window()).show(ctx, |ui| {
            ui.set_width(460.0);
            tall(ctx, 190.0).id_salt(&form.flow).show(ui, |ui| {
                if f.form.is_none() {
                    ui.label(RichText::new("Intégration").font(theme::bold(21.0)));
                    ui.add_space(10.0);
                    if f.sending {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Préparation : la première fois, l'intégration télécharge ce qu'il lui faut.").color(theme::muted()));
                        });
                    }
                    return;
                }
                let title = match form.kind.as_str() {
                    "done" => "C'est fait",
                    "abort" => "Pas possible",
                    _ if form.title.is_empty() => form.integration.as_str(),
                    _ => form.title.as_str(),
                };
                ui.label(RichText::new(title).font(theme::bold(21.0)));
                if title != form.integration {
                    ui.label(RichText::new(&form.integration).size(13.0).color(theme::muted()));
                }
                ui.add_space(8.0);
                if !form.text.is_empty() {
                    ui.add(Label::new(RichText::new(&form.text).color(theme::muted())).wrap());
                    ui.add_space(8.0);
                }
                match form.kind.as_str() {
                    "form" => fields_ui(ui, &form.fields, &mut f.draft, &mut f.texts, &form.errors, &form.flow),
                    "menu" => {
                        for o in &form.options {
                            if ui.add_enabled(!f.sending, egui::Button::new(&o.l).corner_radius(CornerRadius::same(12)).min_size(vec2(ui.available_width(), 40.0))).clicked() {
                                send = Some(Some(json!({ "next_step_id": o.v })));
                            }
                        }
                    }
                    "progress" => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("HomeSmart continue dès que c'est bon.").color(theme::muted()));
                        });
                        if !f.sending && f.error.is_none() {
                            send = Some(None);
                        }
                    }
                    "external" => {
                        ui.label(RichText::new("Cette intégration se connecte sur la page web du fabricant.").color(theme::muted()));
                        if let Some(url) = &form.url {
                            ui.add_space(6.0);
                            if ui.button("Ouvrir la page").clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                            }
                        }
                    }
                    "done" => {
                        let entry = form.entry.as_deref();
                        let mine: Vec<(String, String)> = self.ha.devices.iter().filter(|d| Some(d.entry.as_str()) == entry).map(|d| (d.id.clone(), d.name.clone())).collect();
                        let text = match (entry, mine.len()) {
                            (None, _) => "Le changement est pris en compte.".to_string(),
                            (_, 0) => "L'intégration est ajoutée. Ses appareils arrivent sur l'accueil dès qu'ils répondent.".to_string(),
                            (_, 1) => "Son appareil est sur l'accueil :".to_string(),
                            (_, n) => format!("Ses {n} appareils sont sur l'accueil :"),
                        };
                        ui.label(RichText::new(text).color(theme::muted()));
                        ui.add_space(6.0);
                        for (id, name) in mine.iter().take(12) {
                            if line(ui, name, "", "Ouvrir", true) {
                                open = Some(id.clone());
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(e) = form.errors.get("base") {
                    ui.label(RichText::new(e).color(theme::crit()));
                }
            });
            if let Some(e) = &f.error {
                ui.add_space(6.0);
                ui.label(RichText::new(e).color(theme::crit()));
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match form.kind.as_str() {
                    "form" => {
                        if ui.add_enabled(!f.sending, widgets::primary_button("Continuer", theme::accent()).min_size(vec2(110.0, 36.0))).clicked() {
                            match ha::missing(&form.fields, &f.draft) {
                                Some(m) => f.error = Some(format!("Il manque « {} ».", m.label)),
                                None => send = Some(Some(Value::Object(f.draft.clone()))),
                            }
                        }
                    }
                    "external" => {
                        if ui.add_enabled(!f.sending, widgets::primary_button("C'est fait", theme::accent()).min_size(vec2(110.0, 36.0))).clicked() {
                            send = Some(None);
                        }
                    }
                    "progress" if f.error.is_some() => {
                        if ui.add(widgets::primary_button("Réessayer", theme::accent()).min_size(vec2(110.0, 36.0))).clicked() {
                            send = Some(None);
                        }
                    }
                    "done" | "abort" => close = ui.add(widgets::primary_button("Fermer", theme::accent()).min_size(vec2(100.0, 36.0))).clicked(),
                    _ => {}
                }
                if !form.over() && ui.add(egui::Button::new("Annuler").min_size(vec2(0.0, 36.0))).clicked() {
                    close = true;
                }
                if f.sending && form.kind != "progress" && f.form.is_some() {
                    ui.spinner();
                }
            });
        });
        // Un clic à côté ne perd pas ce qui est déjà rempli : seuls Échap et « Annuler » ferment.
        close |= modal.should_close() && !(modal.backdrop_response.clicked() && form.kind == "form");
        if let Some(input) = send {
            self.ha_send_form(&mut f, input);
        }
        if let Some(id) = open {
            (self.ha.add, self.add) = (None, None);
            self.view = super::View::Devices;
            self.select(&id);
            return;
        }
        if close {
            if f.form.is_some() && !form.over() {
                self.hub.ha_abort(&form.flow);
            }
            if form.kind == "done" {
                self.ha.add = None;
            }
            return;
        }
        self.ha.form = Some(f);
    }

    // ---- Fenêtre des intégrations ----------------------------------------------------------------

    pub(super) fn ha_add_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut a) = self.ha.add.take() else { return };
        let mut close = false;
        let view = self.ha.view.clone();
        if view.state == HaState::Ready && !a.asked {
            a.asked = true;
            if !matches!(self.ha.catalog, Some(Ok(_))) {
                let hub = self.hub.clone();
                self.ha_task(async move { News::Catalog(hub.ha_catalog().await.map_err(|e| format!("{e:#}"))) });
            }
        }
        let modal = egui::Modal::new(Id::unique("ha-add")).backdrop_color(theme::scrim()).frame(window()).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Intégrations Home Assistant").font(theme::bold(21.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = widgets::round_button(ui, Icon::Close, false).on_hover_text("Fermer (Échap)").clicked();
                });
            });
            ui.add_space(8.0);
            ui.spacing_mut().scroll.floating_allocated_width = 12.0;
            tall(ctx, 170.0).show(ui, |ui| match view.state {
                HaState::Absent => self.ha_intro(ui),
                HaState::Installing | HaState::Starting => {
                    let text = match view.state {
                        HaState::Starting => view.update.step.clone().unwrap_or_else(|| "Démarrage des intégrations…".into()),
                        _ => view.step.clone().unwrap_or_else(|| "Installation…".into()),
                    };
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(text).strong());
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("Tu peux fermer cette fenêtre : le serveur continue tout seul.").color(theme::muted()));
                }
                HaState::Failed => {
                    ui.label(RichText::new("Le module ne marche pas").strong().color(theme::warn()));
                    ui.label(RichText::new(view.error.clone().unwrap_or_else(|| "Raison inconnue.".into())).color(theme::muted()));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.add(widgets::primary_button("Réessayer", theme::accent()).min_size(vec2(110.0, 36.0))).clicked() {
                            self.ha_do(Do::Restart, false);
                        }
                        if let Some(v) = &view.update.previous {
                            if ui.add(egui::Button::new(format!("Revenir à la version {v}…")).min_size(vec2(0.0, 36.0))).clicked() {
                                self.ha_ask_rollback(v);
                            }
                        }
                        if ui.add(egui::Button::new("Retirer le module…").min_size(vec2(0.0, 36.0))).clicked() {
                            self.ha_ask_remove_module();
                        }
                    });
                    ui.add_space(12.0);
                    self.ha_update_panel(ui);
                }
                HaState::Ready => self.ha_choose(ui, &mut a),
            });
        });
        if modal.should_close() || close {
            return;
        }
        // Le panneau d'un appareil vient d'être ouvert depuis la liste.
        if self.selected.is_none() || !self.selected.as_deref().is_some_and(ha::is_id) {
            self.ha.add = Some(a);
        }
    }

    /// Avant l'installation : ce que c'est, ce que ça prend, ce qui ne marchera pas.
    fn ha_intro(&mut self, ui: &mut Ui) {
        ui.add(Label::new(RichText::new("Ce module fait marcher dans HomeSmart les intégrations écrites pour Home Assistant : plus de mille marques et services, de Hue à Sonos. Home Assistant lui-même n'est pas installé.").color(theme::muted())).wrap());
        ui.add_space(10.0);
        for text in [
            "Chaque appareil arrive sur l'accueil, avec toutes ses commandes et ses réglages.",
            "Tes accès sont chiffrés sur le serveur ; chaque action est inscrite au journal.",
            "Le serveur télécharge le module une seule fois. Il prend environ 700 Mo de disque et 200 Mo de mémoire.",
        ] {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Check, theme::accent());
                ui.add(Label::new(RichText::new(text).size(13.5)).wrap());
            });
            ui.add_space(2.0);
        }
        ui.add_space(6.0);
        ui.add(Label::new(RichText::new("Pas pris en charge : les intégrations qui se connectent par la page web du fabricant (Netatmo, Spotify…) et celles ajoutées par HACS.").size(12.5).color(theme::faint())).wrap());
        ui.add_space(14.0);
        if ui.add(widgets::primary_button("Installer le module", theme::accent()).min_size(vec2(ui.available_width(), 40.0))).clicked() {
            self.ha_do(Do::Install, false);
        }
    }

    /// Recherche dans le catalogue ; sans recherche : ce qui est trouvé, puis ce qui est ajouté.
    fn ha_choose(&mut self, ui: &mut Ui, a: &mut HaAdd) {
        let total = self.ha.catalog.as_ref().and_then(|c| c.as_ref().ok()).map(|c| c.len());
        let hint = total.map(|n| format!("Chercher parmi {n} intégrations : Hue, Sonos, Shelly…")).unwrap_or_else(|| "Lecture du catalogue…".into());
        ui.add(egui::TextEdit::singleline(&mut a.query).hint_text(hint).desired_width(ui.available_width()).margin(Margin::symmetric(12, 9)));
        ui.add_space(8.0);
        let mut open = None;
        if !a.query.trim().is_empty() {
            match &self.ha.catalog {
                None => {
                    ui.spinner();
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).color(theme::crit()));
                }
                Some(Ok(list)) => {
                    let hits = matches(list, &a.query);
                    if hits.is_empty() {
                        ui.label(RichText::new(format!("Rien pour « {} ». Essaie le nom de la marque.", a.query.trim())).color(theme::muted()));
                    }
                    for i in hits.iter().take(30) {
                        let (note, can) = remark(i);
                        let brand = if i.brand.is_empty() || plain(&i.name).contains(&plain(&i.brand)) { String::new() } else { format!("{}. ", i.brand) };
                        if line(ui, &i.name, &format!("{brand}{note}"), if can { "Ajouter" } else { "" }, can) {
                            open = Some(HaOpen::Add { domain: i.domain.clone() });
                        }
                    }
                    if hits.len() > 30 {
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("Et {} autres : précise la recherche.", hits.len() - 30)).size(12.5).color(theme::faint()));
                    }
                }
            }
        } else {
            self.ha_update_panel(ui);
            let found = self.ha.view.found.clone();
            widgets::section_title(ui, "Trouvés sur ton réseau", None);
            if found.is_empty() {
                ui.label(RichText::new("Rien pour l'instant : les appareils s'annoncent en quelques minutes.").size(13.0).color(theme::faint()));
            }
            for f in &found {
                let detail = if f.host.is_empty() { f.integration.clone() } else { format!("{}, à l'adresse {}", f.integration, f.host) };
                if line(ui, &f.name, &detail, "Ajouter", true) {
                    open = Some(HaOpen::Found { key: f.key.clone() });
                }
            }
            ui.add_space(14.0);
            let entries: Vec<HaEntry> = self.ha.view.entries.clone();
            if !entries.is_empty() {
                widgets::section_title(ui, "Ajoutées", None);
            }
            for e in &entries {
                if let Some(o) = self.ha_entry_ui(ui, e) {
                    open = Some(o);
                }
            }
            ui.add_space(16.0);
            self.ha_module_ui(ui);
        }
        if let Some(o) = open {
            self.ha_open_form(o);
        }
    }

    /// Mise à jour en cours, proposée, ou qui n'a pas abouti. Rien à dire : rien.
    fn ha_update_panel(&mut self, ui: &mut Ui) {
        let u = self.ha.view.update.clone();
        let offer = u.version.clone().filter(|_| !u.refused || u.error.is_some());
        if u.step.is_none() && offer.is_none() && u.error.is_none() && u.broken.is_empty() {
            return;
        }
        let bad = u.step.is_none() && (u.error.is_some() || !u.broken.is_empty());
        let color = if bad { theme::warn() } else { theme::accent() };
        let mut go = None;
        egui::Frame::new().fill(theme::alpha(color, 0.12)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(14, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let small = |ui: &mut Ui, text: String| ui.add(Label::new(RichText::new(text).size(13.0).color(theme::muted())).wrap());
            if let Some(step) = &u.step {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add(Label::new(RichText::new(step).strong()).truncate());
                });
                small(ui, "Tes appareils restent commandables, sauf un court instant au changement de version. Tu peux fermer cette fenêtre.".into());
                return;
            }
            match (&u.error, &offer) {
                (Some(e), _) => _ = ui.add(Label::new(RichText::new(e).strong()).wrap()),
                (None, Some(v)) => _ = ui.label(RichText::new(format!("La version {v} est disponible")).strong()),
                (None, None) => _ = ui.label(RichText::new("Depuis la mise à jour, une partie ne marche plus").strong()),
            }
            for b in &u.broken {
                small(ui, format!("{} : {}", b.name, b.why));
            }
            let Some(v) = offer else { return };
            if u.error.is_none() {
                small(ui, "HomeSmart l'essaie d'abord à part. Si une de tes intégrations ne marche plus avec elle, la version actuelle reste en place.".into());
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let force = !u.broken.is_empty();
                let text = if force { "Mettre à jour quand même" } else if u.error.is_some() { "Réessayer" } else { "Mettre à jour" };
                if ui.add(widgets::primary_button(text, theme::accent()).min_size(vec2(120.0, 34.0))).clicked() {
                    go = Some(Do::Update { version: v.clone(), force });
                }
                if let Some(page) = u.page.as_ref().filter(|p| p.starts_with("https://github.com/")) {
                    if ui.add(egui::Button::new("Voir les nouveautés").min_size(vec2(0.0, 34.0))).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(page));
                    }
                }
            });
        });
        ui.add_space(12.0);
        if let Some(what) = go {
            self.ha_do(what, false);
        }
    }

    /// Le module lui-même : sa version, ses mises à jour, son retrait.
    fn ha_module_ui(&mut self, ui: &mut Ui) {
        let u = self.ha.view.update.clone();
        widgets::section_title(ui, "Le module", None);
        let version = self.ha.view.version.clone().unwrap_or_else(|| HA_VERSION.into());
        let mut text = format!("Home Assistant {version}.");
        match (&u.version, &u.checked) {
            (Some(v), _) if u.refused => text += &format!(" La version {v} a été essayée, puis annulée."),
            (None, Some(at)) => text += &format!(" Rien de plus récent le {}.", ha::when(at)),
            _ => {}
        }
        if let Some(v) = &u.later {
            text += &format!(" La version {v} demande un HomeSmart plus récent.");
        }
        ui.add(Label::new(RichText::new(text).size(13.0).color(theme::muted())).wrap());
        if u.step.is_some() {
            return;
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            match &u.version {
                Some(v) if u.refused && u.error.is_none() => {
                    if ui.small_button(format!("Réessayer la version {v}")).clicked() {
                        self.ha_do(Do::Update { version: v.clone(), force: false }, false);
                    }
                }
                Some(_) => {}
                None => {
                    if ui.small_button("Vérifier les mises à jour").clicked() {
                        self.ha_do(Do::CheckUpdate, false);
                    }
                }
            }
            if let Some(v) = &u.previous {
                if ui.small_button(format!("Revenir à la version {v}…")).clicked() {
                    self.ha_ask_rollback(v);
                }
            }
            if ui.small_button("Retirer le module…").clicked() {
                self.ha_ask_remove_module();
            }
        });
    }

    /// Une intégration ajoutée : son état, ses appareils (même retirés de l'accueil), ses réglages.
    fn ha_entry_ui(&mut self, ui: &mut Ui, e: &HaEntry) -> Option<HaOpen> {
        let mine: Vec<(String, String, bool)> = self.ha.devices.iter().filter(|d| d.entry == e.id).map(|d| (d.id.clone(), d.name.clone(), d.hidden)).collect();
        let count = match mine.len() {
            0 => "aucun appareil".to_string(),
            1 => "1 appareil".to_string(),
            n => format!("{n} appareils"),
        };
        let mut open = None;
        let title = if e.title == e.integration { e.title.clone() } else { format!("{} ({})", e.title, e.integration) };
        egui::CollapsingHeader::new(RichText::new(format!("{title}, {count}")).size(14.5)).id_salt(("ha-entry", &e.id)).show(ui, |ui| {
            for (id, name, hidden) in &mine {
                if line(ui, name, if *hidden { "Retiré de l'accueil" } else { "" }, "Ouvrir", true) {
                    self.view = super::View::Devices;
                    self.select(id);
                }
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if e.options && ui.button("Réglages").clicked() {
                    open = Some(HaOpen::Options { entry: e.id.clone() });
                }
                if e.reconfigure && ui.button("Adresse ou compte").clicked() {
                    open = Some(HaOpen::Reconfigure { entry: e.id.clone() });
                }
                for add in &e.adds {
                    if ui.button(&add.l).clicked() {
                        open = Some(HaOpen::Subentry { entry: e.id.clone(), what: ha::shown(&add.v) });
                    }
                }
                if ui.button("Relancer").clicked() {
                    self.ha_do(Do::ReloadEntry { entry: e.id.clone() }, false);
                }
                if ui.button(RichText::new("Retirer…").color(theme::crit())).clicked() {
                    self.ha_ask_remove(e);
                }
            });
        });
        if e.reauth.is_some() || !e.problem.is_empty() {
            ui.horizontal(|ui| {
                let text = if e.reauth.is_some() { "Demande à être reconnectée." } else { e.problem.as_str() };
                ui.label(RichText::new(text).size(13.0).color(theme::warn()));
                if e.reauth.is_some() && ui.small_button("Reconnecter").clicked() {
                    open = Some(HaOpen::Reauth { entry: e.id.clone() });
                }
            });
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(domain: &str, name: &str, brand: &str) -> HaIntegration {
        HaIntegration { domain: domain.into(), name: name.into(), brand: brand.into(), ..Default::default() }
    }

    #[test]
    fn the_search_puts_the_closest_first_and_ignores_accents() {
        let list = [i("met", "Météo (Met.no)", ""), i("hue_ble", "Philips Hue BLE", "Philips"), i("hue", "Hue", "Philips"), i("elgato", "Elgato Light", "Elgato")];
        let names = |q: &str| matches(&list, q).iter().map(|i| i.domain.clone()).collect::<Vec<_>>();
        assert_eq!(names("hue"), ["hue", "hue_ble"]);
        assert_eq!(names("METEO"), ["met"]);
        assert_eq!(names("philips"), ["hue_ble", "hue"]);
        assert!(names("rien du tout").is_empty());
    }

    #[test]
    fn a_duration_is_read_in_all_its_forms() {
        assert_eq!(duration_of(&json!({ "hours": 1, "minutes": 5 })), [1, 5, 0]);
        assert_eq!(duration_of(&json!("0:00:30")), [0, 0, 30]);
        assert_eq!(duration_of(&json!(3725)), [1, 2, 5]);
        assert_eq!(duration_of(&Value::Null), [0, 0, 0]);
    }

    #[test]
    fn a_browser_login_cannot_be_added() {
        let web = HaIntegration { browser: true, ..i("netatmo", "Netatmo", "Netatmo") };
        assert!(!remark(&web).1);
        let own = HaIntegration { native: Some("Freebox".into()), ..i("freebox", "Freebox", "Free") };
        assert!(remark(&own).0.contains("déjà") && remark(&own).1);
    }
}
