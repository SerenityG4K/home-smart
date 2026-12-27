//! Un appareil Matter : ce qu'il a dit de lui (`Node`), traduit en tuiles et en commandes communes,
//! et une commande traduite en messages (`plan`). Un pont donne une tuile à chacun de ses appareils.

use crate::ha::{HaDevice, HaEntity, HaInfo};
use crate::native::entity::{self as e, Detector, Measure};
use crate::native::{info, Protocol};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const IDENTIFY: u32 = 0x0003;
pub const ON_OFF: u32 = 0x0006;
pub const LEVEL: u32 = 0x0008;
const DESCRIPTOR: u32 = 0x001D;
pub const BASIC: u32 = 0x0028;
const BATTERY: u32 = 0x002F;
const WIFI: u32 = 0x0036;
pub const BRIDGED: u32 = 0x0039;
pub const SWITCH: u32 = 0x003B;
pub const CONTACT: u32 = 0x0045;
const MODE_SELECT: u32 = 0x0050;
const RUN_MODE: u32 = 0x0054;
const CLEAN_MODE: u32 = 0x0055;
const SET_TEMPERATURE: u32 = 0x0056;
const AIR: u32 = 0x005B;
pub const SMOKE: u32 = 0x005C;
const PROGRAM: u32 = 0x0060;
const ROBOT: u32 = 0x0061;
const VALVE: u32 = 0x0081;
pub const POWER: u32 = 0x0090;
pub const ENERGY: u32 = 0x0091;
pub const LOCK: u32 = 0x0101;
pub const COVER: u32 = 0x0102;
pub const THERMOSTAT: u32 = 0x0201;
pub const FAN: u32 = 0x0202;
pub const COLOR: u32 = 0x0300;
const LIGHT: u32 = 0x0400;
pub const TEMPERATURE: u32 = 0x0402;
const PRESSURE: u32 = 0x0403;
const FLOW: u32 = 0x0404;
pub const HUMIDITY: u32 = 0x0405;
const PRESENCE: u32 = 0x0406;
pub const PM25: u32 = 0x042A;

/// Choix proposés par l'appareil lui-même : groupe de fonctions, nom affiché.
const MODES: [(u32, &str); 8] = [
    (MODE_SELECT, "Mode"),
    (0x0049, "Cuisson"),
    (0x0051, "Programme"),
    (0x0052, "Mode"),
    (0x0059, "Programme"),
    (0x005E, "Cuisson"),
    (0x009D, "Mode de charge"),
    (0x009E, "Mode"),
];

/// Polluants : groupe, mesure, et ce qu'il faut pour passer de ppm ou de mg/m³ à l'unité affichée.
const POLLUTANTS: [(u32, Measure); 10] = [
    (0x040C, m("carbon_monoxide", "Monoxyde de carbone", "ppm", 1)),
    (0x040D, e::CO2),
    (0x0413, m("nitrogen_dioxide", "Dioxyde d'azote", "ppm", 2)),
    (0x0415, m("ozone", "Ozone", "ppm", 2)),
    (PM25, e::PM25),
    (0x042B, m("volatile_organic_compounds", "Formaldéhyde", "ppm", 2)),
    (0x042C, m("pm1", "Particules très fines (PM1)", "µg/m³", 0)),
    (0x042D, m("pm10", "Particules (PM10)", "µg/m³", 0)),
    (0x042E, m("volatile_organic_compounds", "Composés organiques volatils", "ppm", 2)),
    (0x042F, m("radon", "Radon", "Bq/m³", 0)),
];

const fn m(class: &'static str, name: &'static str, unit: &'static str, digits: usize) -> Measure {
    Measure { class, name, unit, digits }
}

const FROST: Detector = Detector { class: "cold", name: "Gel", quiet: "Pas de gel", active: "Risque de gel" };
const RAIN: Detector = Detector { class: "moisture", name: "Pluie", quiet: "Pas de pluie", active: "Il pleut" };

/// Ce qui ne sert pas ici : administration, réseau, compteurs techniques. Rien de cela n'est gardé.
pub fn useful(ep: u16, cluster: u32) -> bool {
    match cluster {
        // Droits, certificats, clés de groupe, mises à jour, horloge.
        0x001E | 0x001F | 0x0029..=0x002E | 0x0030..=0x0035 | 0x0037 | 0x0038 | 0x003C | 0x003E | 0x003F | 0x0046 => false,
        // Groupes et scènes : gérés par les programmes de HomeSmart.
        0x0004 | 0x0005 | 0x0062 => false,
        WIFI => ep == 0,
        // Fonctions propres à un fabricant : personne ne sait les lire.
        c => c <= 0xFFFF,
    }
}

/// Une valeur d'un message.
#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Uint(u64),
    Int(i64),
    Null,
}

/// Un message à envoyer pour réaliser une commande.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Invoke { ep: u16, cluster: u32, cmd: u32, fields: Vec<(u8, Field)> },
    Write { ep: u16, cluster: u32, attr: u32, value: Field },
}

/// Une commande, traduite.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Ce qu'elle change, montré sans attendre que l'appareil le dise.
    pub expect: Vec<(String, Value)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Node {
    /// Son numéro chez HomeSmart, tiré au hasard à l'ajout.
    #[serde(rename = "id")]
    pub key: String,
    /// Son numéro sur le réseau Matter.
    pub node: u64,
    /// Dernières valeurs connues, par `key`.
    #[serde(default)]
    pub attrs: BTreeMap<String, Value>,
    /// Dernier appui, par partie.
    #[serde(default)]
    pub pressed: BTreeMap<u16, (String, u64)>,
    /// Numéro du dernier événement reçu : les anciens sont répétés à chaque reconnexion.
    #[serde(default)]
    pub event: u64,
    #[serde(skip)]
    pub online: bool,
}

pub fn key(ep: u16, cluster: u32, attr: u32) -> String {
    format!("{ep}/{cluster:04x}/{attr:04x}")
}

impl Node {
    pub fn id(&self) -> String {
        format!("{}{}", Protocol::Matter.prefix(), self.key)
    }

    /// L'identifiant d'un appareil relié par ce pont.
    fn child(&self, ep: u16) -> String {
        format!("{}-{ep}", self.id())
    }

    fn get(&self, ep: u16, cluster: u32, attr: u32) -> Option<&Value> {
        self.attrs.get(&key(ep, cluster, attr))
    }

    pub fn attr(&self, ep: u16, cluster: u32, attr: u32) -> Option<f64> {
        match self.get(ep, cluster, attr)? {
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            v => v.as_f64(),
        }
    }

    fn flag(&self, ep: u16, cluster: u32, attr: u32) -> Option<bool> {
        self.attr(ep, cluster, attr).map(|v| v != 0.0)
    }

    fn text(&self, ep: u16, cluster: u32, attr: u32) -> Option<&str> {
        self.get(ep, cluster, attr)?.as_str().map(str::trim).filter(|s| !s.is_empty())
    }

