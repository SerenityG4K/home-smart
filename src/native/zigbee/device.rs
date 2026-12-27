//! Un appareil Zigbee : ce qu'il a dit de lui (`Node`), traduit en tuile et en commandes communes,
//! et une commande traduite en messages (`plan`).

use super::tuya::{self, Family};
use super::zcl::{self, *};
use crate::ha::{HaDevice, HaEntity, HaInfo};
use crate::native::entity::{self as e, Detector, Measure};
use crate::native::{info, Protocol};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Entrée à plusieurs états : les boutons Aqara y disent leurs appuis.
pub const MULTISTATE: u16 = 0x0012;
/// Boutons des télécommandes Hue.
pub const HUE: u16 = 0xFC00;

/// Une partie de l'appareil (une prise d'une multiprise…) et ses fonctions.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Endpoint {
    pub id: u8,
    pub profile: u16,
    /// Genre d'appareil, dans la norme.
    pub device: u16,
    /// Ce qu'il sait faire.
    #[serde(default)]
    pub inputs: Vec<u16>,
    /// Ce qu'il sait commander chez les autres.
    #[serde(default)]
    pub outputs: Vec<u16>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub ieee: u64,
    pub nwk: u16,
    #[serde(default)]
    pub maker: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub version: String,
    /// Toujours à l'écoute (branché au secteur) ; sinon il dort entre deux messages.
    #[serde(default)]
    pub awake: bool,
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
    /// Ses fonctions ont été lues.
    #[serde(default)]
    pub ready: bool,
    /// Nom donné à l'ajout.
    #[serde(default)]
    pub label: String,
    /// Sens du volet inversé par la personne.
    #[serde(default)]
    pub flipped: bool,
    /// Dernier message reçu (secondes Unix).
    #[serde(default)]
    pub seen: u64,
    /// Dernières valeurs connues, par `key`.
    #[serde(default)]
    pub attrs: BTreeMap<String, Value>,
    /// Dernier appui, par partie.
    #[serde(default)]
    pub pressed: BTreeMap<u8, (String, u64)>,
    #[serde(skip)]
    pub online: bool,
    #[serde(skip)]
    pub lqi: u8,
    /// Dernier appui reçu, pour ignorer ses répétitions.
    #[serde(skip)]
    pub last: Option<(u8, u16, u8, u8)>,
}

pub fn key(ep: u8, cluster: u16, attr: u16) -> String {
    format!("{ep}/{cluster:04x}/{attr:04x}")
}

/// Un message à envoyer pour réaliser une commande.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Command { ep: u8, cluster: u16, cmd: u8, body: Vec<u8> },
    Write { ep: u8, cluster: u16, attr: u16, kind: u8, value: i64 },
    /// Point de données Tuya.
    Point { dp: u8, value: Value },
}

/// Une commande, traduite.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Ce qu'elle change, montré sans attendre que l'appareil le dise.
    pub expect: Vec<(String, Value)>,
    /// À relire ensuite.
    pub check: Vec<(u8, u16)>,
}

/// Ce qu'un message a appris.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Learned {
    pub changed: bool,
    /// Un appui sur un bouton, à noter au journal.
    pub pressed: Option<String>,
    /// Valeur à remettre après tant de secondes (détecteurs qui n'annoncent pas la fin).
    pub reset: Option<(String, Value, u64)>,
}

const LOW_HIGH: [(i64, &str); 4] = [(1, "Lente"), (2, "Moyenne"), (3, "Rapide"), (5, "Automatique")];

impl Node {
    pub fn id(&self) -> String {
        format!("{}{:016x}", Protocol::Zigbee.prefix(), self.ieee)
    }

    pub fn attr(&self, ep: u8, cluster: u16, attr: u16) -> Option<f64> {
        match self.attrs.get(&key(ep, cluster, attr))? {
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            v => v.as_f64(),
        }
    }

    fn flag(&self, ep: u8, cluster: u16, attr: u16) -> Option<bool> {
        self.attr(ep, cluster, attr).map(|v| v != 0.0)
    }

    fn endpoint(&self, id: u8) -> Option<&Endpoint> {
        self.endpoints.iter().find(|p| p.id == id)
    }

    pub fn is_lumi(&self) -> bool {
        self.model.starts_with("lumi.")
    }

    pub fn is_tuya(&self) -> bool {
        self.maker.starts_with("_T")
    }

    /// Une télécommande : elle envoie des ordres au lieu d'en recevoir.
    pub fn is_remote(&self, p: &Endpoint) -> bool {
        let button = ["TS004", "lumi.sensor_switch", "lumi.remote", "lumi.sensor_86sw", "lumi.sensor_cube"].iter().any(|m| self.model.starts_with(m));
        let kind = matches!(p.device, 0x0000 | 0x0001 | 0x0006 | 0x0103..=0x0105 | 0x0800..=0x0850);
        let orders = [ON_OFF, LEVEL, SCENES, COVER, COLOR].iter().any(|c| p.outputs.contains(c));
        button || kind && !p.inputs.contains(&ON_OFF) || !self.awake && orders && !p.inputs.contains(&ON_OFF)
    }

    /// Cet « allumé » est-il l'état d'un capteur (contact Aqara) ?
    fn is_contact(&self) -> bool {
        self.model.starts_with("lumi.sensor_magnet")
    }

    fn is_light(&self, p: &Endpoint) -> bool {
        // Une prise ou un interrupteur le disent ; à défaut, ce qui se gradue ou change de couleur éclaire.
        let plug = matches!(p.device, 0x0002 | 0x0009 | 0x0010 | 0x0051 | 0x010A);
        let meters = p.inputs.contains(&METERING) || p.inputs.contains(&ELECTRIC);
        p.inputs.contains(&COLOR) || !plug && (p.inputs.contains(&LEVEL) || p.device == 0x0100 && !meters)
    }

    /// (couleur, température de blanc).
    fn colours(&self, p: &Endpoint) -> (bool, bool) {
        if !p.inputs.contains(&COLOR) {
            return (false, false);
        }
        match self.attr(p.id, COLOR, 0x400A) {
            Some(c) => (c as u32 & 0b1001 != 0, c as u32 & 0b1_0000 != 0),
            None => match p.device {
                0x010C | 0x0220 => (false, true),
                0x0102 | 0x0200 => (true, false),
                0x010D | 0x0210 => (true, true),
                _ => (self.attr(p.id, COLOR, 3).is_some(), self.attr(p.id, COLOR, 7).is_some()),
            },
        }
    }

    /// Limites du blanc, en kelvins.
    fn whites(&self, ep: u8) -> (f64, f64) {
        let limit = |attr, usual: f64| self.attr(ep, COLOR, attr).filter(|m| (50.0..1000.0).contains(m)).unwrap_or(usual);
        let k = |mired: f64| (1e6 / mired / 50.0).round() * 50.0;
        // Certaines lampes annoncent les deux bornes à l'envers.
        let (a, b) = (k(limit(0x400C, 500.0)), k(limit(0x400B, 153.0)));
        (a.min(b), a.max(b))
    }

