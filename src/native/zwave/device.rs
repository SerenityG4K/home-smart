//! Un appareil Z-Wave traduit en tuile et en commandes. La bibliothèque `zwave_host` décode les
//! mesures, interrupteurs et alertes ; les classes qu'elle laisse en octets (thermostat, serrure,
//! couleur, porte de garage, télécommande) sont lues ici.

use crate::ha::{HaDevice, HaEntity};
use crate::native::entity::{self as e, Detector, Measure};
use crate::native::{info, Protocol};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use zwave_cc::{Command, RawCommand};
use zwave_host::node::{Endpoint, InterviewStage, NodeRecord};
use zwave_host::{ValueId, ValueKind, ValueUpdate};

const SWITCH: u16 = 0x25;
pub const LEVEL: u16 = 0x26;
const DETECTOR: u16 = 0x30;
const SENSOR: u16 = 0x31;
const METER: u16 = 0x32;
pub const COLOR: u16 = 0x33;
pub const MODE: u16 = 0x40;
const ACTIVITY: u16 = 0x42;
pub const SETPOINT: u16 = 0x43;
const SCENE: u16 = 0x5B;
const LOCK: u16 = 0x62;
const GARAGE: u16 = 0x66;
const NOTICE: u16 = 0x71;
const BATTERY: u16 = 0x80;

/// Ce que HomeSmart retient d'un appareil ; le reste (`record`) vient de la bibliothèque.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Node {
    pub id: u16,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub seen: u64,
    /// Dernières valeurs : « partie/classe/grandeur ».
    #[serde(default)]
    pub values: BTreeMap<String, f64>,
    /// Dernière action de la télécommande.
    #[serde(default)]
    pub pressed: Option<(String, u64)>,
    /// Modes du thermostat, et composantes de couleur, lus à l'ajout.
    #[serde(default)]
    pub modes: Vec<u8>,
    #[serde(default)]
    pub colors: Vec<u8>,
    /// Le thermostat compte en degrés Fahrenheit.
    #[serde(default)]
    pub fahrenheit: bool,
    #[serde(skip)]
    pub online: bool,
    /// Une commande attend son réveil.
    #[serde(skip)]
    pub waiting: bool,
    #[serde(skip)]
    pub record: NodeRecord,
}

/// Une étape d'une commande.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Value(ValueId, ValueKind),
    Raw(u8, Command),
}

pub fn raw(cc: u16, command: u8, payload: &[u8]) -> Command {
    // Les classes connues de la bibliothèque sont remises dans sa forme à elle.
    let bytes = [&[cc as u8, command], payload].concat();
    Command::parse(&bytes).unwrap_or(Command::Unknown(RawCommand { cc, command, payload: payload.to_vec() }))
}

fn key(ep: u8, cc: u16, what: &str) -> String {
    format!("{ep}/{cc:02x}/{what}")
}

/// Modes d'un thermostat : numéro, nom commun, nom affiché, consigne qui va avec.
const MODES: [(u8, &str, &str, u8); 8] = [
    (0, "off", "Éteint", 1),
    (1, "heat", "Chauffage", 1),
    (2, "cool", "Climatisation", 2),
    (3, "auto", "Automatique", 1),
    (6, "fan_only", "Ventilation", 1),
    (8, "dry", "Déshumidification", 1),
    (11, "eco", "Éco", 11),
    (15, "boost", "À fond", 1),
];

impl Node {
    pub fn new(record: NodeRecord) -> Self {
        Node { id: record.id, record, ..Default::default() }
    }

    pub fn ready(&self) -> bool {
        self.record.stage >= InterviewStage::CommandClasses
    }

    pub fn sleeping(&self) -> bool {
        self.record.protocol.sleeping()
    }

    pub fn device_id(home: u32, id: u16) -> String {
        format!("{}{home:08x}-{id}", Protocol::Zwave.prefix())
    }

    fn get(&self, ep: u8, cc: u16, what: &str) -> Option<f64> {
        self.values.get(&key(ep, cc, what)).copied()
    }

    // ---- Ce qu'il dit --------------------------------------------------------------------------

    pub fn learn(&mut self, u: &ValueUpdate) {
        let (ep, cc) = (u.id.endpoint, u.id.cc);
        let v = match &u.value {
            ValueKind::Bool(b) => f64::from(u8::from(*b)),
            ValueKind::Level(l) => f64::from(*l),
            ValueKind::State { id, .. } => f64::from(*id),
            // Tout est gardé dans l'unité affichée.
            ValueKind::Number(n) => match u.unit {
                Some("°F") => (n - 32.0) / 1.8,
                Some("kPa") => n * 10.0,
                Some("inHg") => n * 33.8639,
                Some("mV" | "mA") => n / 1000.0,
                _ => *n,
            },
        };
        // « Fin d'alerte » sans dire laquelle : toutes celles de ce genre.
        if let (NOTICE, true, Some(family)) = (cc, v == 0.0, u.id.property.strip_suffix("_event")) {
            let start = key(ep, cc, family);
            self.values.iter_mut().filter(|(k, _)| k.starts_with(&start)).for_each(|(_, v)| *v = 0.0);
            return;
        }
        // Une lumière « rallumée comme avant » dira son vrai niveau juste après.
        self.values.insert(key(ep, cc, &u.id.property), v);
    }

