//! Résumé des appareils pour les clients légers (app mobile) : l'état déjà interprété (type,
//! sorties marche/arrêt, mesures, luminosité, volet), avec les mêmes règles que l'interface de
//! bureau. La connaissance des DP Tuya reste dans `kinds` : aucun client ne la recopie.

use super::DeviceView;
use crate::kinds::{self, fr, Kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Famille d'appareil, pour choisir les commandes à montrer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BriefKind {
    Plug,
    Switch,
    Light,
    Cover,
    Vacuum,
    Generic,
}

/// Une sortie marche/arrêt (prise, chaque sortie d'une multiprise, lumière).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Output {
    pub dp: String,
    pub label: String,
    pub on: bool,
}

/// Réglage numérique brut (luminosité) : le client envoie une valeur entre `min` et `max`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Range {
    pub dp: String,
    pub value: f64,
    pub min: f64,
    pub max: f64,
}

/// Volet : commande `open` / `stop` / `close` sur `dp`, position en %.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Cover {
    pub dp: String,
    /// Dernière commande reçue (`open`, `close`, `stop`…).
    pub state: Option<String>,
    /// Position actuelle (0 fermé, 100 ouvert).
    pub position: Option<f64>,
    /// DP de la position voulue, si l'appareil en a un.
    pub position_dp: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DeviceBrief {
    pub id: String,
    pub name: String,
    pub room: Option<String>,
    pub kind: BriefKind,
    /// « Prise », « Multiprise », « Lumière »…
    pub kind_label: String,
    pub online: bool,
    pub error: Option<String>,
    /// Une ligne d'état : « 125,3 W », « Éteinte », « 2 / 4 sorties allumées », « Ouvert à 40 % ».
    pub summary: String,
    pub on: bool,
    pub outputs: Vec<Output>,
    pub power_w: Option<f64>,
    pub current_a: Option<f64>,
    pub voltage_v: Option<f64>,
    /// Consommation depuis minuit (Wh).
    pub today_wh: Option<f64>,
    pub brightness: Option<Range>,
    pub cover: Option<Cover>,
    pub countdown_left: Option<u64>,
    pub on_for_s: Option<u64>,
    pub faults: Vec<String>,
    /// Cette prise alimente le PC du serveur : le client demande confirmation avant de la couper.
    pub powers_pc: bool,
    /// Garde-fou « confirmation avant d'allumer » actif.
    pub confirm_on: bool,
}

fn flag(d: &DeviceView, dp: &str) -> Option<bool> {
    d.dps.get(dp).and_then(Value::as_bool)
}

fn num(d: &DeviceView, dp: &str) -> Option<f64> {
    d.dps.get(dp).and_then(Value::as_f64)
}

fn text(d: &DeviceView, dp: &str) -> Option<String> {
    d.dps.get(dp).and_then(Value::as_str).map(str::to_string)
}

/// Borne `key` (`min` / `max`) du schéma d'un DP numérique.
fn schema_bound(d: &DeviceView, dp: &str, key: &str) -> Option<f64> {
    d.schema.get(dp)?.get("values")?.get(key)?.as_f64()
}

/// Mesures disponibles : prise avec mesure, ou DP 19 déclaré « cur_power » par le schéma.
fn metering(d: &DeviceView, kind: &Kind) -> bool {
    matches!(kind, Kind::Plug { metering: true }) || kinds::code_of(&d.schema, "19") == Some("cur_power")
}