    fn features(&self, ep: u16, cluster: u32) -> u32 {
        self.attr(ep, cluster, 0xFFFC).unwrap_or(0.0) as u32
    }

    fn list(&self, ep: u16, attr: u32) -> impl Iterator<Item = &Value> {
        self.get(ep, DESCRIPTOR, attr).and_then(Value::as_array).into_iter().flatten()
    }

    fn has(&self, ep: u16, cluster: u32) -> bool {
        self.list(ep, 1).any(|c| c.as_u64() == Some(cluster.into()))
    }

    /// Genres de cette partie, dans la norme.
    fn kinds(&self, ep: u16) -> Vec<u32> {
        self.list(ep, 0).filter_map(|t| t.get("0")?.as_u64()).map(|t| t as u32).collect()
    }

    /// Parties de l'appareil, dans l'ordre.
    fn endpoints(&self) -> BTreeSet<u16> {
        self.attrs.keys().filter(|k| k.ends_with("/001d/0001")).filter_map(|k| k.split('/').next()?.parse().ok()).collect()
    }

    pub fn ready(&self) -> bool {
        !self.endpoints().is_empty()
    }

    fn parts(&self, ep: u16) -> impl Iterator<Item = u16> + '_ {
        self.list(ep, 3).filter_map(Value::as_u64).map(|p| p as u16)
    }

    /// Les parties de chaque appareil relié par ce pont, avec celle qui le représente.
    fn bridged(&self) -> Vec<(u16, Vec<u16>)> {
        let all = self.endpoints();
        let heads: BTreeSet<u16> = all.iter().copied().filter(|p| *p != 0 && self.has(*p, BRIDGED)).collect();
        heads
            .iter()
            .map(|head| {
                let (mut mine, mut next) = (vec![*head], vec![*head]);
                while let Some(p) = next.pop() {
                    for q in self.parts(p).filter(|q| all.contains(q) && !heads.contains(q)) {
                        if !mine.contains(&q) {
                            mine.push(q);
                            next.push(q);
                        }
                    }
                }
                mine.sort_unstable();
                (*head, mine)
            })
            .collect()
    }

    // ---- Tuiles et commandes -------------------------------------------------------------------

    /// Ses tuiles : lui-même, puis chaque appareil qu'il relie.
    pub fn cards(&self) -> Vec<HaDevice> {
        let bridged = self.bridged();
        let taken: BTreeSet<u16> = bridged.iter().flat_map(|(_, all)| all.iter().copied()).collect();
        let own: Vec<u16> = self.endpoints().into_iter().filter(|p| !taken.contains(p)).collect();
        let mut out = vec![self.card(0, BASIC, self.id(), &own, bridged.len())];
        out.extend(bridged.iter().map(|(head, all)| self.card(*head, BRIDGED, self.child(*head), all, 0)));
        out
    }

    fn card(&self, head: u16, about: u32, id: String, parts: &[u16], children: usize) -> HaDevice {
        let text = |attr| self.text(head, about, attr).unwrap_or_default().to_string();
        let mut d = HaDevice {
            id,
            entry: Protocol::Matter.id().into(),
            domain: Protocol::Matter.id().into(),
            integration: Protocol::Matter.name().into(),
            maker: text(1),
            model: text(3),
            version: text(10),
            online: self.online && (about == BASIC || self.flag(head, BRIDGED, 0x11) != Some(false)),
            ..Default::default()
        };
        if !self.ready() {
            (d.name, d.kind, d.summary) = ("Nouvel appareil Matter".into(), "generic".into(), "Pas encore lu".into());
            return d;
        }
        for ep in parts {
            self.describe(*ep, &mut d.entities);
        }
        self.describe_whole(head, parts, children, &mut d.entities);
        e::number(&mut d.entities);
        let mut d = e::finish(d);
        let plain = if children > 0 { Some("Pont") } else { e::plain_name(&d) };
        d.name = [text(5).as_str(), plain.unwrap_or_default(), d.model.as_str(), "Appareil Matter"].into_iter().find(|n| !n.is_empty()).unwrap_or_default().to_string();
        d
    }

    fn describe(&self, ep: u16, out: &mut Vec<HaEntity>) {
        let kinds = self.kinds(ep);
        let is = |all: &[u32]| kinds.iter().any(|k| all.contains(k));
        let has = |c| self.has(ep, c);
        let id = |kind: &str| format!("{kind}.{ep}");
        if has(SWITCH) {
            out.push(e::event(&id("event"), "Bouton", self.pressed.get(&ep).map(|(t, at)| (t.as_str(), *at))));
        }
        if has(LOCK) {
            self.lock(ep, out);
        }
        if has(COVER) {
            out.push(self.cover(ep));
        }
        if has(THERMOSTAT) {
            out.push(self.climate(ep));
            out.push(e::sensor(&format!("sensor.{ep}.local"), e::TEMPERATURE, self.attr(ep, THERMOSTAT, 0).map(|v| v / 100.0)));
        }
        if has(FAN) {
            out.push(self.fan(ep));
        }
        if has(VALVE) {
            out.push(self.valve(ep));
        }
        if has(RUN_MODE) || has(ROBOT) {
            out.push(self.robot(ep));
        }
        if has(ON_OFF) && !has(FAN) && !has(THERMOSTAT) {
            // Un ventilateur, un appareil ménager ou une enceinte se règlent en niveaux sans éclairer.
            let plug = is(&[0x010A, 0x010B, 0x010F, 0x0110]);
            let other = is(&[0x0022, 0x0023, 0x0028, 0x0070, 0x0073, 0x0075, 0x0077, 0x007C, 0x0303]);
            let light = is(&[0x0100, 0x0101, 0x010C, 0x010D]) || has(COLOR) || has(LEVEL) && !plug && !other;
            out.push(if light { self.light(ep) } else { self.outlet(ep, &kinds) });
        }
        if has(PROGRAM) {
            out.push(self.program(ep));
        }
        if has(SET_TEMPERATURE) && self.features(ep, SET_TEMPERATURE) & 1 != 0 {
            let limit = |attr, usual: f64| self.attr(ep, SET_TEMPERATURE, attr).map_or(usual, |v| v / 100.0);
            let now = self.attr(ep, SET_TEMPERATURE, 0).map(|v| v / 100.0);
            let step = limit(3, 0.5).max(0.1);
            let c = vec![e::range("value", "Température voulue", now, (limit(1, 0.0), limit(2, 100.0), step), "°C")];
            out.push(e::state(e::entity(&id("number"), "Température voulue", c), "", now.map_or("Inconnue".into(), |v| format!("{} °C", e::num(v, 1)))));
        }
        for (cluster, name) in MODES {
            if has(cluster) {
                out.push(self.modes(ep, cluster, name));
            }
        }
        self.sensors(ep, &kinds, out);
        self.settings(ep, out);
    }

    fn light(&self, ep: u16) -> HaEntity {
        let on = self.flag(ep, ON_OFF, 0);
        let mut c = vec![e::onoff(on)];
        if self.has(ep, LEVEL) {
            c.push(e::powers(e::range("brightness", "Luminosité", self.level(ep), (1.0, 100.0, 1.0), "%")));
        }
        let (colour, white) = self.colours(ep);
        let mode = self.attr(ep, COLOR, 8).unwrap_or(if colour { 0.0 } else { 2.0 }) as u8;
        if white {
            let (min, max) = self.whites(ep);
            let now = self.attr(ep, COLOR, 7).filter(|m| *m > 0.0 && mode == 2).map(|m| round_k(1e6 / m).clamp(min, max));
            let mut w = e::powers(e::range("temperature", "Température de blanc", now, (min, max, 50.0), "K"));
            w.style = Some("white".into());
            c.push(w);
        }
        if colour {
            let pair = |a, b| Some((self.attr(ep, COLOR, a)?, self.attr(ep, COLOR, b)?));
            let now = match mode {
                0 => pair(0, 1).map(|(h, s)| json!([(h / 254.0 * 360.0).round() % 360.0, (s / 254.0 * 100.0).round()])),
                1 => pair(3, 4).map(|(x, y)| {
                    let (h, s) = e::xy_to_hs(x / 65536.0, y / 65536.0);
                    json!([h, s])
                }),
                _ => None,
            };
            c.push(e::powers(e::control("color", "color", "Couleur", now.unwrap_or(Value::Null))));
        }
        let (s, t) = e::on_text(on);
        e::state(e::entity(&format!("light.{ep}"), "Lumière", c), s, t)
    }

    /// Niveau en pour cent ; une lampe allumée ne tombe jamais à 0.
    fn level(&self, ep: u16) -> Option<f64> {
        self.attr(ep, LEVEL, 0).map(|v| (v / 254.0 * 100.0).round().clamp(1.0, 100.0))
    }

    /// (couleur, température de blanc).
    fn colours(&self, ep: u16) -> (bool, bool) {
        if !self.has(ep, COLOR) {
            return (false, false);
        }
        let can = self.attr(ep, COLOR, 0x400A).map_or_else(|| self.features(ep, COLOR), |v| v as u32);
        (can & 0b1001 != 0, can & 0b1_0000 != 0)
    }

    fn whites(&self, ep: u16) -> (f64, f64) {
        let limit = |attr, usual: f64| self.attr(ep, COLOR, attr).filter(|m| (50.0..1000.0).contains(m)).unwrap_or(usual);
        // Certaines lampes annoncent les deux bornes à l'envers.
        let (a, b) = (round_k(1e6 / limit(0x400C, 500.0)), round_k(1e6 / limit(0x400B, 153.0)));
        (a.min(b), a.max(b))
    }

    fn outlet(&self, ep: u16, kinds: &[u32]) -> HaEntity {
        let on = self.flag(ep, ON_OFF, 0);
        let is = |all: &[u32]| kinds.iter().any(|k| all.contains(k));
        let (class, name) = match () {
            _ if is(&[0x010A, 0x010B]) || self.has(ep, POWER) => ("outlet", "Prise"),
            _ if is(&[0x0022]) => ("switch", "Son"),
            _ if is(&[0x0303]) => ("switch", "Pompe"),
            _ if is(&[0x0023, 0x0028, 0x0070, 0x0073, 0x0075, 0x0077, 0x007C]) => ("switch", "Marche"),
            _ => ("switch", "Interrupteur"),
        };
        let mut c = vec![e::onoff(on)];
        if self.has(ep, LEVEL) {
            c.push(e::powers(e::range("brightness", if name == "Son" { "Volume" } else { "Niveau" }, self.level(ep), (1.0, 100.0, 1.0), "%")));
        }
        let (s, t) = e::on_text(on);
        HaEntity { class: class.into(), ..e::state(e::entity(&format!("switch.{ep}"), name, c), s, t) }
    }

    fn cover(&self, ep: u16) -> HaEntity {
        // La norme compte la fermeture, en centièmes de pour cent.
        let opening = |fine, coarse| self.attr(ep, COVER, fine).map(|v| v / 100.0).or(self.attr(ep, COVER, coarse)).map(|v| (100.0 - v).clamp(0.0, 100.0));
        let (lift, tilt) = (opening(0x0E, 0x08), opening(0x0F, 0x09));
        let can = self.features(ep, COVER);
        let mut c = vec![e::button("open", "Ouvrir"), e::button("stop", "Arrêter"), e::button("close", "Fermer")];
        if can & 0b0100 != 0 {
            c.push(e::range("position", "Ouverture", lift.map(f64::round), (0.0, 100.0, 1.0), "%"));
        }
        if can & 0b1_0000 != 0 {
            c.push(e::range("tilt", "Inclinaison", tilt.map(f64::round), (0.0, 100.0, 1.0), "%"));
        }
        let name = match self.attr(ep, COVER, 0).unwrap_or(255.0) as u8 {
            0..=3 | 7 | 8 => "Store",
            4 => "Rideau",
            5 => "Store banne",
            9 => "Écran",
            _ => "Volet",
        };
        let (s, t) = e::cover_text(lift.or(tilt).map(f64::round));
        let mut x = e::state(e::entity(&format!("cover.{ep}"), name, c), s, t);
        match self.attr(ep, COVER, 0x0A).unwrap_or(0.0) as u8 & 3 {
            1 => x.info.push(info("En ce moment", "S'ouvre")),
            2 => x.info.push(info("En ce moment", "Se ferme")),
            _ => {}
        }
        x
    }

    fn lock(&self, ep: u16, out: &mut Vec<HaEntity>) {
        let (s, t) = match self.attr(ep, LOCK, 0).map(|v| v as u8) {
            Some(1) => ("locked", "Verrouillé"),
            Some(2 | 3) => ("unlocked", "Déverrouillé"),
            Some(0) => ("jammed", "Mal fermée"),
            _ => ("unknown", "Inconnu"),
        };
        let c = vec![e::button("lock", "Verrouiller"), e::asks(e::button("unlock", "Déverrouiller"), "Déverrouiller la porte ?")];
        let mut x = e::state(e::entity(&format!("lock.{ep}"), "Serrure", c), s, t);
        if self.needs_pin(ep) {
            x.info.push(info("À savoir", "Cette serrure exige son code pour s'ouvrir à distance"));
        }
        out.push(x);
        if let Some(door) = self.get(ep, LOCK, 3) {
            out.push(e::detector(&format!("binary_sensor.{ep}.door"), Detector { name: "Porte", quiet: "Fermée", active: "Ouverte", ..e::OPENING }, door.as_u64().map(|d| d != 1)));
        }
    }

    fn needs_pin(&self, ep: u16) -> bool {
        self.flag(ep, LOCK, 0x33) == Some(true)
    }

    /// Modes que ce thermostat accepte : (valeur, nom commun, nom affiché).
    fn climates(&self, ep: u16) -> Vec<(u64, &'static str, &'static str)> {
        let can = self.features(ep, THERMOSTAT);
        let known = [(0, "off", "Éteint", 0), (4, "heat", "Chauffage", 1), (3, "cool", "Climatisation", 2), (1, "auto", "Automatique", 0x20)];
        known.into_iter().filter(|(.., need)| *need == 0 || can & need != 0).map(|(v, n, t, _)| (v, n, t)).collect()
    }

    fn climate(&self, ep: u16) -> HaEntity {
        let modes = self.climates(ep);
        let raw = self.attr(ep, THERMOSTAT, 0x1C).map(|v| v as u64);
        let now = raw.and_then(|v| modes.iter().find(|m| m.0 == v)).copied();
        let options: Vec<(&str, &str)> = modes.iter().map(|m| (m.1, m.2)).collect();
        let mut c = vec![e::powers(e::choice("mode", "Mode", now.map(|m| m.1), &options))];
        let limit = |attrs: [u32; 2], usual: f64| attrs.into_iter().find_map(|a| self.attr(ep, THERMOSTAT, a)).map_or(usual, |v| v / 100.0);
        let set = |attr| self.attr(ep, THERMOSTAT, attr).map(|v| v / 100.0);
        let heat = |k, label| e::range(k, label, set(0x12), (limit([0x15, 3], 7.0), limit([0x16, 4], 30.0), 0.5), "°C");
        let cool = |k, label| e::range(k, label, set(0x11), (limit([0x17, 5], 16.0), limit([0x18, 6], 32.0), 0.5), "°C");
        match (now.map(|m| m.1), self.features(ep, THERMOSTAT) & 3) {
            (Some("auto"), 3) => c.extend([heat("low", "Température minimale"), cool("high", "Température maximale")]),
            (Some("cool"), _) | (_, 2) => c.push(cool("target", "Température voulue")),
            _ => c.push(heat("target", "Température voulue")),
        }
        let (s, t) = now.map(|m| (m.1, m.2)).unwrap_or(match raw {
            Some(5) => ("heat", "Chauffage d'appoint"),
            Some(7) => ("fan_only", "Ventilation"),
            Some(8) => ("dry", "Déshumidification"),
            _ => ("unknown", "Inconnu"),
        });
        let mut x = e::state(e::entity(&format!("climate.{ep}"), "Thermostat", c), s, t);
        if let Some(r) = self.attr(ep, THERMOSTAT, 0x29) {
            let r = r as u16;
            x.info.push(info("En ce moment", if r & 0b1001 != 0 { "Chauffe" } else if r & 0b1_0010 != 0 { "Refroidit" } else { "En attente" }));
        }
        x
    }

    fn fan_modes(&self, ep: u16) -> &'static [(u64, &'static str)] {
        const ALL: [(u64, &str); 4] = [(1, "Lente"), (2, "Moyenne"), (3, "Rapide"), (5, "Automatique")];
        const NO_MIDDLE: [(u64, &str); 3] = [(1, "Lente"), (3, "Rapide"), (5, "Automatique")];
        match self.attr(ep, FAN, 1).unwrap_or(2.0) as u8 {
            0 => &ALL[..3],
            1 => &NO_MIDDLE[..2],
            2 => &ALL,
            3 => &NO_MIDDLE,
            4 => &NO_MIDDLE[1..],
            _ => &NO_MIDDLE[1..2],
        }
    }

    fn fan(&self, ep: u16) -> HaEntity {
        let mode = self.attr(ep, FAN, 0).map(|m| m as u64);
        let on = mode.map(|m| m != 0);
        // Sans vitesse choisie (mode automatique), celle du moment.
        let speed = self.attr(ep, FAN, 2).or(self.attr(ep, FAN, 3));
        let mut c = vec![e::onoff(on), e::powers(e::range("speed", "Vitesse", speed, (0.0, 100.0, 1.0), "%"))];
        c.push(e::powers(e::choice("preset", "Allure", mode.filter(|m| *m != 0), self.fan_modes(ep))));
        let can = self.features(ep, FAN);
        if can & 4 != 0 {
            c.push(e::switch("oscillate", "Oscillation", self.flag(ep, FAN, 8)));
        }
        if can & 8 != 0 {
            c.push(e::choice("wind", "Souffle", self.attr(ep, FAN, 0x0A).map(|v| v as u64), &[(0, "Régulier"), (1, "Brise de nuit"), (2, "Brise naturelle")]));
        }
        if can & 0x20 != 0 {
            c.push(e::choice("direction", "Sens", self.attr(ep, FAN, 0x0B).map(|v| v as u64), &[(0, "Vers l'avant"), (1, "Vers l'arrière")]));
        }
        let (s, t) = e::on_text(on);
        e::state(e::entity(&format!("fan.{ep}"), "Ventilateur", c), s, t)
    }

    fn valve(&self, ep: u16) -> HaEntity {
        let now = self.attr(ep, VALVE, 4).map(|v| v as u8);
        let c = vec![e::asks(e::button("open", "Ouvrir"), "Ouvrir la vanne ?"), e::button("close", "Fermer")];
        let (s, t) = match now {
            Some(0) => ("closed", "Fermée"),
            Some(1) => ("open", "Ouverte"),
            Some(2) => ("opening", "En mouvement"),
            _ => ("unknown", "Inconnu"),
        };
        e::state(e::entity(&format!("valve.{ep}"), "Vanne", c), s, t)
    }

    // ---- Robots, électroménager ----------------------------------------------------------------

    /// Les choix d'un groupe de modes : (numéro, nom, sens dans la norme).
    fn mode_list(&self, ep: u16, cluster: u32) -> Vec<(u64, String, Vec<u64>)> {
        // « Mode Select » range sa liste une case plus loin que les autres.
        let all = self.get(ep, cluster, if cluster == MODE_SELECT { 2 } else { 0 }).and_then(Value::as_array);
        let read = |m: &Value| {
            let tags = m.get("2").and_then(Value::as_array).into_iter().flatten().filter_map(|t| t.get("1")?.as_u64()).collect();
            Some((m.get("1")?.as_u64()?, m.get("0")?.as_str()?.trim().to_string(), tags))
        };
        all.into_iter().flatten().filter_map(read).collect()
    }

    fn mode_now(&self, ep: u16, cluster: u32) -> Option<u64> {
        self.attr(ep, cluster, if cluster == MODE_SELECT { 3 } else { 1 }).map(|v| v as u64)
    }

    fn mode_choice(&self, ep: u16, cluster: u32, k: &str, label: &str) -> crate::ha::HaControl {
        let list = self.mode_list(ep, cluster);
        let options: Vec<(u64, &str)> = list.iter().map(|(v, l, _)| (*v, l.as_str())).collect();
        e::choice(k, label, self.mode_now(ep, cluster), &options)
    }

    fn modes(&self, ep: u16, cluster: u32, name: &str) -> HaEntity {
        let name = self.text(ep, cluster, 0).filter(|_| cluster == MODE_SELECT).unwrap_or(name).to_string();
        let now = self.mode_now(ep, cluster);
        let text = self.mode_list(ep, cluster).into_iter().find(|m| Some(m.0) == now).map_or("Inconnu".into(), |m| m.1);
        e::state(e::entity(&format!("select.{ep}.{cluster:04x}"), &name, vec![self.mode_choice(ep, cluster, "value", "Choix")]), &now.map(|n| n.to_string()).unwrap_or_default(), text)
    }

    /// Ce que fait la machine : l'état qu'elle nomme elle-même, sinon celui de la norme.
    fn activity(&self, ep: u16, cluster: u32) -> (&'static str, String) {
        let Some(now) = self.attr(ep, cluster, 4).map(|v| v as u64) else { return ("unknown", "Inconnu".into()) };
        let (s, t) = match now {
            0 => ("idle", "À l'arrêt"),
            1 => ("running", "En marche"),
            2 => ("paused", "En pause"),
            3 => ("error", "En panne"),
            0x40 => ("returning", "Rentre à sa base"),
            0x41 => ("charging", "En charge"),
            0x42 => ("docked", "À sa base"),
            0x43 => ("docked", "Vide son bac"),
            0x44 => ("docked", "Lave ses serpillières"),
            0x45 => ("docked", "Remplit son réservoir"),
            _ => ("running", ""),
        };
        let own = || self.get(ep, cluster, 3)?.as_array()?.iter().find(|x| x.get("0").and_then(Value::as_u64) == Some(now))?.get("1")?.as_str();
        (s, if t.is_empty() { own().unwrap_or("Occupé").to_string() } else { t.to_string() })
    }

    fn fault(&self, ep: u16, cluster: u32) -> Option<HaInfo> {
        let err = self.get(ep, cluster, 5)?;
        let n = err.get("0")?.as_u64().filter(|n| *n != 0)?;
        let known = match n {
            1 => "Ne peut pas démarrer ou reprendre",
            2 => "N'a pas pu finir",
            3 => "Commande impossible dans cet état",
            0x40 => "Ne trouve pas sa base",
            0x41 => "Coincé",
            0x42 => "Bac à poussière absent",
            0x43 => "Bac à poussière plein",
            0x44 => "Réservoir d'eau vide",
            0x45 => "Réservoir d'eau absent",
            _ => "",
        };
        let own = err.get("1").and_then(Value::as_str).filter(|t| !t.is_empty());
        Some(info("Problème", if known.is_empty() { own.map_or(format!("Erreur {n}"), str::to_string) } else { known.into() }))
    }

    fn robot(&self, ep: u16) -> HaEntity {
        let (s, t) = self.activity(ep, ROBOT);
        let mut c = vec![e::powers(e::button("start", "Aspirer"))];
        if self.has(ep, ROBOT) {
            c.push(e::button("pause", "Pause"));
        }
        c.push(e::button("dock", "À la base"));
        if self.has(ep, CLEAN_MODE) {
            c.push(self.mode_choice(ep, CLEAN_MODE, "clean", "Nettoyage"));
        }
        let mut x = e::state(e::entity(&format!("vacuum.{ep}"), "Aspirateur", c), s, t);
        x.info.extend(self.fault(ep, ROBOT));
        x
    }

    fn program(&self, ep: u16) -> HaEntity {
        let (s, t) = self.activity(ep, PROGRAM);
        let c = vec![
            e::powers(e::asks(e::button("start", "Lancer"), "Lancer le programme ?")),
            e::button("pause", "Pause"),
            e::powers(e::button("resume", "Reprendre")),
            e::button("stop", "Arrêter"),
        ];
        let mut x = e::state(e::entity(&format!("sensor.{ep}.program"), "Programme en cours", c), s, t);
        let phase = self.attr(ep, PROGRAM, 1).and_then(|i| self.get(ep, PROGRAM, 0)?.get(i as usize)?.as_str());
        x.info.extend(phase.map(|p| info("Étape", p)));
        x.info.extend(self.attr(ep, PROGRAM, 2).filter(|v| *v > 0.0).map(|v| info("Temps restant", crate::kinds::fmt_secs(v as u64))));
        x.info.extend(self.fault(ep, PROGRAM));
        x
    }

    // ---- Mesures et détecteurs -------------------------------------------------------------------

    fn sensors(&self, ep: u16, kinds: &[u32], out: &mut Vec<HaEntity>) {
        let mut add = |cluster: u32, what: Measure, v: Option<f64>| {
            if self.has(ep, cluster) {
                out.push(e::sensor(&format!("sensor.{ep}.{cluster:04x}"), what, v));
            }
        };
        let raw = |c| self.attr(ep, c, 0);
        add(TEMPERATURE, e::TEMPERATURE, raw(TEMPERATURE).map(|v| v / 100.0));
        add(HUMIDITY, e::HUMIDITY, raw(HUMIDITY).map(|v| v / 100.0));
        add(PRESSURE, e::PRESSURE, raw(PRESSURE));
        add(FLOW, m("volume_flow_rate", "Débit", "m³/h", 1), raw(FLOW).map(|v| v / 10.0));
        // La norme compte la lumière sur une échelle logarithmique.
        add(LIGHT, e::LIGHT, raw(LIGHT).map(|v| if v <= 0.0 { 0.0 } else { 10f64.powf((v - 1.0) / 10_000.0) }));
        for (cluster, what) in POLLUTANTS {
            let unit = self.attr(ep, cluster, 8).map(|v| v as u8);
            // Unités de la norme : ppm, ppb, ppt, mg/m³, µg/m³, ng/m³ ; sans conversion possible, la sienne.
            let (factor, shown) = match (what.unit, unit) {
                (_, None) | ("ppm", Some(0)) | ("µg/m³", Some(4)) => (1.0, what.unit),
                ("ppm", Some(1)) => (1e-3, "ppm"),
                ("ppm", Some(2)) => (1e-6, "ppm"),
                ("µg/m³", Some(3)) => (1e3, "µg/m³"),
                ("µg/m³", Some(5)) => (1e-3, "µg/m³"),
                (_, Some(3)) => (1.0, "mg/m³"),
                (_, Some(4)) => (1.0, "µg/m³"),
                _ => (1.0, what.unit),
            };
            add(cluster, Measure { unit: shown, ..what }, raw(cluster).map(|v| v * factor));
        }
        // Puissance en milliwatts, énergie en milliwattheures.
        add(POWER, e::POWER, self.attr(ep, POWER, 8).map(|v| v / 1e3));
        let energy = |attr: u32| self.get(ep, ENERGY, attr).and_then(|v| v.get("0")?.as_f64()).map(|v| v / 1e6);
        add(ENERGY, e::ENERGY, energy(1));
        if self.has(ep, ENERGY) && self.features(ep, ENERGY) & 2 != 0 {
            out.push(e::sensor(&format!("sensor.{ep}.exported"), Measure { name: "Énergie produite", ..e::ENERGY }, energy(2)));
        }
        if self.has(ep, POWER) {
            for (attrs, id, what) in [([0x0B, 4], "voltage", e::VOLTAGE), ([0x0C, 5], "current", e::CURRENT)] {
                if attrs.iter().any(|a| self.get(ep, POWER, *a).is_some()) {
                    let v = attrs.iter().find_map(|a| self.attr(ep, POWER, *a)).map(|v| v / 1e3);
                    out.push(e::diagnostic(e::sensor(&format!("sensor.{ep}.{id}"), what, v)));
                }
            }
        }
        if self.has(ep, AIR) {
            const WORDS: [&str; 7] = ["Inconnue", "Bonne", "Correcte", "Moyenne", "Mauvaise", "Très mauvaise", "Extrêmement mauvaise"];
            let v = raw(AIR).unwrap_or(0.0) as usize;
            out.push(HaEntity { class: "aqi".into(), ..e::state(e::entity(&format!("sensor.{ep}.air"), "Qualité de l'air", Vec::new()), &v.to_string(), WORDS[v.min(6)]) });
        }
        if self.has(ep, PRESENCE) {
            out.push(e::detector(&format!("binary_sensor.{ep}.presence"), e::PRESENCE, raw(PRESENCE).map(|v| v as u8 & 1 != 0)));
        }
        if self.has(ep, CONTACT) {
            let on = self.flag(ep, CONTACT, 0);
            // « Vrai » veut dire fermé pour une porte, et alerte pour les autres.
            let (what, on) = match kinds.iter().find(|k| [0x15, 0x41, 0x43, 0x44].contains(*k)) {
                Some(0x41) => (FROST, on),
                Some(0x43) => (e::LEAK, on),
                Some(0x44) => (RAIN, on),
                _ => (e::OPENING, on.map(|c| !c)),
            };
            out.push(e::detector(&format!("binary_sensor.{ep}.contact"), what, on));
        }
        if self.has(ep, SMOKE) {
            let can = self.features(ep, SMOKE);
            let alarm = |attr| self.attr(ep, SMOKE, attr).map(|v| v != 0.0);
            for (need, attr, id, what) in [(1, 1, "smoke", e::SMOKE), (2, 2, "co", e::MONOXIDE)] {
                if can & need != 0 {
                    out.push(e::detector(&format!("binary_sensor.{ep}.{id}"), what, alarm(attr)));
                }
            }
            let fault = Detector { class: "problem", name: "État du détecteur", quiet: "En bon état", active: "En panne" };
            let old = Detector { class: "problem", name: "Fin de vie", quiet: "Encore bon", active: "À remplacer" };
            out.push(e::diagnostic(e::detector(&format!("binary_sensor.{ep}.fault"), fault, alarm(6))));
            out.push(e::diagnostic(e::detector(&format!("binary_sensor.{ep}.old"), old, alarm(7))));
            if self.get(ep, SMOKE, 5).is_some() {
                out.push(e::config(e::state(e::entity(&format!("button.{ep}.test"), "Tester l'alarme", vec![e::asks(e::button("press", "Lancer"), "Lancer le test ? L'alarme peut sonner fort.")]), "", if alarm(5) == Some(true) { "Test en cours" } else { "" })));
            }
        }
    }

    fn settings(&self, ep: u16, out: &mut Vec<HaEntity>) {
        if let Some(v) = self.get(ep, ON_OFF, 0x4003) {
            // « Nul » : il reprend l'état d'avant.
            let now = v.as_u64().map_or(255, |v| v as i64);
            let options = [(0, "Rester éteint"), (1, "S'allumer"), (255, "Reprendre l'état d'avant")];
            let text = options.iter().find(|o| o.0 == now).map_or("Autre réglage", |o| o.1);
            out.push(e::config(e::state(e::entity(&format!("select.{ep}.restart"), "Après une coupure de courant", vec![e::choice("value", "Choix", Some(now), &options)]), "", text)));
        }
        if let Some(mode) = self.attr(ep, COVER, 0x17) {
            let on = mode as u8 & 1 != 0;
            out.push(e::config(e::state(e::entity(&format!("switch.{ep}.flip"), "Sens inversé", vec![e::switch("on", "Inversé", Some(on))]), "", if on { "Oui" } else { "Non" })));
        }
        if let Some(v) = self.attr(ep, LOCK, 0x23) {
            let text = if v > 0.0 { format!("Après {}", crate::kinds::fmt_secs(v as u64)) } else { "Jamais".into() };
            out.push(e::config(e::state(e::entity(&format!("number.{ep}.relock"), "Reverrouiller toute seule", vec![e::range("value", "Délai", Some(v), (0.0, 600.0, 10.0), "s")]), "", text)));
        }
        if let Some(v) = self.attr(ep, PRESENCE, 3) {
            let limits = self.get(ep, PRESENCE, 4);
            let limit = |k: &str, usual: f64| limits.and_then(|l| l.get(k)?.as_f64()).unwrap_or(usual);
            let c = vec![e::range("value", "Durée", Some(v), (limit("0", 1.0), limit("1", 600.0), 1.0), "s")];
            out.push(e::config(e::state(e::entity(&format!("number.{ep}.hold"), "Présence maintenue pendant", c), "", crate::kinds::fmt_secs(v as u64))));
        }
    }

    /// Ce qui concerne l'appareil entier : pile, signal, repérage, appareils reliés.
    fn describe_whole(&self, head: u16, parts: &[u16], children: usize, out: &mut Vec<HaEntity>) {
        if children > 0 {
            let text = if children == 1 { "1 appareil".into() } else { format!("{children} appareils") };
            out.push(e::state(e::entity("sensor.children", "Appareils reliés", Vec::new()), &children.to_string(), text));
        }
        if let Some(ep) = parts.iter().copied().find(|p| self.has(*p, BATTERY) && self.features(*p, BATTERY) & 2 != 0) {
            // En demi pour cent ; sinon, seulement bonne, faible ou à changer.
            if self.get(ep, BATTERY, 0x0C).is_some() {
                out.push(e::diagnostic(e::sensor("sensor.battery", e::BATTERY, self.attr(ep, BATTERY, 0x0C).map(|v| (v / 2.0).min(100.0)))));
            } else {
                out.push(e::diagnostic(e::detector("binary_sensor.battery", e::LOW_BATTERY, self.attr(ep, BATTERY, 0x0E).map(|v| v > 0.0))));
            }
        }
        if let Some(dbm) = self.attr(0, WIFI, 4).filter(|v| head == 0 && *v < 0.0) {
            let text = if dbm >= -60.0 { "Bon" } else if dbm >= -75.0 { "Moyen" } else { "Faible" };
            out.push(e::diagnostic(HaEntity { class: "signal_strength".into(), ..e::state(e::entity("sensor.signal", "Signal Wi-Fi", Vec::new()), text, format!("{text} ({} dBm)", e::num(dbm, 0))) }));
        }
        if let Some(ep) = parts.iter().copied().filter(|p| *p != 0).find(|p| self.has(*p, IDENTIFY)) {
            out.push(e::config(e::state(e::entity(&format!("button.{ep}.identify"), "Le faire clignoter pour le repérer", vec![e::button("press", "Lancer")]), "", "")));
        }
    }

    // ---- Commandes -----------------------------------------------------------------------------

    /// Traduit une commande de la page en messages.
    pub fn plan(&self, entity: &str, what: &str, v: &Value) -> Result<Plan> {
        let mut parts = entity.split('.');
        let (kind, ep, extra) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let ep: u16 = ep.parse().map_err(|_| anyhow!("commande inconnue"))?;
        if !self.endpoints().contains(&ep) {
            bail!("cette partie de l'appareil n'existe plus");
        }
        let number = || v.as_f64().ok_or_else(|| anyhow!("valeur illisible"));
        let truth = || v.as_bool().ok_or_else(|| anyhow!("valeur illisible"));
        let run = |cluster: u32, cmd: u32, fields: Vec<Field>| Step::Invoke { ep, cluster, cmd, fields: fields.into_iter().enumerate().map(|(i, f)| (i as u8, f)).collect() };
        let write = |cluster: u32, attr: u32, value: Field| Step::Write { ep, cluster, attr, value };
        let set = |cluster: u32, attr: u32, v: Value| (key(ep, cluster, attr), v);
        // Une demi-seconde de transition : sans à-coup, sans attendre.
        const SOFT: Field = Field::Uint(5);
        const NONE: Field = Field::Uint(0);
        let mut plan = Plan::default();
        match (kind, extra, what) {
            ("light" | "switch", "", "on") => {
                let on = truth()?;
                plan.steps.push(run(ON_OFF, u32::from(on), vec![]));
                plan.expect.push(set(ON_OFF, 0, json!(on)));
            }
            ("light" | "switch", "", "brightness") => {
                let level = (number()?.clamp(0.0, 100.0) / 100.0 * 254.0).round().max(1.0) as u64;
                plan.steps.push(run(LEVEL, 4, vec![Field::Uint(level), SOFT, NONE, NONE]));
                plan.expect.extend([set(LEVEL, 0, json!(level)), set(ON_OFF, 0, json!(true))]);
            }
            ("light", _, "temperature" | "color") => {
                // Une lampe éteinte ignore un changement de couleur.
                if self.flag(ep, ON_OFF, 0) != Some(true) {
                    plan.steps.push(run(ON_OFF, 1, vec![]));
                    plan.expect.push(set(ON_OFF, 0, json!(true)));
                }
                if what == "temperature" {
                    let (min, max) = self.whites(ep);
                    let mired = (1e6 / number()?.clamp(min, max)).round() as u64;
                    plan.steps.push(run(COLOR, 0x0A, vec![Field::Uint(mired), SOFT, NONE, NONE]));
                    plan.expect.extend([set(COLOR, 7, json!(mired)), set(COLOR, 8, json!(2))]);
                } else {
                    let (h, s) = e::hs(v).ok_or_else(|| anyhow!("couleur illisible"))?;
                    let can = self.attr(ep, COLOR, 0x400A).map_or_else(|| self.features(ep, COLOR), |v| v as u32);
                    if can & 1 != 0 {
                        let (h, s) = ((h / 360.0 * 254.0).round() as u64, (s / 100.0 * 254.0).round() as u64);
                        plan.steps.push(run(COLOR, 6, vec![Field::Uint(h), Field::Uint(s), SOFT, NONE, NONE]));
                        plan.expect.extend([set(COLOR, 0, json!(h)), set(COLOR, 1, json!(s)), set(COLOR, 8, json!(0))]);
                    } else {
                        let (x, y) = e::hs_to_xy(h, s);
                        let (x, y) = ((x * 65536.0).round().min(65279.0) as u64, (y * 65536.0).round().min(65279.0) as u64);
                        plan.steps.push(run(COLOR, 7, vec![Field::Uint(x), Field::Uint(y), SOFT, NONE, NONE]));
                        plan.expect.extend([set(COLOR, 3, json!(x)), set(COLOR, 4, json!(y)), set(COLOR, 8, json!(1))]);
                    }
                }
            }
            ("cover", _, _) => {
                let closing = || Ok::<_, anyhow::Error>(Field::Uint(((100.0 - number()?.clamp(0.0, 100.0)) * 100.0).round() as u64));
                plan.steps.push(match what {
                    "open" => run(COVER, 0, vec![]),
                    "close" => run(COVER, 1, vec![]),
                    "stop" => run(COVER, 2, vec![]),
                    "position" => run(COVER, 5, vec![closing()?]),
                    "tilt" => run(COVER, 8, vec![closing()?]),
                    _ => bail!("commande inconnue"),
                });
            }
            ("lock", _, "lock" | "unlock") => {
                if what == "unlock" && self.needs_pin(ep) {
                    bail!("cette serrure exige son code pour s'ouvrir à distance, HomeSmart ne le connaît pas");
                }
                plan.steps.push(run(LOCK, u32::from(what == "unlock"), vec![]));
            }
            ("climate", _, "mode") => {
                let mode = self.climates(ep).into_iter().find(|m| v.as_str() == Some(m.1)).ok_or_else(|| anyhow!("mode inconnu"))?;
                plan.steps.push(write(THERMOSTAT, 0x1C, Field::Uint(mode.0)));
                plan.expect.push(set(THERMOSTAT, 0x1C, json!(mode.0)));
            }
            ("climate", _, "target" | "low" | "high") => {
                let cooling = what == "high" || what == "target" && (self.attr(ep, THERMOSTAT, 0x1C) == Some(3.0) || self.features(ep, THERMOSTAT) & 3 == 2);
                let attr = if cooling { 0x11 } else { 0x12 };
                let t = (number()?.clamp(0.0, 60.0) * 100.0).round() as i64;
                plan.steps.push(write(THERMOSTAT, attr, Field::Int(t)));
                plan.expect.push(set(THERMOSTAT, attr, json!(t)));
            }
            ("fan", _, "on" | "preset") => {
                // Sans préciser, une allure moyenne plutôt que la plus bruyante.
                let modes = self.fan_modes(ep);
                let usual = if modes.iter().any(|m| m.0 == 2) { 2 } else { 3 };
                let mode = if what == "preset" { number()? as u64 } else if truth()? { usual } else { 0 };
                if mode != 0 && !modes.iter().any(|m| m.0 == mode) {
                    bail!("allure inconnue");
                }
                plan.steps.push(write(FAN, 0, Field::Uint(mode)));
                plan.expect.push(set(FAN, 0, json!(mode)));
            }
            ("fan", _, "speed") => {
                let speed = number()?.clamp(0.0, 100.0).round() as u64;
                plan.steps.push(write(FAN, 2, Field::Uint(speed)));
                plan.expect.push(set(FAN, 2, json!(speed)));
            }
            ("fan", _, "oscillate") => {
                // Tous les mouvements que l'appareil connaît.
                let bits = if truth()? { self.attr(ep, FAN, 7).filter(|b| *b > 0.0).unwrap_or(1.0) as u64 } else { 0 };
                plan.steps.push(write(FAN, 8, Field::Uint(bits)));
                plan.expect.push(set(FAN, 8, json!(bits)));
            }
            ("fan", _, "wind" | "direction") => {
                let (attr, n) = (if what == "wind" { 0x0A } else { 0x0B }, number()? as u64);
                plan.steps.push(write(FAN, attr, Field::Uint(n)));
                plan.expect.push(set(FAN, attr, json!(n)));
            }
            ("valve", _, "open" | "close") => plan.steps.push(run(VALVE, u32::from(what == "close"), vec![])),
            ("vacuum", _, "start" | "dock") => {
                // Mode dont le sens est « nettoyer » (0x4001) ou « repos » (0x4000) ; en pause, il reprend.
                let paused = self.attr(ep, ROBOT, 4) == Some(2.0);
                if what == "start" && paused {
                    plan.steps.push(run(ROBOT, 3, vec![]));
                } else if what == "dock" && self.list_has(ep, ROBOT, 0x80) {
                    plan.steps.push(run(ROBOT, 0x80, vec![]));
                } else {
                    let tag = if what == "start" { 0x4001 } else { 0x4000 };
                    let mode = self.mode_list(ep, RUN_MODE).into_iter().find(|m| m.2.contains(&tag)).ok_or_else(|| anyhow!("ce robot ne sait pas le faire"))?;
                    plan.steps.push(run(RUN_MODE, 0, vec![Field::Uint(mode.0)]));
                }
            }
            ("vacuum", _, "pause") => plan.steps.push(run(ROBOT, 0, vec![])),
            ("vacuum", _, "clean") => {
                let n = number()? as u64;
                plan.steps.push(run(CLEAN_MODE, 0, vec![Field::Uint(n)]));
                plan.expect.push(set(CLEAN_MODE, 1, json!(n)));
            }
            ("sensor", "program", _) => {
                let cmd = ["pause", "stop", "start", "resume"].iter().position(|c| *c == what).ok_or_else(|| anyhow!("commande inconnue"))?;
                plan.steps.push(run(PROGRAM, cmd as u32, vec![]));
            }
            ("number", "", "value") => {
                let t = (number()? * 100.0).round() as i64;
                plan.steps.push(run(SET_TEMPERATURE, 0, vec![Field::Int(t)]));
                plan.expect.push(set(SET_TEMPERATURE, 0, json!(t)));
            }
            ("select", "restart", "value") => {
                let n = number()? as u64;
                let (field, now) = if n > 2 { (Field::Null, Value::Null) } else { (Field::Uint(n), json!(n)) };
                plan.steps.push(write(ON_OFF, 0x4003, field));
                plan.expect.push(set(ON_OFF, 0x4003, now));
            }
            ("select", cluster, "value") => {
                let cluster = u32::from_str_radix(cluster, 16).ok().filter(|c| MODES.iter().any(|m| m.0 == *c)).ok_or_else(|| anyhow!("commande inconnue"))?;
                let n = number()? as u64;
                plan.steps.push(run(cluster, 0, vec![Field::Uint(n)]));
                plan.expect.push(set(cluster, if cluster == MODE_SELECT { 3 } else { 1 }, json!(n)));
            }
            ("switch", "flip", "on") => {
                let old = self.attr(ep, COVER, 0x17).unwrap_or(0.0) as u64;
                let mode = if truth()? { old | 1 } else { old & !1 };
                plan.steps.push(write(COVER, 0x17, Field::Uint(mode)));
                plan.expect.push(set(COVER, 0x17, json!(mode)));
            }
            ("number", "relock" | "hold", "value") => {
                let (cluster, attr) = if extra == "relock" { (LOCK, 0x23) } else { (PRESENCE, 3) };
                let n = number()?.clamp(0.0, 65_534.0).round() as u64;
                plan.steps.push(write(cluster, attr, Field::Uint(n)));
                plan.expect.push(set(cluster, attr, json!(n)));
            }
            ("button", "test", "press") => plan.steps.push(run(SMOKE, 0, vec![])),
            ("button", "identify", "press") => plan.steps.push(run(IDENTIFY, 0, vec![Field::Uint(10)])),
            _ => bail!("commande inconnue"),
        }
        Ok(plan)
    }

    /// L'appareil accepte-t-il cette commande ?
    fn list_has(&self, ep: u16, cluster: u32, cmd: u64) -> bool {
        self.get(ep, cluster, 0xFFF9).and_then(Value::as_array).is_some_and(|l| l.iter().any(|c| c.as_u64() == Some(cmd)))
    }

    // ---- Nouvelles de l'appareil -----------------------------------------------------------------

    /// Range une valeur ; `true` : elle a changé.
    pub fn learn(&mut self, ep: u16, cluster: u32, attr: u32, v: Value) -> bool {
        let changed = self.attrs.insert(key(ep, cluster, attr), v.clone()) != Some(v);
        // Un pont a perdu un appareil : ce qu'on savait de lui part avec.
        if changed && (ep, cluster, attr) == (0, DESCRIPTOR, 3) {
            let parts: BTreeSet<u16> = self.parts(0).chain([0]).collect();
            self.attrs.retain(|k, _| k.split('/').next().and_then(|p| p.parse().ok()).is_some_and(|p| parts.contains(&p)));
        }
        changed
    }

    /// Des parties annoncées n'ont encore rien dit d'elles.
    pub fn missing(&self) -> bool {
        let known = self.endpoints();
        self.parts(0).any(|p| !known.contains(&p))
    }

    /// Une commande est passée : ce qu'elle change, sans attendre que l'appareil le dise.
    pub fn expect(&mut self, all: Vec<(String, Value)>) {
        self.attrs.extend(all);
    }

    /// Un bouton a été utilisé : ce qu'il faut en dire au journal, et sur quelle tuile.
    pub fn press(&mut self, ep: u16, event: u32, value: &Value, now: u64) -> Option<(String, String)> {
        let can = self.features(ep, SWITCH);
        let count = value.get("1").and_then(Value::as_u64);
        let text = match event {
            0 => format!("Position {}", value.get("0")?.as_u64()? + 1),
            // Un bouton simple ne dit que « appuyé » ; les autres précisent ensuite.
            1 if can & 0b1_1100 == 0 => "Appui".into(),
            2 => "Appui long".into(),
            3 if can & 0b1_0000 == 0 => "Appui simple".into(),
            6 => match count? {
                0 => return None,
                1 => "Appui simple".into(),
                2 => "Appui double".into(),
                3 => "Appui triple".into(),
                n => format!("{n} appuis"),
            },
            _ => return None,
        };
        self.pressed.insert(ep, (text.clone(), now));
        let (head, parts) = self.bridged().into_iter().find(|(_, all)| all.contains(&ep)).unwrap_or_else(|| (0, self.endpoints().into_iter().collect()));
        let buttons: Vec<u16> = parts.into_iter().filter(|p| self.has(*p, SWITCH)).collect();
        let id = if head == 0 { self.id() } else { self.child(head) };
        Some((id, match buttons.iter().position(|p| *p == ep).filter(|_| buttons.len() > 1) {
            Some(n) => format!("Bouton {} : {}", n + 1, text.to_lowercase()),
            None => text,
        }))
    }
}

fn round_k(k: f64) -> f64 {
    (k / 50.0).round() * 50.0
}