    /// Une classe que la bibliothèque laisse en octets. Rend une action de télécommande, à noter.
    pub fn learn_raw(&mut self, ep: u8, c: &RawCommand, now: u64) -> Option<String> {
        let p = c.payload.as_slice();
        let mut put = |cc: u16, what: &str, v: f64| {
            self.values.insert(key(ep, cc, what), v);
        };
        match (c.cc, c.command, p) {
            (MODE, 0x03, [m, ..]) => put(MODE, "mode", f64::from(m & 0x1F)),
            (MODE, 0x05, mask) => self.modes = zwave_cc::decode_bitmask(mask, 0).into_iter().map(|m| m as u8).collect(),
            (ACTIVITY, 0x03, [s, ..]) => put(ACTIVITY, "state", f64::from(s & 0x0F)),
            (SETPOINT, 0x03, [kind, how, rest @ ..]) => {
                let v = decimal(*how, rest)?;
                let f = how >> 3 & 3 == 1;
                put(SETPOINT, &(kind & 0x0F).to_string(), if f { (v - 32.0) / 1.8 } else { v });
                self.fahrenheit = f;
            }
            (LOCK, 0x03, [m, ..]) => put(LOCK, "mode", f64::from(*m)),
            (GARAGE, 0x03, [s, ..]) => put(GARAGE, "state", f64::from(*s)),
            (COLOR, 0x02, mask) => self.colors = zwave_cc::decode_bitmask(mask, 0).into_iter().map(|m| m as u8).collect(),
            (COLOR, 0x04, [part, v, ..]) => put(COLOR, &part.to_string(), f64::from(*v)),
            (SCENE, 0x03, [_, how, scene, ..]) => {
                let how = match how & 0x07 {
                    0 => "appui simple",
                    1 => "relâché",
                    2 => "appui long",
                    3 => "appui double",
                    4 => "appui triple",
                    5 => "quatre appuis",
                    _ => "cinq appuis",
                };
                // Un appui long se répète tant que le bouton est tenu : le dire une fois.
                let text = format!("Bouton {scene}, {how}");
                let again = how == "appui long" && self.pressed.as_ref().is_some_and(|(t, at)| *t == text && now.saturating_sub(*at) < 3);
                self.pressed = Some((text.clone(), now));
                return (!again).then_some(text);
            }
            _ => {}
        }
        None
    }

    // ---- Tuile et commandes --------------------------------------------------------------------

    pub fn card(&self, home: u32) -> HaDevice {
        let r = &self.record;
        let d = HaDevice {
            id: Self::device_id(home, self.id),
            entry: Protocol::Zwave.id().into(),
            domain: Protocol::Zwave.id().into(),
            integration: Protocol::Zwave.name().into(),
            name: if self.label.is_empty() { format!("Nouvel appareil Z-Wave ({})", self.id) } else { self.label.clone() },
            maker: r.manufacturer.and_then(|m| maker(m.manufacturer_id)).unwrap_or_default().into(),
            model: r.manufacturer.map(|m| format!("{:04X}-{:04X}", m.product_type, m.product_id)).unwrap_or_default(),
            version: r.firmware.clone().unwrap_or_default(),
            online: self.online,
            entities: self.entities(),
            ..Default::default()
        };
        if self.ready() {
            let mut d = d;
            if let Some(x) = d.entities.iter_mut().find(|x| self.waiting && !x.controls.is_empty()) {
                x.info.push(info("Commande", "Envoyée à son prochain réveil"));
            }
            return e::finish(d);
        }
        let text = if self.sleeping() { "Pas encore reconnu : réveille-le en appuyant sur son bouton" } else { "Lecture de ses fonctions…" };
        HaDevice { kind: "generic".into(), summary: text.into(), entities: Vec::new(), ..d }
    }