    /// Ouverture annoncée à l'envers de la norme ?
    fn reversed(&self) -> bool {
        (self.model == "TS130F" || tuya::inverted(&self.maker)) != self.flipped
    }

    /// Ouverture d'un volet (100 : ouvert) d'après la valeur annoncée, et inversement.
    fn opening(&self, v: f64) -> f64 {
        // La norme compte la fermeture ; les moteurs Tuya à points comptent l'ouverture.
        let closing = self.tuya_family() != Some(Family::Cover);
        if closing != self.reversed() { 100.0 - v } else { v }
    }

    fn tuya_family(&self) -> Option<Family> {
        self.endpoints.iter().any(|p| p.inputs.contains(&TUYA)).then(|| tuya::family(&self.maker))
    }

    fn point(&self, dp: u8) -> Option<&Value> {
        self.attrs.get(&key(1, TUYA, dp.into()))
    }

    // ---- Tuile et commandes --------------------------------------------------------------------

    pub fn card(&self) -> HaDevice {
        let maker = match self.maker.as_str() {
            m if m.starts_with("_T") => "Tuya",
            "LUMI" => "Aqara",
            "IKEA of Sweden" => "IKEA",
            m if m.starts_with("Signify") || m == "Philips" => "Philips Hue",
            m => m,
        };
        let d = HaDevice {
            id: self.id(),
            entry: Protocol::Zigbee.id().into(),
            domain: Protocol::Zigbee.id().into(),
            integration: Protocol::Zigbee.name().into(),
            name: if self.label.is_empty() { "Nouvel appareil Zigbee".into() } else { self.label.clone() },
            maker: maker.into(),
            model: self.model.clone(),
            version: self.version.clone(),
            online: self.online,
            entities: self.entities(),
            ..Default::default()
        };
        if self.ready {
            return e::finish(d);
        }
        HaDevice { kind: "generic".into(), summary: "Pas encore reconnu : réveille-le en appuyant sur son bouton".into(), entities: Vec::new(), ..d }
    }

