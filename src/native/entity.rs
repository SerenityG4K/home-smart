//! De quoi décrire un appareil avec le modèle commun (`crate::ha`), pour tous les protocoles natifs :
//! commandes, mesures en clair, et résumé de la tuile. Mêmes règles que l'hôte Python (`host.py`).

use crate::ha::{HaControl, HaDevice, HaEntity, HaOption};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Nombre en français, sans zéros inutiles : 21,5 ; 230.
pub fn num(v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    if matches!(s, "-0" | "") { "0".into() } else { s.replace('.', ",") }
}

/// Un nombre JSON, entier quand il l'est.
pub fn value(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 { json!(v as i64) } else { json!((v * 1e4).round() / 1e4) }
}

// ---- Commandes -------------------------------------------------------------------------------

pub fn control(key: &str, kind: &str, label: &str, value: Value) -> HaControl {
    HaControl { key: key.into(), kind: kind.into(), label: label.into(), value, ..Default::default() }
}

/// Marche/arrêt de l'appareil.
pub fn onoff(on: Option<bool>) -> HaControl {
    HaControl { power: true, ..control("on", "switch", "Allumé", on.map_or(Value::Null, Value::Bool)) }
}

pub fn switch(key: &str, label: &str, on: Option<bool>) -> HaControl {
    control(key, "switch", label, on.map_or(Value::Null, Value::Bool))
}

pub fn button(key: &str, label: &str) -> HaControl {
    control(key, "button", label, Value::Null)
}

/// Curseur. Ses bornes viennent souvent de l'appareil : elles sont remises dans l'ordre, et un pas ou
/// une borne sans queue ni tête est remplacé.
pub fn range(key: &str, label: &str, v: Option<f64>, (min, max, step): (f64, f64, f64), unit: &str) -> HaControl {
    let sane = |v: f64, usual: f64| if v.is_finite() { v.clamp(-1e12, 1e12) } else { usual };
    let (a, b) = (sane(min, 0.0), sane(max, 100.0));
    let (min, max) = (a.min(b), if a == b { a + 1.0 } else { a.max(b) });
    let step = if step.is_finite() && step > 0.0 { step } else { 1.0 };
    let unit = Some(unit.to_string()).filter(|u| !u.is_empty());
    HaControl { min: Some(min), max: Some(max), step: Some(step), unit, ..control(key, "range", label, v.map_or(Value::Null, value)) }
}

pub fn choice<T: Into<Value> + Clone>(key: &str, label: &str, v: Option<T>, options: &[(T, &str)]) -> HaControl {
    let options = options.iter().map(|(v, l)| HaOption { v: v.clone().into(), l: l.to_string() }).collect();
    HaControl { options, ..control(key, "choice", label, v.map_or(Value::Null, Into::into)) }
}

/// Commande qui peut allumer l'appareil : elle respecte la protection « demander avant d'allumer ».
pub fn powers(c: HaControl) -> HaControl {
    HaControl { power: true, ..c }
}

pub fn asks(c: HaControl, question: &str) -> HaControl {
    HaControl { confirm: Some(question.into()), ..c }
}

// ---- Entités ---------------------------------------------------------------------------------

/// Une fonction de l'appareil ; le genre est le début de l'identifiant (`light.1`).
pub fn entity(id: &str, name: &str, controls: Vec<HaControl>) -> HaEntity {
    let kind = id.split('.').next().unwrap_or_default().to_string();
    HaEntity { id: id.into(), kind, name: name.into(), ok: true, controls, ..Default::default() }
}

pub fn state(e: HaEntity, state: &str, text: impl Into<String>) -> HaEntity {
    HaEntity { state: state.into(), text: text.into(), ..e }
}

pub fn on_text(on: Option<bool>) -> (&'static str, &'static str) {
    match on {
        Some(true) => ("on", "Allumé"),
        Some(false) => ("off", "Éteint"),
        None => ("unknown", "Inconnu"),
    }
}

/// Réglage de l'appareil.
pub fn config(e: HaEntity) -> HaEntity {
    HaEntity { cat: "config".into(), ..e }
}

pub fn diagnostic(e: HaEntity) -> HaEntity {
    HaEntity { cat: "diagnostic".into(), ..e }
}

/// Une grandeur mesurée : son genre, son nom, son unité, ses décimales.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measure {
    pub class: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
    pub digits: usize,
}

const fn m(class: &'static str, name: &'static str, unit: &'static str, digits: usize) -> Measure {
    Measure { class, name, unit, digits }
}