    pub fn plain_name(&self) -> &'static str {
        e::plain_name(&self.card(0)).unwrap_or("Appareil Z-Wave")
    }

    /// Parties de l'appareil qui ont cette classe. L'ensemble (0) répète ce que font ses parties :
    /// il ne compte que si aucune ne l'a.
    fn with(&self, cc: u16) -> Vec<(u8, &Endpoint)> {
        let all: Vec<(u8, &Endpoint)> = self.record.endpoints.iter().filter(|(_, x)| x.supports(cc)).map(|(n, x)| (*n, x)).collect();
        if all.iter().any(|(n, _)| *n > 0) { all.into_iter().filter(|(n, _)| *n > 0).collect() } else { all }
    }

    fn class(&self, ep: u8) -> (u8, u8) {
        let p = &self.record.protocol;
        self.record.endpoints.get(&ep).filter(|x| ep > 0 && x.generic != 0).map_or((p.generic, p.specific), |x| (x.generic, x.specific))
    }

    fn is_cover(&self, ep: u8) -> bool {
        matches!(self.class(ep), (0x11, 3 | 5 | 6 | 7) | (0x09, _))
    }

    fn entities(&self) -> Vec<HaEntity> {
        let mut out = Vec::new();
        for (ep, _) in self.with(LEVEL) {
            out.push(match self.class(ep) {
                _ if self.is_cover(ep) => self.cover(ep),
                (0x11, 8) => self.fan(ep),
                _ => self.light(ep),
            });
        }
        for (ep, x) in self.with(SWITCH) {
            if !x.supports(LEVEL) && !x.supports(MODE) {
                out.push(self.switch(ep));
            }
        }
        self.with(GARAGE).into_iter().for_each(|(ep, _)| out.push(self.garage(ep)));
        self.with(LOCK).into_iter().for_each(|(ep, _)| out.push(self.lock(ep)));
        let heat = if self.with(SETPOINT).is_empty() { MODE } else { SETPOINT };
        self.with(heat).into_iter().for_each(|(ep, _)| out.push(self.climate(ep)));
        if !self.with(SCENE).is_empty() {
            let last = self.pressed.as_ref().map(|(t, at)| (t.as_str(), *at));
            let button = e::event("event.0", "Bouton", last);
            // Un module encastré a aussi des « scènes » ; son bouton n'est alors qu'un détail.
            out.push(if out.is_empty() { button } else { e::diagnostic(button) });
        }
        self.sensors(&mut out);
        e::number(&mut out);
        out
    }

    /// Niveau en pour cent : Z-Wave va de 0 à 99, 255 voulant dire « allumé comme avant ».
    fn percent(&self, ep: u8) -> Option<f64> {
        self.get(ep, LEVEL, "current").map(|v| if v >= 99.0 { 100.0 } else { v })
    }

    fn light(&self, ep: u8) -> HaEntity {
        let level = self.percent(ep);
        let on = level.map(|l| l > 0.0);
        let mut c = vec![e::onoff(on), e::powers(e::range("brightness", "Luminosité", level, (1.0, 100.0, 1.0), "%"))];
        let part = |n: u8| self.get(ep, COLOR, &n.to_string());
        let rgb = [2, 3, 4].map(|n| part(n).unwrap_or(0.0));
        let coloured = rgb.iter().any(|v| *v > 0.0);
        if [0, 1].iter().all(|n| self.colors.contains(n)) {
            let now = match (part(0), part(1)) {
                (Some(w), Some(c)) if w + c > 0.0 && !coloured => Some(((2700.0 + 3800.0 * c / (w + c)) / 50.0).round() * 50.0),
                _ => None,
            };
            let mut w = e::powers(e::range("temperature", "Température de blanc", now, (2700.0, 6500.0, 50.0), "K"));
            w.style = Some("white".into());
            c.push(w);
        }
        if [2, 3, 4].iter().all(|n| self.colors.contains(n)) {
            let (h, s) = e::rgb_to_hs(rgb);
            c.push(e::powers(e::control("color", "color", "Couleur", if coloured { json!([h, s]) } else { Value::Null })));
        }
        let (s, t) = e::on_text(on);
        e::state(e::entity(&format!("light.{ep}"), "Lumière", c), s, t)
    }

    fn fan(&self, ep: u8) -> HaEntity {
        let level = self.percent(ep);
        let on = level.map(|l| l > 0.0);
        let c = vec![e::onoff(on), e::powers(e::range("speed", "Vitesse", level, (1.0, 100.0, 1.0), "%"))];
        let (s, t) = e::on_text(on);
        e::state(e::entity(&format!("fan.{ep}"), "Ventilateur", c), s, t)
    }

    fn cover(&self, ep: u8) -> HaEntity {
        let position = self.percent(ep);
        let c = vec![e::button("open", "Ouvrir"), e::button("stop", "Arrêter"), e::button("close", "Fermer"), e::range("position", "Ouverture", position, (0.0, 100.0, 1.0), "%")];
        let (s, t) = e::cover_text(position);
        e::state(e::entity(&format!("cover.{ep}"), "Volet", c), s, t)
    }

    fn garage(&self, ep: u8) -> HaEntity {
        let (s, t) = match self.get(ep, GARAGE, "state").map(|v| v as u8) {
            Some(0) => ("closed", "Fermée".to_string()),
            Some(0xFC) => ("closing", "Se ferme".into()),
            Some(0xFE) => ("opening", "S'ouvre".into()),
            Some(0xFF) => ("open", "Ouverte".into()),
            Some(0xFD) => ("open", "Arrêtée en chemin".into()),
            Some(p) => ("open", format!("Ouverte à {p} %")),
            None => ("unknown", "Inconnu".into()),
        };
        let c = vec![e::asks(e::button("open", "Ouvrir"), "Ouvrir la porte de garage ?"), e::asks(e::button("close", "Fermer"), "Fermer la porte de garage ?")];
        let mut x = e::state(e::entity(&format!("cover.{ep}.garage"), "Porte de garage", c), s, t);
        x.class = "garage".into();
        x
    }

    fn switch(&self, ep: u8) -> HaEntity {
        let on = self.get(ep, SWITCH, "current").map(|v| v != 0.0);
        let (s, t) = e::on_text(on);
        let (kind, name, class) = match self.class(ep) {
            (0x10, 5) => ("siren", "Sirène", ""),
            (0x10, 6 | 7) => ("valve", "Vanne", ""),
            _ => {
                // L'icône que l'appareil donne de lui-même ; à défaut, une prise mesure souvent.
                let plug = match self.record.zwave_plus.map(|z| z.2) {
                    Some(icon @ 0x0700..=0x08FF) => !matches!(icon, 0x0703..=0x0705),
                    _ => !self.with(METER).is_empty(),
                };
                if plug { ("switch", "Prise", "outlet") } else { ("switch", "Interrupteur", "switch") }
            }
        };
        if kind == "valve" {
            let c = vec![e::asks(e::button("open", "Ouvrir"), "Ouvrir la vanne ?"), e::button("close", "Fermer")];
            let (s, t) = match on {
                Some(true) => ("open", "Ouverte"),
                Some(false) => ("closed", "Fermée"),
                None => ("unknown", "Inconnu"),
            };
            return e::state(e::entity(&format!("valve.{ep}"), name, c), s, t);
        }
        let c = if kind == "siren" { e::asks(e::onoff(on), "Faire sonner la sirène ?") } else { e::onoff(on) };
        let mut x = e::state(e::entity(&format!("{kind}.{ep}"), name, vec![c]), s, t);
        x.class = class.into();
        x
    }

    fn lock(&self, ep: u8) -> HaEntity {
        let (s, t) = match self.get(ep, LOCK, "mode") {
            Some(255.0) => ("locked", "Verrouillé"),
            Some(254.0) => ("jammed", "Mal fermée"),
            Some(_) => ("unlocked", "Déverrouillé"),
            None => ("unknown", "Inconnu"),
        };
        let c = vec![e::button("lock", "Verrouiller"), e::asks(e::button("unlock", "Déverrouiller"), "Déverrouiller la porte ?")];
        e::state(e::entity(&format!("lock.{ep}"), "Serrure", c), s, t)
    }

    /// Consigne qui s'applique au mode en cours.
    fn target_kind(&self, ep: u8) -> u8 {
        let mode = self.get(ep, MODE, "mode").unwrap_or(1.0) as u8;
        MODES.iter().find(|m| m.0 == mode).map_or(1, |m| m.3)
    }

    fn climate(&self, ep: u8) -> HaEntity {
        let now = self.get(ep, MODE, "mode").and_then(|v| MODES.iter().find(|m| m.0 == v as u8));
        let mut c = Vec::new();
        if !self.modes.is_empty() {
            let options: Vec<(&str, &str)> = MODES.iter().filter(|m| self.modes.contains(&m.0)).map(|m| (m.1, m.2)).collect();
            c.push(e::powers(e::choice("mode", "Mode", now.map(|m| m.1), &options)));
        }
        let target = self.get(ep, SETPOINT, &self.target_kind(ep).to_string()).map(|v| (v * 10.0).round() / 10.0);
        if self.record.endpoints.get(&ep).is_some_and(|x| x.supports(SETPOINT)) {
            c.push(e::range("target", "Température voulue", target, (5.0, 30.0, 0.5), "°C"));
        }
        let (s, t) = match (now, self.modes.is_empty()) {
            (Some(m), _) => (m.1, m.2.to_string()),
            // Une tête sans mode ne fait que suivre sa consigne.
            (None, true) => ("heat", target.map(|t| format!("Réglé sur {} °C", e::num(t, 1))).unwrap_or_else(|| "Chauffage".into())),
            (None, false) => ("unknown", "Inconnu".into()),
        };
        let mut x = e::state(e::entity(&format!("climate.{ep}"), "Thermostat", c), s, t);
        let doing = match self.get(ep, ACTIVITY, "state").map(|v| v as u8) {
            Some(0 | 4 | 5) => Some("En attente"),
            Some(1 | 7 | 8 | 10 | 11) => Some("Chauffe"),
            Some(2 | 9) => Some("Refroidit"),
            Some(3) => Some("Ventile"),
            _ => None,
        };
        x.info.extend(doing.map(|d| info("En ce moment", d)));
        x
    }

    fn sensors(&self, out: &mut Vec<HaEntity>) {
        for (ep, x) in self.with(SENSOR) {
            for kind in x.caps.sensors.keys() {
                let Some(name) = zwave_cc::tables::sensor_type(*kind).map(|t| t.name) else { continue };
                if let Some(m) = measure(name) {
                    out.push(e::sensor(&format!("sensor.{ep}.{name}"), m, self.get(ep, SENSOR, name)));
                }
            }
        }
        for (ep, x) in self.with(METER) {
            let Some((1, scales)) = &x.caps.meter else { continue };
            for (scale, what, m, detail) in [(2, "electric_w", e::POWER, false), (0, "electric_kwh", e::ENERGY, false), (4, "electric_v", e::VOLTAGE, true), (5, "electric_a", e::CURRENT, true)] {
                if scales.contains(&scale) {
                    let s = e::sensor(&format!("sensor.{ep}.{what}"), m, self.get(ep, METER, what));
                    out.push(if detail { e::diagnostic(s) } else { s });
                }
            }
        }
        for (ep, x) in self.with(NOTICE) {
            for (family, events) in &x.caps.notifications {
                for (var, first, what, detail) in alerts(*family) {
                    if events.iter().any(|v| first.contains(v)) {
                        // La porte dit 22 ouverte, 23 fermée ; ailleurs, 0 est le repos.
                        let on = self.get(ep, NOTICE, var).map(|v| if *family == 6 { v == 22.0 } else { v != 0.0 });
                        let d = e::detector(&format!("binary_sensor.{ep}.{var}"), what, on);
                        out.push(if detail { e::diagnostic(d) } else { d });
                    }
                }
            }
        }
        for (ep, x) in self.with(DETECTOR) {
            // Doublon des alertes, sur les appareils qui parlent les deux langages.
            if x.caps.notifications.keys().any(|f| !alerts(*f).is_empty()) {
                continue;
            }
            let kinds: Vec<u8> = if x.caps.binary_sensors.is_empty() { vec![0xFF] } else { x.caps.binary_sensors.clone() };
            for k in kinds {
                let (name, what) = match k {
                    2 => ("smoke", e::SMOKE),
                    3 => ("co", e::MONOXIDE),
                    6 => ("water", e::LEAK),
                    8 => ("tamper", e::TAMPER),
                    10 => ("door_window", e::OPENING),
                    12 => ("motion", e::MOTION),
                    11 | 13 => (if k == 11 { "tilt" } else { "glass_break" }, e::VIBRATION),
                    _ => ("any", e::ALARM),
                };
                out.push(e::detector(&format!("binary_sensor.{ep}.{name}"), what, self.get(ep, DETECTOR, name).map(|v| v != 0.0)));
            }
        }
        if self.record.root().supports(BATTERY) {
            let low = self.get(0, BATTERY, "low") == Some(1.0);
            let mut b = e::diagnostic(e::sensor("sensor.0.battery", e::BATTERY, self.get(0, BATTERY, "level")));
            if low {
                b.text = "Pile à changer".into();
            }
            out.push(b);
        }
    }

    /// Les étapes d'une commande.
    pub fn plan(&self, entity: &str, what: &str, v: &Value) -> Result<Vec<Step>> {
        let mut parts = entity.split('.');
        let (kind, ep) = (parts.next().unwrap_or_default(), parts.next().and_then(|p| p.parse::<u8>().ok()).ok_or_else(|| anyhow!("commande inconnue"))?);
        let id = |cc: u16| ValueId { node: self.id, endpoint: ep, cc, property: "current".into() };
        let number = || v.as_f64().ok_or_else(|| anyhow!("valeur illisible"));
        let flag = || v.as_bool().ok_or_else(|| anyhow!("valeur illisible"));
        let level = |p: f64| Step::Value(id(LEVEL), ValueKind::Level(p.round().clamp(0.0, 99.0) as u8));
        let send = |cc, cmd, p: &[u8]| Step::Raw(ep, raw(cc, cmd, p));
        Ok(match (kind, what) {
            ("light" | "fan", "on") => vec![Step::Value(id(LEVEL), ValueKind::Level(if flag()? { 255 } else { 0 }))],
            ("light", "brightness") | ("fan", "speed") => vec![level(number()?.max(1.0))],
            ("light", "temperature") => {
                let cold = ((number()?.clamp(2700.0, 6500.0) - 2700.0) / 3800.0 * 255.0).round() as u8;
                let mut p = vec![0, 255 - cold, 1, cold];
                if self.colors.contains(&2) {
                    p.extend_from_slice(&[2, 0, 3, 0, 4, 0]);
                }
                p.insert(0, (p.len() / 2) as u8);
                vec![send(COLOR, 5, &p)]
            }
            ("light", "color") => {
                let (h, s) = e::hs(v).ok_or_else(|| anyhow!("couleur illisible"))?;
                let [r, g, b] = e::hs_to_rgb(h, s);
                let mut p = vec![2, r, 3, g, 4, b];
                for white in [0u8, 1] {
                    if self.colors.contains(&white) {
                        p.extend_from_slice(&[white, 0]);
                    }
                }
                p.insert(0, (p.len() / 2) as u8);
                vec![send(COLOR, 5, &p)]
            }
            ("cover", "open" | "close") if entity.ends_with(".garage") => vec![send(GARAGE, 1, &[if what == "open" { 0xFF } else { 0 }])],
            ("cover", "open") => vec![level(99.0)],
            ("cover", "close") => vec![level(0.0)],
            ("cover", "stop") => vec![send(LEVEL, 5, &[])],
            ("cover", "position") => vec![level(number()?)],
            ("switch" | "siren", "on") => vec![Step::Value(id(SWITCH), ValueKind::Bool(flag()?))],
            ("valve", "open" | "close") => vec![Step::Value(id(SWITCH), ValueKind::Bool(what == "open"))],
            ("lock", "lock" | "unlock") => vec![send(LOCK, 1, &[if what == "lock" { 0xFF } else { 0 }])],
            ("climate", "mode") => {
                let m = MODES.iter().find(|m| Some(m.1) == v.as_str() && self.modes.contains(&m.0)).ok_or_else(|| anyhow!("mode inconnu"))?;
                vec![send(MODE, 1, &[m.0])]
            }
            ("climate", "target") => {
                let c = number()?.clamp(5.0, 30.0);
                let (scale, t) = if self.fahrenheit { (1u8, c * 1.8 + 32.0) } else { (0, c) };
                let [hi, lo] = ((t * 10.0).round() as i16).to_be_bytes();
                // Une décimale, unité, deux octets.
                vec![send(SETPOINT, 1, &[self.target_kind(ep), 1 << 5 | scale << 3 | 2, hi, lo])]
            }
            _ => bail!("commande inconnue"),
        })
    }

    /// De quoi relire son état ; `after` : seulement ce que cette entité a pu changer.
    pub fn reads(&self, after: Option<&str>) -> Vec<(u8, Command)> {
        let mut out = Vec::new();
        let kind = after.map(|a| a.split('.').next().unwrap_or_default());
        let of = |k: &[&str]| kind.is_none_or(|x| k.contains(&x));
        let mut ask = |cc: u16, lists: &[Vec<u8>]| {
            for (ep, _) in self.with(cc) {
                out.extend(lists.iter().map(|p| (ep, raw(cc, 2, p))));
            }
        };
        if of(&["light", "fan", "cover"]) {
            ask(LEVEL, &[vec![]]);
        }
        if of(&["switch", "siren", "valve"]) {
            ask(SWITCH, &[vec![]]);
        }
        if of(&["cover"]) {
            ask(GARAGE, &[vec![]]);
        }
        if of(&["lock"]) {
            ask(LOCK, &[vec![]]);
        }
        if of(&["climate"]) {
            ask(MODE, &[vec![]]);
            ask(ACTIVITY, &[vec![]]);
            let kinds: Vec<Vec<u8>> = if self.modes.is_empty() { vec![vec![1]] } else { [1u8, 2, 11].iter().filter(|m| self.modes.contains(m)).map(|m| vec![*m]).collect() };
            ask(SETPOINT, &kinds);
        }
        if of(&["light"]) {
            for (ep, _) in self.with(COLOR) {
                out.extend(self.colors.iter().filter(|c| **c < 5).map(|c| (ep, raw(COLOR, 3, &[*c]))));
            }
        }
        // Les mesures arrivent d'elles-mêmes ; un relevé complet les redemande.
        if after.is_none() {
            for (ep, x) in self.with(METER) {
                if let Some((1, scales)) = &x.caps.meter {
                    out.extend(scales.iter().filter(|s| matches!(s, 0 | 2 | 4 | 5)).map(|s| (ep, raw(METER, 1, &[1 << 6 | s << 3]))));
                }
            }
            for (ep, x) in self.with(SENSOR) {
                out.extend(x.caps.sensors.iter().map(|(t, scales)| (ep, raw(SENSOR, 4, &[*t, scales.first().copied().unwrap_or(0) << 3]))));
            }
        }
        out
    }

    /// À l'ajout, ce que la bibliothèque ne demande pas.
    pub fn questions(&self) -> Vec<(u8, Command)> {
        let first = |cc: u16| self.with(cc).first().map(|x| x.0);
        [first(MODE).map(|ep| (ep, raw(MODE, 4, &[]))), first(COLOR).map(|ep| (ep, raw(COLOR, 1, &[])))].into_iter().flatten().collect()
    }
}