    /// Nom courant, d'après ce qu'il fait.
    pub fn plain_name(&self) -> &'static str {
        e::plain_name(&self.card()).unwrap_or("Appareil Zigbee")
    }

    fn entities(&self) -> Vec<HaEntity> {
        let mut out = Vec::new();
        for p in &self.endpoints {
            self.describe(p, &mut out);
        }
        if self.tuya_family().is_some() {
            self.describe_points(&mut out);
        }
        self.describe_whole(&mut out);

        e::number(&mut out);
        out
    }

    fn describe(&self, p: &Endpoint, out: &mut Vec<HaEntity>) {
        let has = |c: u16| p.inputs.contains(&c);
        let ep = p.id;
        let id = |kind: &str| format!("{kind}.{ep}");
        if self.is_remote(p) {
            out.push(e::event(&id("event"), "Bouton", self.pressed.get(&ep).map(|(t, at)| (t.as_str(), *at))));
        } else if self.is_contact() {
            out.push(e::detector(&id("binary_sensor"), e::OPENING, self.flag(ep, ON_OFF, 0)));
        } else if has(COVER) {
            out.push(self.cover(&id("cover"), self.attr(ep, COVER, 8), self.attr(ep, COVER, 9)));
        } else if has(LOCK) {
            out.push(self.lock(ep));
        } else if has(ON_OFF) && !has(THERMOSTAT) && !has(FAN) {
            out.push(if self.is_light(p) { self.light(p) } else { self.outlet(p) });
        }
        if has(THERMOSTAT) {
            out.push(self.climate(ep));
            out.push(e::sensor(&format!("sensor.{ep}.local"), e::TEMPERATURE, self.attr(ep, THERMOSTAT, 0).map(|v| v / 100.0)));
        }
        if has(FAN) {
            let mode = self.attr(ep, FAN, 0);
            let controls = vec![e::onoff(mode.map(|m| m != 0.0)), e::powers(e::choice("preset", "Vitesse", mode.map(|m| m as i64).filter(|m| *m != 0), &LOW_HIGH))];
            let (s, t) = e::on_text(mode.map(|m| m != 0.0));
            out.push(e::state(e::entity(&id("fan"), "Ventilateur", controls), s, t));
        }
        if has(SIREN) {
            let on = self.flag(ep, SIREN, 0xFFFF).or(Some(false));
            let ring = e::asks(e::onoff(on), "Faire sonner la sirène ?");
            out.push(e::state(e::entity(&id("siren"), "Sirène", vec![ring]), if on == Some(true) { "on" } else { "off" }, if on == Some(true) { "Sonne" } else { "Silencieuse" }));
        }
        self.sensors(p, out);
        self.settings(p, out);
    }

    fn light(&self, p: &Endpoint) -> HaEntity {
        let ep = p.id;
        let on = self.flag(ep, ON_OFF, 0);
        let (colour, white) = self.colours(p);
        let in_white = self.attr(ep, COLOR, 8) == Some(2.0) || !colour;
        let mut c = vec![e::onoff(on)];
        if p.inputs.contains(&LEVEL) {
            let level = self.attr(ep, LEVEL, 0).map(|v| (v / 254.0 * 100.0).round().clamp(1.0, 100.0));
            c.push(e::powers(e::range("brightness", "Luminosité", level, (1.0, 100.0, 1.0), "%")));
        }
        if white {
            let (min, max) = self.whites(ep);
            let now = self.attr(ep, COLOR, 7).filter(|m| *m > 0.0 && in_white).map(|m| (1e6 / m / 50.0).round() * 50.0).map(|k| k.clamp(min, max));
            let mut w = e::powers(e::range("temperature", "Température de blanc", now, (min, max, 50.0), "K"));
            w.style = Some("white".into());
            c.push(w);
        }
        if colour {
            let now = match (self.attr(ep, COLOR, 3), self.attr(ep, COLOR, 4)) {
                (Some(x), Some(y)) if !in_white || !white => {
                    let (h, s) = e::xy_to_hs(x / 65536.0, y / 65536.0);
                    json!([h, s])
                }
                _ => Value::Null,
            };
            c.push(e::powers(e::control("color", "color", "Couleur", now)));
        }
        let (s, t) = e::on_text(on);
        e::state(e::entity(&format!("light.{ep}"), "Lumière", c), s, t)
    }

    fn outlet(&self, p: &Endpoint) -> HaEntity {
        let on = self.flag(p.id, ON_OFF, 0);
        let meters = self.endpoints.iter().any(|p| p.inputs.contains(&METERING) || p.inputs.contains(&ELECTRIC));
        let plug = matches!(p.device, 0x0009 | 0x0010 | 0x0051 | 0x010A) || meters || self.model.contains("plug");
        let (s, t) = e::on_text(on);
        let mut x = e::state(e::entity(&format!("switch.{}", p.id), if plug { "Prise" } else { "Interrupteur" }, vec![e::onoff(on)]), s, t);
        x.class = if plug { "outlet".into() } else { "switch".into() };
        x
    }

    fn cover(&self, id: &str, lift: Option<f64>, tilt: Option<f64>) -> HaEntity {
        let position = lift.map(|v| self.opening(v).clamp(0.0, 100.0));
        let mut c = vec![e::button("open", "Ouvrir"), e::button("stop", "Arrêter"), e::button("close", "Fermer")];
        c.push(e::range("position", "Ouverture", position, (0.0, 100.0, 1.0), "%"));
        if let Some(t) = tilt {
            c.push(e::range("tilt", "Inclinaison", Some(self.opening(t).clamp(0.0, 100.0)), (0.0, 100.0, 1.0), "%"));
        }
        let (s, t) = e::cover_text(position);
        e::state(e::entity(id, "Volet", c), s, t)
    }

    fn lock(&self, ep: u8) -> HaEntity {
        let (s, t) = match self.attr(ep, LOCK, 0) {
            Some(1.0) => ("locked", "Verrouillé"),
            Some(2.0) => ("unlocked", "Déverrouillé"),
            Some(0.0) => ("jammed", "Mal fermée"),
            _ => ("unknown", "Inconnu"),
        };
        let c = vec![e::button("lock", "Verrouiller"), e::asks(e::button("unlock", "Déverrouiller"), "Déverrouiller la porte ?")];
        e::state(e::entity(&format!("lock.{ep}"), "Serrure", c), s, t)
    }

    /// Modes que ce thermostat accepte : (valeur, nom commun, nom affiché).
    fn modes(&self, ep: u8) -> Vec<(i64, &'static str, &'static str)> {
        let all = [(0, "off", "Éteint"), (4, "heat", "Chauffage"), (3, "cool", "Climatisation"), (1, "auto", "Automatique")];
        let sequence = self.attr(ep, THERMOSTAT, 0x1B).unwrap_or(2.0) as u8;
        all.into_iter().filter(|(v, ..)| !(*v == 4 && sequence < 2 || *v == 3 && matches!(sequence, 2 | 3))).collect()
    }

    fn climate(&self, ep: u8) -> HaEntity {
        let modes = self.modes(ep);
        let now = self.attr(ep, THERMOSTAT, 0x1C).and_then(|v| modes.iter().find(|m| m.0 == v as i64)).copied();
        let options: Vec<(&str, &str)> = modes.iter().map(|m| (m.1, m.2)).collect();
        let limit = |attr, usual: f64| self.attr(ep, THERMOSTAT, attr).map(|v| v / 100.0).filter(|v| (0.0..60.0).contains(v)).unwrap_or(usual);
        let target = self.attr(ep, THERMOSTAT, 0x12).map(|v| v / 100.0);
        let c = vec![
            e::powers(e::choice("mode", "Mode", now.map(|m| m.1), &options)),
            e::range("target", "Température voulue", target, (limit(0x15, 5.0), limit(0x16, 30.0), 0.5), "°C"),
        ];
        let (s, t) = now.map(|m| (m.1, m.2)).unwrap_or(("unknown", "Inconnu"));
        let mut x = e::state(e::entity(&format!("climate.{ep}"), "Thermostat", c), s, t);
        if let Some(r) = self.attr(ep, THERMOSTAT, 0x29) {
            x.info.push(info("En ce moment", if r as u16 & 1 != 0 { "Chauffe" } else if r as u16 & 2 != 0 { "Refroidit" } else { "En attente" }));
        }
        x
    }

    fn sensors(&self, p: &Endpoint, out: &mut Vec<HaEntity>) {
        let ep = p.id;
        let has = |c: u16| p.inputs.contains(&c);
        let mut add = |cluster: u16, what: Measure, v: Option<f64>| {
            if has(cluster) {
                out.push(e::sensor(&format!("sensor.{ep}.{cluster:04x}"), what, v));
            }
        };
        let hundredth = |c| self.attr(ep, c, 0).map(|v| v / 100.0);
        add(TEMPERATURE, e::TEMPERATURE, hundredth(TEMPERATURE));
        add(HUMIDITY, e::HUMIDITY, hundredth(HUMIDITY));
        add(PRESSURE, e::PRESSURE, self.attr(ep, PRESSURE, 0));
        // La norme compte la lumière en décibels ; les capteurs Aqara la donnent en lux.
        add(LIGHT, e::LIGHT, self.attr(ep, LIGHT, 0).map(|v| if self.is_lumi() || v <= 0.0 { v } else { 10f64.powf((v - 1.0) / 10_000.0) }));
        add(SOIL, e::SOIL, hundredth(SOIL));
        add(CO2, e::CO2, self.attr(ep, CO2, 0).map(|v| v * 1e6));
        add(PM25, e::PM25, self.attr(ep, PM25, 0));

        // Compteur : les valeurs brutes passent par un multiplicateur et un diviseur, lus à l'ajout.
        let scaled = |cluster, attr, mul, div, usual: f64| {
            let (m, d) = (self.attr(ep, cluster, mul).filter(|v| *v > 0.0).unwrap_or(1.0), self.attr(ep, cluster, div).filter(|v| *v > 0.0).unwrap_or(usual));
            self.attr(ep, cluster, attr).map(|v| v * m / d)
        };
        // Les prises Tuya oublient de dire qu'elles comptent en centièmes et en milliampères.
        let tuya = self.is_tuya();
        if has(ELECTRIC) {
            add(ELECTRIC, e::POWER, scaled(ELECTRIC, 0x050B, 0x0604, 0x0605, if tuya { 1.0 } else { 10.0 }));
        } else if self.attr(ep, METERING, 0x0400).is_some() {
            add(METERING, e::POWER, scaled(METERING, 0x0400, 0x0301, 0x0302, 1000.0).map(|v| v * 1000.0));
        }
        if has(METERING) {
            out.push(e::sensor(&format!("sensor.{ep}.energy"), e::ENERGY, scaled(METERING, 0, 0x0301, 0x0302, if tuya { 100.0 } else { 1000.0 })));
        }
        if has(ELECTRIC) {
            out.push(e::diagnostic(e::sensor(&format!("sensor.{ep}.voltage"), e::VOLTAGE, scaled(ELECTRIC, 0x0505, 0x0600, 0x0601, if tuya { 1.0 } else { 10.0 }))));
            out.push(e::diagnostic(e::sensor(&format!("sensor.{ep}.current"), e::CURRENT, scaled(ELECTRIC, 0x0508, 0x0602, 0x0603, 1000.0))));
        }
        if has(OCCUPANCY) {
            out.push(e::detector(&format!("binary_sensor.{ep}.presence"), if self.is_lumi() { e::MOTION } else { e::PRESENCE }, self.attr(ep, OCCUPANCY, 0).map(|v| v as u8 & 1 != 0)));
        }
        // Le détecteur de mouvement Aqara annonce deux fois la même chose.
        if has(ZONE) && !(self.is_lumi() && has(OCCUPANCY)) {
            let status = self.attr(ep, ZONE, 2).map(|v| v as u16);
            if let Some(what) = self.zone(ep) {
                out.push(e::detector(&format!("binary_sensor.{ep}.zone"), what, status.map(|s| s & 3 != 0)));
            }
            out.push(e::diagnostic(e::detector(&format!("binary_sensor.{ep}.tamper"), e::TAMPER, status.map(|s| s & 4 != 0))));
            if !self.endpoints.iter().any(|p| p.inputs.contains(&POWER)) {
                out.push(e::diagnostic(e::detector(&format!("binary_sensor.{ep}.battery"), e::LOW_BATTERY, status.map(|s| s & 8 != 0))));
            }
        }
    }

    /// Ce que surveille un détecteur d'alarme ; `None` : télécommande ou clavier.
    fn zone(&self, ep: u8) -> Option<Detector> {
        let model = self.model.to_lowercase();
        Some(match self.attr(ep, ZONE, 1).unwrap_or(0.0) as u16 {
            0x000D => e::MOTION,
            0x0015 => e::OPENING,
            0x0028 => e::SMOKE,
            0x002A => e::LEAK,
            0x002B if model.contains("gas") => e::GAS,
            0x002B => e::MONOXIDE,
            0x002D | 0x0226 => e::VIBRATION,
            0x010F | 0x0115 | 0x021D => return None,
            _ => e::ALARM,
        })
    }

    fn settings(&self, p: &Endpoint, out: &mut Vec<HaEntity>) {
        let ep = p.id;
        if self.is_remote(p) {
            return;
        }
        let standard = self.attr(ep, ON_OFF, 0x4003);
        if let Some(v) = standard.or(self.attr(ep, ON_OFF, 0x8002)) {
            let same = if standard.is_some() { 255 } else { 2 };
            let options = [(0, "Rester éteint"), (1, "S'allumer"), (same, "Reprendre l'état d'avant")];
            let text = options.iter().find(|o| o.0 == v as i64).map_or("Autre réglage", |o| o.1);
            out.push(e::config(e::state(e::entity(&format!("select.{ep}.restart"), "Après une coupure de courant", vec![e::choice("value", "Choix", Some(v as i64), &options)]), "", text)));
        }
        if let Some(on) = self.flag(ep, ON_OFF, 0x8000) {
            out.push(e::config(e::state(e::entity(&format!("switch.{ep}.locked"), "Bouton bloqué", vec![e::switch("on", "Bloqué", Some(on))]), "", if on { "Oui" } else { "Non" })));
        }
        if p.inputs.contains(&COVER) {
            out.push(self.flip());
        }
    }

    fn flip(&self) -> HaEntity {
        e::config(e::state(e::entity("switch.flip", "Sens inversé", vec![e::switch("on", "Inversé", Some(self.flipped))]), "", if self.flipped { "Oui" } else { "Non" }))
    }

    /// Ce qui concerne l'appareil entier : pile, signal, repérage.
    fn describe_whole(&self, out: &mut Vec<HaEntity>) {
        let battery = self.endpoints.iter().find(|p| p.inputs.contains(&POWER)).map(|p| p.id);
        let level = self.endpoints.iter().find_map(|p| self.attr(p.id, POWER, 0x21)).map(|v| (v / 2.0).min(100.0));
        if level.is_some() || battery.is_some() && !self.awake {
            out.push(e::diagnostic(e::sensor("sensor.battery", e::BATTERY, level)));
        }
        if self.lqi > 0 {
            let text = if self.lqi >= 120 { "Bon" } else if self.lqi >= 50 { "Moyen" } else { "Faible" };
            out.push(e::diagnostic(HaEntity { class: "signal_strength".into(), ..e::state(e::entity("sensor.signal", "Signal", Vec::new()), text, text) }));
        }
        if self.awake && self.endpoints.iter().any(|p| p.inputs.contains(&IDENTIFY)) {
            out.push(e::config(e::state(e::entity("button.identify", "Le faire clignoter pour le repérer", vec![e::button("press", "Lancer")]), "", "")));
        }
    }

    fn describe_points(&self, out: &mut Vec<HaEntity>) {
        let n = |dp: u8| self.point(dp).and_then(Value::as_f64);
        match self.tuya_family().unwrap_or(Family::Unknown) {
            Family::Cover => {
                out.push(self.cover("cover.1", n(3).or(n(2)), None));
                out.push(self.flip());
            }
            Family::Climate => {
                out.push(e::sensor("sensor.1.temperature", e::TEMPERATURE, n(1).map(|v| v / 10.0)));
                out.push(e::sensor("sensor.1.humidity", e::HUMIDITY, n(2).map(|v| if tuya::fine_humidity(&self.maker) { v / 10.0 } else { v })));
                out.push(e::diagnostic(e::sensor("sensor.1.battery", e::BATTERY, n(4))));
            }
            Family::Soil => {
                out.push(e::sensor("sensor.1.soil", e::SOIL, n(3)));
                out.push(e::sensor("sensor.1.temperature", e::TEMPERATURE, n(5)));
                out.push(e::diagnostic(e::sensor("sensor.1.battery", e::BATTERY, n(15))));
            }
            Family::Unknown => {
                let prefix = format!("1/{TUYA:04x}/");
                for (k, v) in self.attrs.iter().filter(|(k, _)| k.starts_with(&prefix)) {
                    let Ok(dp) = u16::from_str_radix(&k[prefix.len()..], 16) else { continue };
                    let name = format!("Fonction {dp}");
                    let x = match v {
                        Value::Bool(on) => {
                            let (s, t) = e::on_text(Some(*on));
                            e::state(e::entity(&format!("switch.dp{dp}"), &name, vec![e::onoff(Some(*on))]), s, t)
                        }
                        Value::Object(o) => {
                            let text = o.values().next().map(Value::to_string).unwrap_or_default();
                            e::state(e::entity(&format!("sensor.dp{dp}"), &name, Vec::new()), &text, format!("Choix {text}"))
                        }
                        v => {
                            let text = crate::ha::shown(v);
                            e::state(e::entity(&format!("sensor.dp{dp}"), &name, Vec::new()), &text, text.clone())
                        }
                    };
                    // La première fonction est presque toujours le marche/arrêt.
                    out.push(if dp == 1 { x } else { e::config(x) });
                }
                if let Some(x) = out.first_mut() {
                    x.info.push(HaInfo { label: "À savoir".into(), text: "Ce produit Tuya ne décrit pas ses fonctions : elles portent leur numéro".into() });
                }
            }
        }
    }

    // ---- Commandes -----------------------------------------------------------------------------

    /// Traduit une commande de la page en messages.
    pub fn plan(&mut self, entity: &str, what: &str, v: &Value) -> Result<Plan> {
        let mut parts = entity.split('.');
        let (kind, second, extra) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let number = || v.as_f64().ok_or_else(|| anyhow!("valeur illisible"));
        let truth = || v.as_bool().ok_or_else(|| anyhow!("valeur illisible"));
        if let Some(dp) = second.strip_prefix("dp").and_then(|n| n.parse::<u8>().ok()) {
            let on = truth()?;
            return Ok(Plan { steps: vec![Step::Point { dp, value: json!(on) }], expect: vec![(key(1, TUYA, dp.into()), json!(on))], check: vec![] });
        }
        if entity == "switch.flip" {
            self.flipped = truth()?;
            return Ok(Plan::default());
        }
        if entity == "button.identify" {
            let ep = self.endpoints.iter().find(|p| p.inputs.contains(&IDENTIFY)).map_or(1, |p| p.id);
            return Ok(Plan { steps: vec![Step::Command { ep, cluster: IDENTIFY, cmd: 0, body: vec![10, 0] }], ..Default::default() });
        }
        if kind == "cover" && self.tuya_family() == Some(Family::Cover) {
            let (open, stop, close) = tuya::cover_orders(&self.maker);
            // Sens inversé par la personne : les ordres aussi.
            let (open, close) = if self.flipped { (close, open) } else { (open, close) };
            let order = |n: u8| Step::Point { dp: 1, value: json!({ "choix": n }) };
            return Ok(Plan {
                steps: vec![match what {
                    "open" => order(open),
                    "stop" => order(stop),
                    "close" => order(close),
                    "position" => Step::Point { dp: 2, value: json!(self.opening(number()?.clamp(0.0, 100.0)).round() as i64) },
                    _ => bail!("commande inconnue"),
                }],
                ..Default::default()
            });
        }

        let ep: u8 = second.parse().map_err(|_| anyhow!("commande inconnue"))?;
        let p = self.endpoint(ep).cloned().ok_or_else(|| anyhow!("cette partie de l'appareil n'existe plus"))?;
        let command = |cluster: u16, cmd: u8, body: &[u8]| Step::Command { ep, cluster, cmd, body: body.to_vec() };
        let write = |cluster: u16, attr: u16, kind: u8, value: i64| Step::Write { ep, cluster, attr, kind, value };
        let set = |cluster: u16, attr: u16, v: Value| (key(ep, cluster, attr), v);
        // Une demi-seconde de transition : sans à-coup, sans attendre.
        const SOFT: [u8; 2] = [5, 0];
        let mut plan = Plan::default();
        match (kind, extra, what) {
            ("light" | "switch", "", "on") => {
                let on = truth()?;
                plan.steps.push(command(ON_OFF, u8::from(on), &[]));
                plan.expect.push(set(ON_OFF, 0, json!(on)));
                plan.check.push((ep, ON_OFF));
            }
            ("light", _, "brightness") => {
                let level = (number()?.clamp(0.0, 100.0) / 100.0 * 254.0).round().max(1.0) as u8;
                plan.steps.push(command(LEVEL, 4, &[&[level][..], &SOFT].concat()));
                plan.expect.extend([set(LEVEL, 0, json!(level)), set(ON_OFF, 0, json!(true))]);
                plan.check.extend([(ep, LEVEL), (ep, ON_OFF)]);
            }
            ("light", _, "temperature" | "color") => {
                // Une lampe éteinte ignore un changement de couleur.
                if self.flag(ep, ON_OFF, 0) != Some(true) {
                    plan.steps.push(command(ON_OFF, 1, &[]));
                    plan.expect.push(set(ON_OFF, 0, json!(true)));
                }
                if what == "temperature" {
                    let (min, max) = self.whites(ep);
                    let mired = (1e6 / number()?.clamp(min, max)).round() as u16;
                    plan.steps.push(command(COLOR, 0x0A, &[&mired.to_le_bytes()[..], &SOFT].concat()));
                    plan.expect.extend([set(COLOR, 7, json!(mired)), set(COLOR, 8, json!(2))]);
                } else {
                    let (h, s) = e::hs(v).ok_or_else(|| anyhow!("couleur illisible"))?;
                    let (x, y) = e::hs_to_xy(h, s);
                    let (x, y) = ((x * 65536.0).round().min(65279.0) as u16, (y * 65536.0).round().min(65279.0) as u16);
                    if self.attr(ep, COLOR, 0x400A).is_some_and(|c| c as u16 & 0b1000 == 0) {
                        // Vieilles lampes : teinte et saturation seulement.
                        plan.steps.push(command(COLOR, 0x06, &[&[(h / 360.0 * 254.0).round() as u8, (s / 100.0 * 254.0).round() as u8][..], &SOFT].concat()));
                    } else {
                        plan.steps.push(command(COLOR, 0x07, &[&x.to_le_bytes()[..], &y.to_le_bytes(), &SOFT].concat()));
                    }
                    plan.expect.extend([set(COLOR, 3, json!(x)), set(COLOR, 4, json!(y)), set(COLOR, 8, json!(1))]);
                }
                plan.check.extend([(ep, COLOR), (ep, ON_OFF)]);
            }
            ("cover", _, _) => {
                // Sens inversé par la personne : ouvrir et fermer s'échangent.
                let (up, down) = if self.flipped { (1, 0) } else { (0, 1) };
                plan.steps.push(match what {
                    "open" => command(COVER, up, &[]),
                    "stop" => command(COVER, 2, &[]),
                    "close" => command(COVER, down, &[]),
                    "position" => command(COVER, 5, &[self.opening(number()?.clamp(0.0, 100.0)).round() as u8]),
                    "tilt" => command(COVER, 8, &[self.opening(number()?.clamp(0.0, 100.0)).round() as u8]),
                    _ => bail!("commande inconnue"),
                });
                plan.check.push((ep, COVER));
            }
            ("lock", _, "lock" | "unlock") => {
                plan.steps.push(command(LOCK, u8::from(what == "unlock"), &[]));
                plan.check.push((ep, LOCK));
            }
            ("climate", _, "mode") => {
                let mode = self.modes(ep).into_iter().find(|m| v.as_str() == Some(m.1)).ok_or_else(|| anyhow!("mode inconnu"))?;
                plan.steps.push(write(THERMOSTAT, 0x1C, ENUM8, mode.0));
                plan.expect.push(set(THERMOSTAT, 0x1C, json!(mode.0)));
                plan.check.push((ep, THERMOSTAT));
            }
            ("climate", _, "target") => {
                let t = (number()?.clamp(0.0, 60.0) * 100.0).round() as i64;
                plan.steps.push(write(THERMOSTAT, 0x12, I16, t));
                plan.expect.push(set(THERMOSTAT, 0x12, json!(t)));
                plan.check.push((ep, THERMOSTAT));
            }
            ("fan", _, "on" | "preset") => {
                let mode = if what == "preset" { number()? as i64 } else if truth()? { 3 } else { 0 };
                plan.steps.push(write(FAN, 0, ENUM8, mode));
                plan.expect.push(set(FAN, 0, json!(mode)));
                plan.check.push((ep, FAN));
            }
            ("siren", _, "on") => {
                let on = truth()?;
                // Sirène et flash au plus fort, trois minutes au plus.
                let (mode, secs): (u8, u16) = if on { (0x17, 180) } else { (0, 0) };
                plan.steps.push(command(SIREN, 0, &[&[mode][..], &secs.to_le_bytes(), &[50, 3]].concat()));
                plan.expect.push(set(SIREN, 0xFFFF, json!(on)));
            }
            ("select", "restart", "value") => {
                let standard = self.attr(ep, ON_OFF, 0x4003).is_some();
                let (attr, value) = (if standard { 0x4003 } else { 0x8002 }, number()? as i64);
                plan.steps.push(write(ON_OFF, attr, ENUM8, value));
                plan.expect.push(set(ON_OFF, attr, json!(value)));
            }
            ("switch", "locked", "on") => {
                plan.steps.push(write(ON_OFF, 0x8000, BOOL, i64::from(truth()?)));
                plan.expect.push(set(ON_OFF, 0x8000, v.clone()));
            }
            _ => bail!("commande inconnue"),
        }
        // Un appareil qui dort dira lui-même son nouvel état.
        if !self.awake {
            plan.check.clear();
        }
        debug_assert!(!plan.steps.is_empty() && p.id == ep);
        Ok(plan)
    }

    // ---- Messages reçus --------------------------------------------------------------------------

    fn learn(&mut self, k: String, v: Value) -> bool {
        if v.is_null() {
            return self.attrs.remove(&k).is_some();
        }
        self.attrs.insert(k, v.clone()) != Some(v)
    }

    pub fn expect(&mut self, all: Vec<(String, Value)>) {
        for (k, v) in all {
            self.learn(k, v);
        }
    }

    /// Range ce que dit un message de l'appareil.
    pub fn take(&mut self, ep: u8, cluster: u16, m: &zcl::Message, now: u64) -> Learned {
        let mut out = Learned::default();
        if !m.specific && matches!(m.cmd, REPORT | READ_ANSWER) {
            // Les capteurs Aqara taisent une partie de leurs fonctions.
            if self.is_lumi() && ![BASIC, AQARA, ON_OFF, MULTISTATE].contains(&cluster) {
                if let Some(p) = self.endpoints.iter_mut().find(|p| p.id == ep && !p.inputs.contains(&cluster)) {
                    p.inputs.push(cluster);
                }
            }
            for (attr, v) in attributes(m.body, m.cmd == READ_ANSWER) {
                if self.is_lumi() {
                    match (cluster, attr) {
                        (BASIC, 0xFF01) | (AQARA, 0x00F7) => {
                            out.changed |= self.lumi_battery(ep, &v);
                            continue;
                        }
                        (OCCUPANCY, 0) if v == json!(1) => out.reset = Some((key(ep, OCCUPANCY, 0), json!(0), 90)),
                        (ON_OFF | MULTISTATE, _) if m.cmd == REPORT && !self.is_contact() && self.endpoints.iter().any(|p| self.is_remote(p)) => {
                            if let Some(t) = lumi_press(cluster, attr, &v) {
                                self.press(ep, t.into(), now, &mut out);
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                out.changed |= self.learn(key(ep, cluster, attr), v);
            }
            return out;
        }
        if !m.specific {
            return out;
        }
        match (cluster, m.cmd) {
            // Un détecteur change d'état.
            (ZONE, 0) if m.from_server => {
                if let [lo, hi, ..] = *m.body {
                    out.changed = self.learn(key(ep, ZONE, 2), json!(u16::from_le_bytes([lo, hi])));
                }
            }
            (TUYA, 1 | 2 | 5 | 6) => {
                for (dp, v) in tuya::points(m.body) {
                    out.changed |= self.learn(key(1, TUYA, dp.into()), v);
                }
            }
            (LOCK, 0 | 1) if m.from_server && m.body.first() == Some(&0) => {
                out.changed = self.learn(key(ep, LOCK, 0), json!(1 + m.cmd));
            }
            _ if m.from_server && cluster != HUE => {}
            _ => {
                let this = (ep, cluster, m.seq, m.cmd);
                if self.last.replace(this) != Some(this) {
                    if let Some(t) = pressed(cluster, m.cmd, m.body) {
                        self.press(ep, t, now, &mut out);
                    }
                }
            }
        }
        out
    }

    fn press(&mut self, ep: u8, text: String, now: u64, out: &mut Learned) {
        // Une télécommande dont un bouton parle depuis une partie qu'elle n'a pas décrite.
        let ep = if self.endpoint(ep).is_some() { ep } else { self.endpoints.first().map_or(1, |p| p.id) };
        self.pressed.insert(ep, (text.clone(), now));
        let several = self.endpoints.iter().filter(|p| self.is_remote(p)).count() > 1;
        let rank = self.endpoints.iter().filter(|p| self.is_remote(p)).position(|p| p.id == ep);
        out.pressed = Some(match rank.filter(|_| several) {
            Some(n) => format!("Bouton {} : {}", n + 1, text.to_lowercase()),
            None => text,
        });
        out.changed = true;
    }

    /// Tension de la pile, au milieu d'autres mesures propres à Aqara.
    fn lumi_battery(&mut self, ep: u8, v: &Value) -> bool {
        let Some(hex) = v.as_str().filter(|s| s.is_ascii()) else { return false };
        let raw: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
        let mut b = super::stick::Bytes(&raw);
        while let (Some(tag), Some(kind)) = (b.u8(), b.u8()) {
            let Some(v) = zcl::value(&mut b, kind) else { break };
            if tag == 1 {
                if let Some(mv) = v.as_f64() {
                    let percent = ((mv - 2850.0) / 150.0 * 100.0).round().clamp(0.0, 100.0);
                    return self.learn(key(ep, POWER, 0x21), json!((percent * 2.0) as u8));
                }
            }
        }
        false
    }
}

/// L'appui sur un bouton Aqara.
fn lumi_press(cluster: u16, attr: u16, v: &Value) -> Option<&'static str> {
    match (cluster, attr, v) {
        // Bouton rond : « appuyé », puis « relâché », ou un nombre d'appuis.
        (ON_OFF, 0, Value::Bool(true)) => Some("Appui simple"),
        (ON_OFF, 0x8000, v) => match v.as_u64()? {
            2 => Some("Appui double"),
            3 => Some("Appui triple"),
            _ => Some("Appuis répétés"),
        },
        (MULTISTATE, 0x55, v) => match v.as_u64()? {
            0 | 16 => Some("Appui long"),
            1 => Some("Appui simple"),
            2 => Some("Appui double"),
            3 => Some("Appui triple"),
            17 | 255 => Some("Relâché"),
            18 => Some("Secoué"),
            _ => None,
        },
        _ => None,
    }
}

/// L'ordre envoyé par une télécommande, en clair.
fn pressed(cluster: u16, cmd: u8, body: &[u8]) -> Option<String> {
    let first = body.first().copied().unwrap_or(0);
    let up = first == 0;
    Some(
        match (cluster, cmd) {
            (ON_OFF, 0 | 0x40) => "Éteindre",
            (ON_OFF, 1 | 0x41 | 0x42) => "Allumer",
            (ON_OFF, 2) => "Basculer",
            (ON_OFF, 0xFC) => if up { "Tourné à droite" } else { "Tourné à gauche" },
            (ON_OFF, 0xFD) => match first {
                0 => "Appui simple",
                1 => "Appui double",
                _ => "Appui long",
            },
            (LEVEL, 0 | 4) => "Luminosité choisie",
            (LEVEL, 1 | 5) => if up { "Plus clair (maintenu)" } else { "Plus sombre (maintenu)" },
            (LEVEL, 2 | 6) => if up { "Plus clair" } else { "Plus sombre" },
            (LEVEL, 3 | 7) => "Relâché",
            (SCENES, 5) => return Some(format!("Scène {}", body.get(2).copied().unwrap_or(0))),
            (SCENES, 7) => if up { "Flèche droite" } else { "Flèche gauche" },
            (SCENES, 8) => if up { "Flèche droite (maintenue)" } else { "Flèche gauche (maintenue)" },
            (SCENES, 9) => "Relâché",
            (COVER, 0) => "Ouvrir",
            (COVER, 1) => "Fermer",
            (COVER, 2) => "Arrêter",
            (COLOR, 0x4C) => if first == 1 { "Blanc plus chaud" } else { "Blanc plus froid" },
            (COLOR, _) => "Couleur choisie",
            (HUE, 0) => {
                let button = ["Allumer", "Plus clair", "Plus sombre", "Éteindre"].get(usize::from(first).checked_sub(1)?)?;
                // Un appui bref et un appui long, une fois relâchés : le reste les répète.
                return match body.get(4)? {
                    2 => Some(button.to_string()),
                    3 => Some(format!("{button} (appui long)")),
                    _ => None,
                };
            }
            _ => return None,
        }
        .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(model: &str, awake: bool, device: u16, inputs: &[u16], outputs: &[u16]) -> Node {
        let ep = Endpoint { id: 1, profile: 0x0104, device, inputs: inputs.to_vec(), outputs: outputs.to_vec() };
        Node { ieee: 0xA1, model: model.into(), awake, endpoints: vec![ep], ready: true, online: true, ..Default::default() }
    }

    fn report(n: &mut Node, cluster: u16, body: &[u8]) -> Learned {
        let raw = [&[0x18, 9, REPORT][..], body].concat();
        n.take(1, cluster, &zcl::parse(&raw).unwrap(), 1_700_000_000)
    }

    #[test]
    fn a_lamp_with_its_white_limits_reversed_still_works() {
        let mut n = node("Lampe", true, 0x010C, &[BASIC, ON_OFF, LEVEL, COLOR], &[]);
        n.expect(vec![(key(1, COLOR, 0x400A), json!(0x10)), (key(1, COLOR, 0x400B), json!(454)), (key(1, COLOR, 0x400C), json!(153)), (key(1, COLOR, 7), json!(370)), (key(1, COLOR, 8), json!(2))]);
        let c = n.card().main_entity().unwrap().control("temperature").unwrap().clone();
        assert_eq!((c.min, c.max, c.value), (Some(2200.0), Some(6550.0), json!(2700)));
        n.plan("light.1", "temperature", &json!(3000)).unwrap();
    }

    #[test]
    fn a_colour_lamp_is_shown_and_driven() {
        let mut n = node("TRADFRI bulb", true, 0x010D, &[BASIC, IDENTIFY, ON_OFF, LEVEL, COLOR], &[SCENES, 0x19]);
        n.expect(vec![(key(1, COLOR, 0x400A), json!(0x1F)), (key(1, COLOR, 0x400B), json!(153)), (key(1, COLOR, 0x400C), json!(454))]);
        report(&mut n, ON_OFF, &[0, 0, BOOL, 1]);
        report(&mut n, LEVEL, &[0, 0, U8, 127]);
        report(&mut n, COLOR, &[7, 0, U16, 0x72, 0x01, 8, 0, ENUM8, 2]);
        let d = n.card();
        assert_eq!((d.kind.as_str(), d.on, d.level, d.summary.as_str()), ("light", Some(true), Some(0.5), "50 %"));
        let l = d.main_entity().unwrap();
        assert!(l.whole);
        assert_eq!(l.control("temperature").unwrap().value, json!(2700));
        assert_eq!((l.control("temperature").unwrap().min, l.control("temperature").unwrap().max), (Some(2200.0), Some(6550.0)));
        assert!(l.control("color").unwrap().value.is_null());

        let p = n.plan("light.1", "color", &json!([0, 100])).unwrap();
        let [Step::Command { cluster: COLOR, cmd: 7, body, .. }] = &p.steps[..] else { panic!("{p:?}") };
        let x = f64::from(u16::from_le_bytes([body[0], body[1]])) / 65536.0;
        assert!((x - 0.64).abs() < 0.01, "rouge : x = {x}");
        n.expect(p.expect);
        assert_eq!(n.card().main_entity().unwrap().control("color").unwrap().value, json!([0.0, 100.0]));
        // Éteinte, elle s'allume avant de changer de couleur.
        n.expect(vec![(key(1, ON_OFF, 0), json!(false))]);
        assert_eq!(n.plan("light.1", "temperature", &json!(4000)).unwrap().steps.len(), 2);
    }

    #[test]
    fn a_metering_plug_reads_in_watts() {
        let mut n = node("TS011F", true, 0x0100, &[BASIC, ON_OFF, METERING, ELECTRIC], &[]);
        n.maker = "_TZ3000_gjnozsaz".into();
        report(&mut n, ELECTRIC, &[0x0B, 5, I16, 0x2A, 0, 5, 5, U16, 0xE7, 0, 8, 5, U16, 0xB4, 0]);
        report(&mut n, METERING, &[0, 0, U48, 0xF4, 1, 0, 0, 0, 0]);
        report(&mut n, ON_OFF, &[0, 0, BOOL, 1, 2, 0x80, ENUM8, 2]);
        let d = n.card();
        assert_eq!((d.kind.as_str(), d.maker.as_str()), ("plug", "Tuya"));
        let text = |class: &str| d.entities.iter().find(|e| e.class == class).unwrap().text.clone();
        assert_eq!((text("power"), text("energy"), text("voltage"), text("current")), ("42 W".into(), "5 kWh".into(), "231 V".into(), "0,18 A".into()));
        let p = n.plan("select.1.restart", "value", &json!(0)).unwrap();
        assert_eq!(p.steps, vec![Step::Write { ep: 1, cluster: ON_OFF, attr: 0x8002, kind: ENUM8, value: 0 }]);
    }

    #[test]
    fn a_shutter_counts_its_opening() {
        let mut n = node("volet", true, 0x0202, &[BASIC, COVER], &[]);
        report(&mut n, COVER, &[8, 0, U8, 30]);
        let d = n.card();
        assert_eq!((d.kind.as_str(), d.on, d.level, d.summary.as_str()), ("cover", Some(true), Some(0.7), "Ouvert à 70 %"));
        assert_eq!(n.plan("cover.1", "position", &json!(70)).unwrap().steps, vec![Step::Command { ep: 1, cluster: COVER, cmd: 5, body: vec![30] }]);
        // Monté à l'envers : tout s'échange.
        n.plan("switch.flip", "on", &json!(true)).unwrap();
        assert_eq!(n.card().summary, "Ouvert à 30 %");
        assert_eq!(n.plan("cover.1", "open", &Value::Null).unwrap().steps, vec![Step::Command { ep: 1, cluster: COVER, cmd: 1, body: vec![] }]);
    }

    #[test]
    fn sensors_say_what_they_watch() {
        let mut n = node("TS0203", false, 0x0402, &[POWER, ZONE], &[]);
        n.expect(vec![(key(1, ZONE, 1), json!(0x15)), (key(1, POWER, 0x21), json!(170))]);
        let m = [0x09, 1, 0, 0x01, 0, 0, 0, 0, 0];
        assert!(n.take(1, ZONE, &zcl::parse(&m).unwrap(), 0).changed);
        let d = n.card();
        assert_eq!((d.kind.as_str(), d.summary.as_str(), n.plain_name()), ("binary_sensor", "Ouvert", "Capteur d'ouverture"));
        assert_eq!(d.entities.iter().find(|e| e.id == "sensor.battery").unwrap().text, "85 %");

        let mut n = node("lumi.weather", false, 0x5F01, &[BASIC, TEMPERATURE, HUMIDITY], &[]);
        report(&mut n, TEMPERATURE, &[0, 0, I16, 0x66, 8]);
        report(&mut n, HUMIDITY, &[0, 0, U16, 0x10, 0x12]);
        // Une fonction qu'il n'avait pas annoncée, et sa pile dans un message à part.
        report(&mut n, PRESSURE, &[0, 0, I16, 0xF5, 3]);
        report(&mut n, BASIC, &[1, 0xFF, 0x42, 4, 1, U16, 0x6D, 0x0B]);
        let d = n.card();
        assert_eq!(d.summary, "21,5 °C, 46 %");
        assert!(d.entities.iter().any(|e| e.text == "1013 hPa"));
        assert_eq!(d.entities.iter().find(|e| e.id == "sensor.battery").unwrap().text, "50 %");
    }

    #[test]
    fn a_remote_says_which_button_was_pressed() {
        let mut n = node("TRADFRI remote", false, 0x0820, &[BASIC, POWER, IDENTIFY], &[ON_OFF, LEVEL, SCENES]);
        assert_eq!(n.card().summary, "Pas encore utilisé");
        let m = [0x01, 5, 5, 1, 83];
        assert_eq!(n.take(1, LEVEL, &zcl::parse(&m).unwrap(), 1_700_000_000).pressed.as_deref(), Some("Plus sombre (maintenu)"));
        // Le même message répété par la radio ne compte qu'une fois.
        assert_eq!(n.take(1, LEVEL, &zcl::parse(&m).unwrap(), 1_700_000_001), Learned::default());
        assert!(n.card().summary.starts_with("Plus sombre (maintenu), "));
        assert_eq!(n.plain_name(), "Télécommande");
    }

    #[test]
    fn several_outlets_are_numbered() {
        let mut n = node("TS011F", true, 0x0051, &[ON_OFF], &[]);
        n.endpoints.push(Endpoint { id: 2, ..n.endpoints[0].clone() });
        let names: Vec<String> = n.card().entities.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["Prise 1", "Prise 2"]);
        assert!(n.card().entities.iter().all(|e| !e.whole));
    }

    #[test]
    fn a_thermostat_offers_only_its_modes() {
        let mut n = node("TRV", false, 0x0301, &[BASIC, POWER, THERMOSTAT], &[]);
        report(&mut n, THERMOSTAT, &[0, 0, I16, 0x08, 7, 0x12, 0, I16, 0x34, 8, 0x1C, 0, ENUM8, 4, 0x1B, 0, ENUM8, 2]);
        let d = n.card();
        assert_eq!((d.kind.as_str(), d.on, d.summary.as_str()), ("climate", Some(true), "18 °C, réglé sur 21 °C"));
        let modes: Vec<String> = d.main_entity().unwrap().control("mode").unwrap().options.iter().map(|o| o.l.clone()).collect();
        assert_eq!(modes, ["Éteint", "Chauffage", "Automatique"]);
        assert!(d.with_prefs(None).confirm_on, "un chauffage demande confirmation");
        assert_eq!(n.plan("climate.1", "target", &json!(19.5)).unwrap().steps, vec![Step::Write { ep: 1, cluster: THERMOSTAT, attr: 0x12, kind: I16, value: 1950 }]);
    }

    #[test]
    fn damaged_messages_never_stop_the_server() {
        let clusters = [BASIC, ON_OFF, LEVEL, COLOR, OCCUPANCY, ZONE, TUYA, LOCK, AQARA, MULTISTATE, SIREN, HUE];
        let report = [0x18, 1, REPORT, 0, 0, 0x20, 1, 1, 0xFF, 0x42, 5, 1, 0x21, 0xE8, 0x0B, 0];
        let points = [0x09, 1, 2, 0, 1, 1, 2, 0, 4, 0, 0, 0, 215, 2, 4, 0, 1, 1];
        let mut n = 0;
        crate::noise::damaged(&[&report, &points], |m| {
            // Un seul appareil par message : les cartes coûtent plus que la lecture.
            n += 1;
            let maker = ["LUMI", "_TZE200_abcdefgh", "Signify Netherlands B.V."][n % 3];
            let mut node = Node { maker: maker.into(), ..node("lumi.x", n % 2 == 0, 0x0100, &clusters, &[ON_OFF, LEVEL]) };
            if let Some(p) = zcl::parse(m) {
                for (i, c) in clusters.iter().enumerate() {
                    node.take([1, 0, 255][i % 3], *c, &p, 1);
                }
            }
            node.card();
        });
    }
}