pub const TEMPERATURE: Measure = m("temperature", "Température", "°C", 1);
pub const HUMIDITY: Measure = m("humidity", "Humidité", "%", 0);
pub const PRESSURE: Measure = m("pressure", "Pression", "hPa", 0);
pub const LIGHT: Measure = m("illuminance", "Lumière", "lx", 0);
pub const CO2: Measure = m("carbon_dioxide", "CO₂", "ppm", 0);
pub const PM25: Measure = m("pm25", "Particules fines (PM2,5)", "µg/m³", 0);
pub const SOIL: Measure = m("moisture", "Humidité du sol", "%", 0);
pub const POWER: Measure = m("power", "Puissance", "W", 1);
pub const ENERGY: Measure = m("energy", "Énergie", "kWh", 2);
pub const VOLTAGE: Measure = m("voltage", "Tension", "V", 0);
pub const CURRENT: Measure = m("current", "Courant", "A", 2);
pub const BATTERY: Measure = m("battery", "Batterie", "%", 0);

pub fn sensor(id: &str, what: Measure, v: Option<f64>) -> HaEntity {
    let e = HaEntity { class: what.class.into(), ..entity(id, what.name, Vec::new()) };
    match v {
        Some(v) => state(e, &format!("{v:.*}", what.digits.max(1)), format!("{} {}", num(v, what.digits), what.unit)),
        None => state(e, "unknown", "Inconnu"),
    }
}

/// Un détecteur : genre, nom, texte au repos et en alerte.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detector {
    pub class: &'static str,
    pub name: &'static str,
    pub quiet: &'static str,
    pub active: &'static str,
}

const fn d(class: &'static str, name: &'static str, quiet: &'static str, active: &'static str) -> Detector {
    Detector { class, name, quiet, active }
}

pub const MOTION: Detector = d("motion", "Mouvement", "Aucun mouvement", "Mouvement détecté");
pub const PRESENCE: Detector = d("occupancy", "Présence", "Personne", "Présence détectée");
pub const OPENING: Detector = d("opening", "Ouverture", "Fermé", "Ouvert");
pub const SMOKE: Detector = d("smoke", "Fumée", "Pas de fumée", "Fumée détectée");
pub const LEAK: Detector = d("moisture", "Fuite d'eau", "Au sec", "Fuite détectée");
pub const GAS: Detector = d("gas", "Gaz", "Pas de gaz", "Gaz détecté");
pub const MONOXIDE: Detector = d("carbon_monoxide", "Monoxyde de carbone", "Rien d'anormal", "Monoxyde détecté");
pub const VIBRATION: Detector = d("vibration", "Vibration", "Immobile", "Vibration détectée");
pub const TAMPER: Detector = d("tamper", "Sabotage", "Intact", "Boîtier ouvert");
pub const ALARM: Detector = d("safety", "Alarme", "Rien d'anormal", "Alarme");
pub const LOW_BATTERY: Detector = d("battery", "Pile faible", "Pile bonne", "Pile à changer");

pub fn detector(id: &str, what: Detector, on: Option<bool>) -> HaEntity {
    let e = HaEntity { class: what.class.into(), ..entity(id, what.name, Vec::new()) };
    match on {
        Some(on) => state(e, if on { "on" } else { "off" }, if on { what.active } else { what.quiet }),
        None => state(e, "unknown", "Inconnu"),
    }
}

/// Dernière action d'un bouton ou d'une télécommande ; `at` : secondes Unix.
pub fn event(id: &str, name: &str, last: Option<(&str, u64)>) -> HaEntity {
    let e = entity(id, name, Vec::new());
    match last {
        Some((what, at)) => state(e, &at.to_string(), format!("{what}, {}", day_time(at))),
        None => state(e, "unknown", "Pas encore utilisé"),
    }
}

/// « le 26/12 à 18:04 » ; pas de « hier », qui ne le serait plus demain.
fn day_time(at: u64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(at as i64, 0).single().map(|t| t.format("le %d/%m à %H:%M").to_string()).unwrap_or_default()
}

/// Volet : ouverture en pour cent (100 : grand ouvert).
pub fn cover_text(position: Option<f64>) -> (&'static str, String) {
    match position {
        None => ("unknown", "Inconnu".into()),
        Some(p) if p <= 0.0 => ("closed", "Fermé".into()),
        Some(p) if p >= 100.0 => ("open", "Ouvert".into()),
        Some(p) => ("open", format!("Ouvert à {} %", num(p, 0))),
    }
}

// ---- Couleurs ----------------------------------------------------------------------------------