/// Nombre à virgule de Z-Wave : décimales, unité et longueur dans un octet, puis la valeur.
fn decimal(how: u8, bytes: &[u8]) -> Option<f64> {
    let v = match (how & 7, bytes) {
        (1, [a, ..]) => f64::from(*a as i8),
        (2, [a, b, ..]) => f64::from(i16::from_be_bytes([*a, *b])),
        (4, [a, b, c, d, ..]) => f64::from(i32::from_be_bytes([*a, *b, *c, *d])),
        _ => return None,
    };
    Some(v / 10f64.powi(i32::from(how >> 5)))
}

fn measure(name: &str) -> Option<Measure> {
    Some(match name {
        "air_temperature" | "water_temperature" => e::TEMPERATURE,
        "humidity" => e::HUMIDITY,
        "illuminance" => e::LIGHT,
        "power" => e::POWER,
        "barometric_pressure" | "atmospheric_pressure" => e::PRESSURE,
        "carbon_dioxide_level" => e::CO2,
        "particulate_matter_2_5" => e::PM25,
        "voltage" => e::VOLTAGE,
        "current" => e::CURRENT,
        "moisture" => e::SOIL,
        _ => return None,
    })
}

/// Alertes utiles d'une famille : grandeur, numéros qui l'annoncent, détecteur, détail ou non.
fn alerts(family: u8) -> Vec<(&'static str, &'static [u8], Detector, bool)> {
    match family {
        1 => vec![("smoke_alarm_sensor_status", &[1, 2], e::SMOKE, false)],
        2 => vec![("co_alarm_sensor_status", &[1, 2], e::MONOXIDE, false)],
        4 => vec![("heat_alarm_heat_sensor_status", &[1, 2], e::ALARM, false)],
        5 => vec![("water_alarm_sensor_status", &[1, 2], e::LEAK, false)],
        6 => vec![("access_control_door_state", &[22, 23], e::OPENING, false)],
        7 => vec![
            ("home_security_motion_sensor_status", &[7, 8], e::MOTION, false),
            ("home_security_sensor_status", &[1, 2], e::ALARM, false),
            ("home_security_cover_status", &[3], e::TAMPER, true),
        ],
        18 => vec![("gas_alarm_combustible_gas_status", &[1, 2], e::GAS, false)],
        _ => vec![],
    }
}