/// Résumé d'un appareil ; `today_wh` : sa consommation du jour (historique d'énergie).
pub fn brief_of(d: &DeviceView, today_wh: Option<f64>) -> DeviceBrief {
    let kind = kinds::detect(d.kind.as_deref(), &d.dps);
    let family = match &kind {
        Kind::Plug { .. } => BriefKind::Plug,
        Kind::Switch { .. } => BriefKind::Switch,
        Kind::LightV1 | Kind::LightV2 => BriefKind::Light,
        Kind::Cover => BriefKind::Cover,
        Kind::Vacuum => BriefKind::Vacuum,
        Kind::Generic => BriefKind::Generic,
    };
    let outputs: Vec<Output> = match &kind {
        Kind::Switch { gangs } => gangs
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let label = kinds::code_of(&d.schema, g).map(kinds::label_for_code).unwrap_or_else(|| format!("Sortie {}", i + 1));
                let label = if label == "Marche" { format!("Sortie {}", i + 1) } else { label };
                Output { dp: g.clone(), label, on: flag(d, g).unwrap_or(false) }
            })
            .collect(),
        _ => kind.switch_dp(&d.dps).map(|dp| vec![Output { on: flag(d, &dp).unwrap_or(false), dp, label: "Marche".into() }]).unwrap_or_default(),
    };
    let position = num(d, "3").or_else(|| num(d, "2"));
    let on = match &kind {
        Kind::Cover => position.unwrap_or(0.0) > 0.0,
        _ => outputs.iter().any(|o| o.on),
    };
    let measured = metering(d, &kind);
    let power_w = measured.then(|| kinds::power_w(&d.dps, &d.schema)).flatten();
    let brightness = match &kind {
        Kind::LightV2 | Kind::LightV1 => {
            let (dp, lo, hi) = if kind == Kind::LightV2 { ("22", 10.0, 1000.0) } else { ("3", 25.0, 255.0) };
            num(d, dp).map(|value| Range { dp: dp.into(), value, min: schema_bound(d, dp, "min").unwrap_or(lo), max: schema_bound(d, dp, "max").unwrap_or(hi) })
        }
        _ => None,
    };
    let cover = (kind == Kind::Cover).then(|| Cover { dp: "1".into(), state: text(d, "1"), position, position_dp: d.dps.contains_key("2").then(|| "2".to_string()) });
    let summary = if !d.online {
        d.error.clone().unwrap_or_else(|| "Connexion…".into())
    } else {
        match &kind {
            Kind::LightV2 | Kind::LightV1 if !on => "Éteinte".into(),
            Kind::LightV2 | Kind::LightV1 => {
                let mode_dp = if kind == Kind::LightV2 { "21" } else { "2" };
                match (text(d, mode_dp).as_deref(), &brightness) {
                    (Some("colour"), _) => "Couleur".into(),
                    (_, Some(b)) => format!("Luminosité {:.0} %", ((b.value - b.min) / (b.max - b.min).max(1.0) * 100.0).round().clamp(1.0, 100.0)),
                    _ => "Allumée".into(),
                }
            }
            Kind::Plug { .. } => match power_w {
                Some(w) if on || w > 0.0 => format!("{} W", fr(w, 1)),
                _ if on => "Allumée".into(),
                _ => "Éteinte".into(),
            },
            Kind::Switch { gangs } => format!("{} / {} sorties allumées", outputs.iter().filter(|o| o.on).count(), gangs.len()),
            Kind::Cover => match position {
                Some(p) if p > 0.0 => format!("Ouvert à {p:.0} %"),
                _ => "Fermé".into(),
            },
            Kind::Vacuum => crate::vacuum::tuya::status(&d.dps, &d.schema).summary(),
            Kind::Generic if outputs.is_empty() => String::new(),
            Kind::Generic => (if on { "Allumé" } else { "Éteint" }).into(),
        }
    };
    DeviceBrief {
        id: d.id.clone(),
        name: d.name.clone(),
        room: d.room.clone().filter(|r| !r.trim().is_empty()),
        kind: family,
        kind_label: kind.label().into(),
        online: d.online,
        error: d.error.clone(),
        summary,
        on,
        outputs,
        power_w,
        current_a: measured.then(|| num(d, "18").map(|ma| ma / 1000.0)).flatten(),
        voltage_v: kinds::voltage_v(&d.dps, &d.schema),
        today_wh: if measured { today_wh } else { None },
        brightness,
        cover,
        countdown_left: d.countdown_left,
        on_for_s: d.on_for_s,
        faults: d.faults.clone(),
        powers_pc: d.powers_pc,
        confirm_on: d.safety.enabled && d.safety.confirm_on,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};

    fn view(kind: Option<&str>, dps: Value, schema: Value) -> DeviceView {
        DeviceView {
            id: "d1".into(),
            name: "Essai".into(),
            room: Some("Salon".into()),
            kind: kind.map(str::to_string),
            ip: None,
            version: None,
            online: true,
            error: None,
            updated: 0,
            latency_ms: None,
            dps: dps.as_object().cloned().unwrap_or_default(),
            schema: schema.as_object().cloned().unwrap_or_else(Map::new),
            safety: Default::default(),
            countdown_left: None,
            on_for_s: None,
            faults: Vec::new(),
            powers_pc: false,
        }
    }

    #[test]
    fn metering_plug() {
        let d = view(Some("plug"), json!({"1": true, "18": 545, "19": 1253, "20": 2301}), json!({}));
        let b = brief_of(&d, Some(812.0));
        assert_eq!(b.kind, BriefKind::Plug);
        assert_eq!(b.outputs, vec![Output { dp: "1".into(), label: "Marche".into(), on: true }]);
        assert_eq!(b.power_w, Some(125.3));
        assert_eq!(b.current_a, Some(0.545));
        assert_eq!(b.voltage_v, Some(230.1));
        assert_eq!(b.today_wh, Some(812.0));
        assert_eq!(b.summary, "125,3 W");
        assert!(b.on);
        let off = brief_of(&view(Some("plug"), json!({"1": false, "18": 0, "19": 0, "20": 2301}), json!({})), None);
        assert_eq!(off.summary, "Éteinte");
    }

    #[test]
    fn power_strip_outputs() {
        let d = view(Some("switch"), json!({"1": true, "2": false, "3": true, "7": false}), json!({"7": {"code": "switch_usb1"}}));
        let b = brief_of(&d, Some(10.0));
        assert_eq!(b.kind, BriefKind::Switch);
        let labels: Vec<&str> = b.outputs.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels[..3], ["Sortie 1", "Sortie 2", "Sortie 3"]);
        assert_eq!(b.outputs.len(), 4);
        assert_eq!(b.summary, "2 / 4 sorties allumées");
        assert_eq!(b.today_wh, None, "sans mesure, pas de consommation");
    }

    #[test]
    fn light_and_cover() {
        let l = brief_of(&view(Some("light"), json!({"20": true, "21": "white", "22": 505}), json!({})), None);
        assert_eq!(l.kind, BriefKind::Light);
        assert_eq!(l.outputs[0].dp, "20");
        assert_eq!(l.brightness, Some(Range { dp: "22".into(), value: 505.0, min: 10.0, max: 1000.0 }));
        assert_eq!(l.summary, "Luminosité 50 %");
        let c = brief_of(&view(Some("cover"), json!({"1": "open", "2": 40, "3": 40}), json!({})), None);
        assert_eq!(c.kind, BriefKind::Cover);
        assert!(c.outputs.is_empty());
        assert_eq!(c.cover.as_ref().map(|c| (c.position, c.position_dp.clone())), Some((Some(40.0), Some("2".into()))));
        assert_eq!(c.summary, "Ouvert à 40 %");
    }

    #[test]
    fn safety_and_offline() {
        let mut d = view(Some("plug"), json!({"1": false}), json!({}));
        d.safety.enabled = true;
        d.safety.confirm_on = true;
        d.powers_pc = true;
        d.online = false;
        d.error = Some("injoignable".into());
        let b = brief_of(&d, None);
        assert!(b.confirm_on && b.powers_pc);
        assert_eq!(b.summary, "injoignable");
        d.safety.enabled = false;
        assert!(!brief_of(&d, None).confirm_on, "garde-fou désactivé");
    }
}