/// Teinte (0 à 360) et saturation (0 à 100) vers les coordonnées CIE (x, y).
pub fn hs_to_xy(h: f64, s: f64) -> (f64, f64) {
    let f = |n: f64| {
        let k = (n + h / 60.0).rem_euclid(6.0);
        1.0 - s / 100.0 * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    let lin = |c: f64| if c > 0.04045 { ((c + 0.055) / 1.055).powf(2.4) } else { c / 12.92 };
    let (r, g, b) = (lin(f(5.0)), lin(f(3.0)), lin(f(1.0)));
    let (x, y, z) = (0.4124 * r + 0.3576 * g + 0.1805 * b, 0.2126 * r + 0.7152 * g + 0.0722 * b, 0.0193 * r + 0.1192 * g + 0.9505 * b);
    let sum = x + y + z;
    (x / sum, y / sum)
}

pub fn xy_to_hs(x: f64, y: f64) -> (f64, f64) {
    if y <= 0.0 {
        return (0.0, 0.0);
    }
    let (cx, cz) = (x / y, (1.0 - x - y) / y);
    let rgb = [3.2406 * cx - 1.5372 - 0.4986 * cz, -0.9689 * cx + 1.8758 + 0.0415 * cz, 0.0557 * cx - 0.2040 + 1.0570 * cz].map(|c: f64| c.max(0.0));
    let top = rgb.iter().cloned().fold(1e-9, f64::max);
    let [r, g, b] = rgb.map(|c| c / top).map(|c| if c > 0.0031308 { 1.055 * c.powf(1.0 / 2.4) - 0.055 } else { 12.92 * c });
    rgb_to_hs([r, g, b])
}

/// Teinte et saturation vers rouge, vert, bleu (0 à 255), à pleine luminosité.
pub fn hs_to_rgb(h: f64, s: f64) -> [u8; 3] {
    let f = |n: f64| {
        let k = (n + h / 60.0).rem_euclid(6.0);
        ((1.0 - s / 100.0 * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u8
    };
    [f(5.0), f(3.0), f(1.0)]
}

pub fn rgb_to_hs(rgb: [f64; 3]) -> (f64, f64) {
    let [r, g, b] = rgb;
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let span = max - min;
    if span < 1e-6 {
        return (0.0, 0.0);
    }
    let h = if max == r { ((g - b) / span).rem_euclid(6.0) } else if max == g { (b - r) / span + 2.0 } else { (r - g) / span + 4.0 };
    ((h * 60.0).round() % 360.0, (span / max * 100.0).round())
}

/// La couleur demandée par un client : [teinte, saturation].
pub fn hs(v: &Value) -> Option<(f64, f64)> {
    let a = v.as_array()?;
    Some((a.first()?.as_f64()?.rem_euclid(360.0), a.get(1)?.as_f64()?.clamp(0.0, 100.0)))
}

// ---- Tuile -------------------------------------------------------------------------------------

/// Ordre d'importance : la première entité trouvée représente l'appareil.
const MAIN: [&str; 14] = ["climate", "light", "cover", "lock", "vacuum", "fan", "valve", "siren", "switch", "sensor", "binary_sensor", "event", "select", "number"];
const MEASURES: [&str; 10] = ["temperature", "humidity", "carbon_dioxide", "power", "energy", "pm25", "moisture", "illuminance", "pressure", "voltage"];

/// Choisit l'entité principale et calcule ce que montre la tuile.
pub fn finish(mut d: HaDevice) -> HaDevice {
    let rank = |e: &&HaEntity| MAIN.iter().position(|k| *k == e.kind).map(|i| (i, !e.whole));
    let best = d.entities.iter().filter(|e| e.cat.is_empty() && !e.disabled).filter_map(|e| Some((rank(&e)?, e.id.clone()))).min_by_key(|(r, _)| *r);
    d.main = best.map(|(_, id)| id).or_else(|| d.entities.first().map(|e| e.id.clone()));
    let Some(e) = d.main_entity().cloned() else {
        d.kind = "generic".into();
        return d;
    };
    d.kind = if e.kind == "switch" && e.class == "outlet" { "plug".into() } else { e.kind.clone() };
    let number = |k: &str| e.control(k).and_then(HaControl::number);
    let (mut on, mut level, mut text) = (e.control("on").and_then(|c| c.value.as_bool()), None, e.text.clone());
    match e.kind.as_str() {
        "light" | "fan" if on == Some(true) => {
            level = number(if e.kind == "light" { "brightness" } else { "speed" }).map(|v| v / 100.0);
            if let Some(l) = level {
                text = format!("{} %", num(l * 100.0, 0));
            }
        }
        "cover" | "valve" => {
            on = Some(matches!(e.state.as_str(), "open" | "opening"));
            level = number("position").map(|v| v / 100.0);
        }
        "climate" => {
            on = Some(e.state != "off" && e.state != "unknown");
            let now = d.entities.iter().find(|m| m.class == "temperature" && m.kind == "sensor" && m.state != "unknown").map(|m| m.text.clone());
            if let Some(now) = now {
                text = match number("target").filter(|_| on == Some(true)) {
                    Some(t) => format!("{now}, réglé sur {} °C", num(t, 1)),
                    None => now,
                };
            }
        }
        "lock" => on = Some(e.state == "unlocked"),
        "sensor" => {
            let mut all: Vec<&HaEntity> = d.entities.iter().filter(|m| m.kind == "sensor" && m.cat.is_empty() && m.state != "unknown" && MEASURES.contains(&m.class.as_str())).collect();
            all.sort_by_key(|m| MEASURES.iter().position(|c| *c == m.class));
            if !all.is_empty() {
                text = all.iter().take(2).map(|m| m.text.as_str()).collect::<Vec<_>>().join(", ");
            }
        }
        _ => {}
    }
    (d.on, d.level, d.summary) = (on, level, text);
    d
}

/// Un nom porté par plusieurs parties reçoit un numéro ; seule de son genre, une commande représente
/// l'appareil entier.
pub fn number(out: &mut [HaEntity]) {
    let names: Vec<(String, String)> = out.iter().map(|x| (x.kind.clone(), x.name.clone())).collect();
    let mains = out.iter().filter(|x| x.cat.is_empty() && !x.controls.is_empty()).count();
    let mut rank: BTreeMap<(String, String), usize> = BTreeMap::new();
    for x in out {
        let k = (x.kind.clone(), x.name.clone());
        if names.iter().filter(|n| **n == k).count() > 1 {
            let n = rank.entry(k).or_default();
            *n += 1;
            x.name = format!("{} {n}", x.name);
        } else if mains == 1 && x.cat.is_empty() && !x.controls.is_empty() {
            x.whole = true;
        }
    }
}

/// Nom courant d'un appareil, d'après ce qu'il fait.
pub fn plain_name(d: &HaDevice) -> Option<&'static str> {
    let class = d.main_entity().map(|m| m.class.clone()).unwrap_or_default();
    Some(match (d.kind.as_str(), class.as_str()) {
        ("light", _) => "Lampe",
        ("plug", _) => "Prise",
        ("switch", _) => "Interrupteur",
        ("cover", "garage") => "Porte de garage",
        ("cover", _) => "Volet",
        ("valve", _) => "Vanne",
        ("lock", _) => "Serrure",
        ("climate", _) => "Thermostat",
        ("fan", _) => "Ventilateur",
        ("siren", _) => "Sirène",
        ("event", _) => "Télécommande",
        ("binary_sensor", "opening") => "Capteur d'ouverture",
        ("binary_sensor", "motion" | "occupancy") => "Détecteur de mouvement",
        ("binary_sensor", "smoke") => "Détecteur de fumée",
        ("binary_sensor", "moisture") => "Détecteur de fuite",
        ("binary_sensor", "gas") => "Détecteur de gaz",
        ("binary_sensor", "carbon_monoxide") => "Détecteur de monoxyde de carbone",
        ("binary_sensor", _) => "Détecteur",
        ("sensor", "temperature") => "Capteur de température",
        ("sensor", "moisture") => "Capteur d'humidité du sol",
        ("sensor", "power" | "energy") => "Compteur",
        ("sensor", _) => "Capteur",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_well() {
        assert_eq!((num(21.50, 2), num(230.0, 0), num(100.0, 1), num(-0.01, 1)), ("21,5".into(), "230".into(), "100".into(), "0".into()));
        assert_eq!((value(3.0), value(2.5)), (json!(3), json!(2.5)));
    }

    #[test]
    fn sliders_always_have_usable_bounds() {
        let bounds = |b| {
            let c = range("x", "X", Some(1.0), b, "");
            (c.min.unwrap(), c.max.unwrap(), c.step.unwrap())
        };
        assert_eq!(bounds((5.0, 30.0, 0.5)), (5.0, 30.0, 0.5));
        assert_eq!(bounds((16650.0, 1100.0, 50.0)), (1100.0, 16650.0, 50.0));
        assert_eq!(bounds((f64::NAN, f64::INFINITY, 0.0)), (0.0, 100.0, 1.0));
        assert_eq!(bounds((7.0, 7.0, -1.0)), (7.0, 8.0, 1.0));
    }

    #[test]
    fn colours_survive_the_round_trip() {
        for h in [0.0, 30.0, 120.0, 200.0, 300.0] {
            for s in [40.0, 100.0] {
                let (x, y) = hs_to_xy(h, s);
                let (h2, s2) = xy_to_hs(x, y);
                assert!((h - h2).abs() < 3.0 && (s - s2).abs() < 3.0, "{h}/{s} → {x:.3},{y:.3} → {h2}/{s2}");
            }
        }
        // Blanc : le point D65.
        let (x, y) = hs_to_xy(0.0, 0.0);
        assert!((x - 0.3127).abs() < 0.001 && (y - 0.329).abs() < 0.001);
    }
}