/// Fabricants courants, d'après leur numéro à la Z-Wave Alliance.
fn maker(id: u16) -> Option<&'static str> {
    Some(match id {
        0x0002 => "Danfoss",
        0x000C => "HomeSeer",
        0x001D => "Leviton",
        0x003B => "Schlage",
        0x0060 => "Everspring",
        0x0063 => "GE / Jasco",
        0x0086 | 0x0371 => "Aeotec",
        0x0090 => "Kwikset",
        0x0109 => "Vision Security",
        0x010F => "Fibaro",
        0x0115 => "Z-Wave.Me",
        0x0129 => "Yale",
        0x013C => "Philio",
        0x0148 => "Eurotronic",
        0x0154 => "Popp",
        0x0159 => "Qubino",
        0x0165 => "NodOn",
        0x0175 => "Devolo",
        0x019B => "Heatit",
        0x0208 => "Hank",
        0x0258 => "Neo Coolcam",
        0x027A => "Zooz",
        0x0346 => "Ring",
        0x0460 => "Shelly",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zwave_host::node::{CcSupport, ProtocolInfo};

    fn node(class: (u8, u8), ccs: &[u16]) -> Node {
        let mut r = NodeRecord::new(5);
        r.stage = InterviewStage::Complete;
        r.protocol = ProtocolInfo { listening: true, generic: class.0, specific: class.1, ..Default::default() };
        r.root_mut().ccs = ccs.iter().map(|c| (*c, CcSupport::default())).collect();
        let mut n = Node::new(r);
        n.online = true;
        n
    }

    fn hear(n: &mut Node, ep: u8, bytes: &[u8]) -> Option<String> {
        match Command::parse(bytes).unwrap() {
            Command::Unknown(c) => n.learn_raw(ep, &c, 1000),
            c => {
                zwave_host::values::from_command(n.id, ep, &c).iter().for_each(|u| n.learn(u));
                None
            }
        }
    }

    fn sent(n: &Node, entity: &str, what: &str, v: Value) -> Vec<Vec<u8>> {
        n.plan(entity, what, &v)
            .unwrap()
            .into_iter()
            .map(|s| match s {
                Step::Raw(_, c) => c.encode(),
                Step::Value(id, v) => zwave_host::values::set_command(&id, &v).unwrap().encode(),
            })
            .collect()
    }

    #[test]
    fn a_shutter_opens_stops_and_shows_its_position() {
        let mut n = node((0x11, 6), &[LEVEL]);
        hear(&mut n, 0, &[0x26, 0x03, 65]);
        let d = n.card(0xC0FFEE01);
        assert_eq!((d.id.as_str(), d.kind.as_str(), d.summary.as_str(), d.level), ("zw-c0ffee01-5", "cover", "Ouvert à 65 %", Some(0.65)));
        assert_eq!(sent(&n, "cover.0", "open", Value::Null), [vec![0x26, 1, 99]]);
        assert_eq!(sent(&n, "cover.0", "stop", Value::Null), [vec![0x26, 5]]);
        assert_eq!(sent(&n, "cover.0", "position", json!(40)), [vec![0x26, 1, 40]]);
        hear(&mut n, 0, &[0x26, 0x03, 99]);
        assert_eq!(n.card(1).summary, "Ouvert");
    }

    #[test]
    fn a_thermostat_follows_its_mode_and_unit() {
        let mut n = node((0x08, 6), &[MODE, ACTIVITY, SETPOINT, SENSOR]);
        n.record.root_mut().caps.sensors.insert(1, vec![0]);
        assert_eq!(n.questions().iter().map(|q| q.1.encode()).collect::<Vec<_>>(), [vec![0x40, 4]]);
        hear(&mut n, 0, &[0x40, 0x05, 0b0000_0011, 0b0000_1000]);
        assert_eq!(n.modes, [0, 1, 11]);
        hear(&mut n, 0, &[0x40, 0x03, 1]);
        hear(&mut n, 0, &[0x43, 0x03, 1, 0x22, 0x00, 0xD2]);
        hear(&mut n, 0, &[0x31, 0x05, 0x01, 0x22, 0x00, 0xBB]);
        hear(&mut n, 0, &[0x42, 0x03, 1]);
        let d = n.card(1);
        assert_eq!((d.kind.as_str(), d.summary.as_str(), d.on), ("climate", "18,7 °C, réglé sur 21 °C", Some(true)));
        assert_eq!(d.main_entity().unwrap().info[0].text, "Chauffe");
        assert_eq!(sent(&n, "climate.0", "target", json!(19.5)), [vec![0x43, 1, 1, 0x22, 0, 195]]);
        assert_eq!(sent(&n, "climate.0", "mode", json!("eco")), [vec![0x40, 1, 11]]);
        assert!(n.plan("climate.0", "mode", &json!("cool")).is_err());
        // Un modèle américain : 70 °F, affichés et commandés en degrés Celsius.
        hear(&mut n, 0, &[0x43, 0x03, 1, 0x09, 70]);
        assert!(n.card(1).summary.ends_with("réglé sur 21,1 °C"), "{}", n.card(1).summary);
        assert_eq!(sent(&n, "climate.0", "target", json!(20)), [vec![0x43, 1, 1, 0x2A, 0x02, 0xA8]]);
    }

    #[test]
    fn a_double_relay_has_two_switches_and_not_three() {
        let mut n = node((0x10, 1), &[SWITCH, METER]);
        for ep in [1, 2] {
            n.record.endpoints.insert(ep, Endpoint { generic: 0x10, specific: 1, ccs: [(SWITCH, CcSupport::default())].into(), ..Default::default() });
        }
        hear(&mut n, 2, &[0x25, 0x03, 0xFF]);
        let d = n.card(1);
        let names: Vec<(&str, &str)> = d.entities.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect();
        assert_eq!(names, [("switch.1", "Prise 1"), ("switch.2", "Prise 2")]);
        assert_eq!(d.entities[1].state, "on");
        assert_eq!(n.plan("switch.2", "on", &json!(false)).unwrap(), [Step::Value(ValueId { node: 5, endpoint: 2, cc: SWITCH, property: "current".into() }, ValueKind::Bool(false))]);
    }

    #[test]
    fn alerts_buttons_locks_and_colours_are_read() {
        let mut n = node((0x07, 1), &[NOTICE, BATTERY]);
        n.record.root_mut().caps.notifications.insert(6, vec![22, 23]);
        n.record.root_mut().caps.notifications.insert(7, vec![3]);
        hear(&mut n, 0, &[0x71, 0x05, 0, 0, 0, 0xFF, 6, 22, 0]);
        hear(&mut n, 0, &[0x80, 0x03, 0xFF]);
        let d = n.card(1);
        assert_eq!((d.kind.as_str(), d.summary.as_str(), n.plain_name()), ("binary_sensor", "Ouvert", "Capteur d'ouverture"));
        assert_eq!(d.entities.iter().find(|e| e.class == "battery").unwrap().text, "Pile à changer");
        hear(&mut n, 0, &[0x71, 0x05, 0, 0, 0, 0xFF, 6, 23, 0]);
        assert_eq!(n.card(1).summary, "Fermé");
        // « Plus d'alerte », sans préciser laquelle.
        hear(&mut n, 0, &[0x71, 0x05, 0, 0, 0, 0xFF, 7, 3, 0]);
        assert_eq!(n.values["0/71/home_security_cover_status"], 3.0);
        hear(&mut n, 0, &[0x71, 0x05, 0, 0, 0, 0xFF, 7, 0, 0]);
        assert_eq!(n.values["0/71/home_security_cover_status"], 0.0);

        let mut r = node((0x18, 1), &[SCENE]);
        assert_eq!(hear(&mut r, 0, &[0x5B, 0x03, 7, 0x83, 2]).as_deref(), Some("Bouton 2, appui double"));
        assert!(r.card(1).summary.starts_with("Bouton 2, appui double"));

        let mut l = node((0x40, 3), &[LOCK]);
        hear(&mut l, 0, &[0x62, 0x03, 0xFF, 0, 0, 0xFE, 0xFE]);
        assert_eq!((l.card(1).kind, l.card(1).summary, l.card(1).on), ("lock".into(), "Verrouillé".into(), Some(false)));
        assert_eq!(sent(&l, "lock.0", "unlock", Value::Null), [vec![0x62, 1, 0]]);

        let mut c = node((0x11, 1), &[LEVEL, COLOR]);
        hear(&mut c, 0, &[0x33, 0x02, 0b1_1111, 0]);
        assert_eq!(sent(&c, "light.0", "color", json!([0, 100])), [vec![0x33, 5, 5, 2, 255, 3, 0, 4, 0, 0, 0, 1, 0]]);
        assert_eq!(sent(&c, "light.0", "temperature", json!(2700)), [vec![0x33, 5, 5, 0, 255, 1, 0, 2, 0, 3, 0, 4, 0]]);
        assert_eq!(sent(&c, "light.0", "on", json!(true)), [vec![0x26, 1, 255]]);
    }
}
