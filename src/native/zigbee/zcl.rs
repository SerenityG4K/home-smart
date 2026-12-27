//! ZCL : le langage commun des appareils Zigbee. Chaque fonction (« cluster ») a des attributs, que
//! l'on lit, écrit ou reçoit, et des commandes.

use super::stick::Bytes;
use serde_json::{json, Value};

// Commandes générales.
pub const READ: u8 = 0x00;
pub const READ_ANSWER: u8 = 0x01;
pub const WRITE: u8 = 0x02;
pub const WRITE_ANSWER: u8 = 0x04;
pub const REPORTING: u8 = 0x06;
pub const REPORTING_ANSWER: u8 = 0x07;
pub const REPORT: u8 = 0x0A;
pub const DEFAULT_ANSWER: u8 = 0x0B;

// Fonctions.
pub const BASIC: u16 = 0x0000;
pub const POWER: u16 = 0x0001;
pub const IDENTIFY: u16 = 0x0003;
pub const SCENES: u16 = 0x0005;
pub const ON_OFF: u16 = 0x0006;
pub const LEVEL: u16 = 0x0008;
pub const TIME: u16 = 0x000A;
pub const LOCK: u16 = 0x0101;
pub const COVER: u16 = 0x0102;
pub const THERMOSTAT: u16 = 0x0201;
pub const FAN: u16 = 0x0202;
pub const COLOR: u16 = 0x0300;
pub const LIGHT: u16 = 0x0400;
pub const TEMPERATURE: u16 = 0x0402;
pub const PRESSURE: u16 = 0x0403;
pub const HUMIDITY: u16 = 0x0405;
pub const OCCUPANCY: u16 = 0x0406;
pub const SOIL: u16 = 0x0408;
pub const CO2: u16 = 0x040D;
pub const PM25: u16 = 0x042A;
pub const ZONE: u16 = 0x0500;
pub const SIREN: u16 = 0x0502;
pub const METERING: u16 = 0x0702;
pub const ELECTRIC: u16 = 0x0B04;
/// Fonction propre à Tuya : des « points de données » numérotés, comme en Wi-Fi.
pub const TUYA: u16 = 0xEF00;
/// Fonction propre à Aqara.
pub const AQARA: u16 = 0xFCC0;

// Genres de valeurs.
pub const BOOL: u8 = 0x10;
pub const MAP8: u8 = 0x18;
pub const MAP16: u8 = 0x19;
pub const U8: u8 = 0x20;
pub const U16: u8 = 0x21;
pub const U48: u8 = 0x25;
pub const I16: u8 = 0x29;
pub const I24: u8 = 0x2A;
pub const ENUM8: u8 = 0x30;
pub const FLOAT: u8 = 0x39;
pub const IEEE: u8 = 0xF0;

/// Un message ZCL, sans son enveloppe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Message<'a> {
    /// Commande propre à la fonction, plutôt que générale.
    pub specific: bool,
    pub maker: Option<u16>,
    /// Vient du côté « serveur » de la fonction (l'appareil qui la réalise).
    pub from_server: bool,
    pub quiet: bool,
    pub seq: u8,
    pub cmd: u8,
    pub body: &'a [u8],
}

pub fn parse(data: &[u8]) -> Option<Message<'_>> {
    let mut b = Bytes(data);
    let control = b.u8()?;
    let maker = if control & 0x04 != 0 { Some(b.u16()?) } else { None };
    Some(Message { specific: control & 3 == 1, maker, from_server: control & 0x08 != 0, quiet: control & 0x10 != 0, seq: b.u8()?, cmd: b.u8()?, body: b.0 })
}

/// Commande générale vers un appareil.
pub fn general(seq: u8, cmd: u8, body: &[u8]) -> Vec<u8> {
    [&[0x00, seq, cmd], body].concat()
}

/// Commande propre à une fonction, vers un appareil.
pub fn command(seq: u8, cmd: u8, body: &[u8]) -> Vec<u8> {
    [&[0x01, seq, cmd], body].concat()
}

pub fn read(seq: u8, attrs: &[u16]) -> Vec<u8> {
    general(seq, READ, &attrs.iter().flat_map(|a| a.to_le_bytes()).collect::<Vec<_>>())
}

/// Accusé demandé par un message reçu.
pub fn default_answer(m: &Message, status: u8) -> Vec<u8> {
    // Réponse dans l'autre sens que le message.
    let mut out = vec![0x10 | if m.from_server { 0 } else { 0x08 } | if m.maker.is_some() { 0x04 } else { 0 }];
    out.extend(m.maker.into_iter().flat_map(u16::to_le_bytes));
    out.extend_from_slice(&[m.seq, DEFAULT_ANSWER, m.cmd, status]);
    out
}

/// Taille des genres de taille fixe.
fn size(kind: u8) -> Option<usize> {
    Some(match kind {
        0x00 => 0,
        0x08..=0x0F => (kind - 0x07) as usize,
        0x10 => 1,
        0x18..=0x1F => (kind - 0x17) as usize,
        0x20..=0x27 => (kind - 0x1F) as usize,
        0x28..=0x2F => (kind - 0x27) as usize,
        0x30 => 1,
        0x31 | 0x38 | 0xE8 | 0xE9 => 2,
        0x39 | 0xE0 | 0xE1 | 0xE2 | 0xEA => 4,
        0x3A | 0xF0 => 8,
        0xF1 => 16,
        _ => return None,
    })
}

/// Lit une valeur ; `Null` si l'appareil dit « inconnue ».
pub fn value(b: &mut Bytes, kind: u8) -> Option<Value> {
    if let Some(n) = size(kind) {
        let raw = b.take(n)?;
        let int = |raw: &[u8]| raw.iter().rev().fold(0u64, |v, b| (v << 8) | u64::from(*b));
        let all_ones = !raw.is_empty() && raw.iter().all(|b| *b == 0xFF);
        return Some(match kind {
            BOOL if raw[0] > 1 => Value::Null,
            BOOL => json!(raw[0] == 1),
            0x20..=0x27 | 0x30 | 0x31 if all_ones && !(kind == ENUM8) => Value::Null,
            0x18..=0x1F | 0x20..=0x27 | 0x30 | 0x31 | 0xE2 | 0xE8 | 0xE9 => json!(int(raw)),
            0x28..=0x2F => {
                let shift = 64 - 8 * n as u32;
                let v = ((int(raw) << shift) as i64) >> shift;
                // La plus petite valeur veut dire « inconnue ».
                if v == i64::MIN >> shift { Value::Null } else { json!(v) }
            }
            FLOAT => json!(f64::from(f32::from_le_bytes(raw.try_into().ok()?))),
            0x3A => json!(f64::from_le_bytes(raw.try_into().ok()?)),
            _ => json!(raw.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        });
    }
    Some(match kind {
        // Octets, texte (longueur sur un octet), puis leurs versions longues.
        0x41..=0x44 => {
            let n = if kind < 0x43 { usize::from(b.u8()?) } else { usize::from(b.u16()?) };
            if n == 0xFF && kind < 0x43 || n == 0xFFFF {
                return Some(Value::Null);
            }
            let raw = b.take(n)?;
            if kind & 1 == 0 {
                json!(String::from_utf8_lossy(raw).trim_matches(['\0', ' ']).to_string())
            } else {
                json!(raw.iter().map(|b| format!("{b:02x}")).collect::<String>())
            }
        }
        // Liste d'un genre, ou structure : chaque élément à son tour.
        0x48 | 0x50 | 0x51 => {
            let kind = b.u8()?;
            let n = b.u16()?;
            // Chaque élément occupe au moins un octet : sans cela, quelques octets annonceraient des
            // milliers d'éléments vides.
            if usize::from(n) > b.0.len() {
                return None;
            }
            Value::Array((0..n).map(|_| value(b, kind)).collect::<Option<_>>()?)
        }
        0x4C => {
            let n = b.u16()?;
            Value::Array((0..n).map(|_| b.u8().and_then(|k| value(b, k))).collect::<Option<_>>()?)
        }
        _ => return None,
    })
}

/// Attributs d'une réponse à une lecture (`status` présent) ou d'un compte rendu.
pub fn attributes(body: &[u8], answer: bool) -> Vec<(u16, Value)> {
    let mut b = Bytes(body);
    let mut out = Vec::new();
    while let Some(id) = b.u16() {
        if answer && b.u8() != Some(0) {
            continue;
        }
        // Aqara y range ses mesures, en octets, sous le nom de « texte ».
        let Some(v) = b.u8().and_then(|k| value(&mut b, if id == 0xFF01 && k == 0x42 { 0x41 } else { k })) else { break };
        out.push((id, v));
    }
    out
}

/// Écrit un entier dans son genre.
pub fn encode(kind: u8, v: i64) -> Vec<u8> {
    v.to_le_bytes()[..size(kind).unwrap_or(1).min(8)].to_vec()
}

/// Compte rendu à demander : fonction, attribut, genre, délais mini et maxi (s), variation qui en
/// déclenche un (0 pour un genre sans variation).
#[derive(Clone, Copy, Debug)]
pub struct Report(pub u16, pub u16, pub u8, pub u16, pub u16, pub u32);

pub const REPORTS: [Report; 29] = [
    Report(POWER, 0x0021, U8, 3600, 43_200, 2),
    Report(ON_OFF, 0, BOOL, 0, 3600, 0),
    Report(LEVEL, 0, U8, 1, 3600, 1),
    Report(COLOR, 0x0003, U16, 1, 3600, 100),
    Report(COLOR, 0x0004, U16, 1, 3600, 100),
    Report(COLOR, 0x0007, U16, 1, 3600, 5),
    Report(COLOR, 0x0008, ENUM8, 1, 3600, 0),
    Report(LOCK, 0, ENUM8, 0, 3600, 0),
    Report(COVER, 0x0008, U8, 1, 3600, 1),
    Report(COVER, 0x0009, U8, 1, 3600, 1),
    Report(THERMOSTAT, 0x0000, I16, 30, 3600, 10),
    Report(THERMOSTAT, 0x0012, I16, 1, 3600, 10),
    Report(THERMOSTAT, 0x001C, ENUM8, 1, 3600, 0),
    Report(THERMOSTAT, 0x0029, MAP16, 1, 3600, 0),
    Report(FAN, 0, ENUM8, 0, 3600, 0),
    Report(LIGHT, 0, U16, 30, 3600, 500),
    Report(TEMPERATURE, 0, I16, 30, 3600, 10),
    Report(PRESSURE, 0, I16, 60, 3600, 1),
    Report(HUMIDITY, 0, U16, 30, 3600, 50),
    Report(OCCUPANCY, 0, MAP8, 0, 3600, 0),
    Report(SOIL, 0, U16, 60, 3600, 100),
    Report(CO2, 0, FLOAT, 60, 3600, 0),
    Report(PM25, 0, FLOAT, 60, 3600, 0),
    Report(ZONE, 0x0002, MAP16, 0, 3600, 0),
    Report(METERING, 0x0000, U48, 60, 3600, 1),
    Report(METERING, 0x0400, I24, 5, 3600, 1),
    Report(ELECTRIC, 0x0505, U16, 30, 3600, 1),
    Report(ELECTRIC, 0x0508, U16, 5, 3600, 1),
    Report(ELECTRIC, 0x050B, I16, 5, 3600, 1),
];

/// Attributs lus une fois, à l'ajout : limites, unités, réglages.
pub const EXTRAS: [(u16, &[u16]); 7] = [
    (ON_OFF, &[0x4003]),
    (COLOR, &[0x400A, 0x400B, 0x400C, 0x0000, 0x0001]),
    (THERMOSTAT, &[0x0015, 0x0016, 0x001B]),
    (FAN, &[0x0001]),
    (ZONE, &[0x0000, 0x0001]),
    (METERING, &[0x0300, 0x0301, 0x0302]),
    (ELECTRIC, &[0x0600, 0x0601, 0x0602, 0x0603, 0x0604, 0x0605]),
];

/// Demande de comptes rendus pour une fonction ; `None` : rien à suivre.
pub fn reporting(seq: u8, cluster: u16) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    for Report(_, attr, kind, min, max, change) in REPORTS.iter().filter(|r| r.0 == cluster) {
        body.push(0);
        body.extend_from_slice(&attr.to_le_bytes());
        body.push(*kind);
        body.extend_from_slice(&min.to_le_bytes());
        body.extend_from_slice(&max.to_le_bytes());
        match *kind {
            0x20..=0x2F => body.extend(encode(*kind, i64::from(*change))),
            // Un millionième : 1 ppm de CO₂.
            FLOAT => body.extend_from_slice(&1e-6f32.to_le_bytes()),
            _ => {}
        }
    }
    (!body.is_empty()).then(|| general(seq, REPORTING, &body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_in_their_kind() {
        // Une vraie réponse : modèle « lumi.weather » et état inconnu.
        let body = [0x05, 0x00, 0x00, 0x42, 12, b'l', b'u', b'm', b'i', b'.', b'w', b'e', b'a', b't', b'h', b'e', b'r', 0x04, 0x00, 0x86, 0x07, 0x00, 0x00, 0x30, 0x03];
        assert_eq!(attributes(&body, true), vec![(5, json!("lumi.weather")), (7, json!(3))]);
        // Température négative, puis « inconnue », puis une énergie sur six octets.
        assert_eq!(attributes(&[0, 0, I16, 0x18, 0xFC], false), vec![(0, json!(-1000))]);
        assert_eq!(attributes(&[0, 0, I16, 0x00, 0x80], false), vec![(0, Value::Null)]);
        assert_eq!(attributes(&[0, 0, U48, 0x40, 0xE2, 1, 0, 0, 0], false), vec![(0, json!(123_456))]);
        // Coupée : rien d'inventé.
        assert_eq!(attributes(&[0, 0, U16, 1], false), vec![]);
        assert_eq!(encode(I16, -100), [0x9C, 0xFF]);
    }

    #[test]
    fn an_answer_goes_back_the_other_way() {
        let m = parse(&[0x09, 0x21, 0x00, 1, 2]).unwrap();
        assert!(m.specific && m.from_server && !m.quiet);
        assert_eq!(default_answer(&m, 0), [0x10, 0x21, 0x0B, 0x00, 0x00]);
        assert_eq!(parse(&[0x1C, 0x5F, 0x11, 7, 0x0A]).unwrap().maker, Some(0x115F));
    }

    #[test]
    fn damaged_messages_never_stop_the_server() {
        let report = [0x18, 1, REPORT, 5, 0, 0x42, 3, b'a', b'b', b'c', 0, 0, 0x29, 1, 2, 1, 0xFF, 0x4C, 2, 0, 0x10, 1, 0x21, 9, 0];
        crate::noise::damaged(&[&report, &report[3..], &[0x48, 0x20, 3, 0, 1, 2, 3]], |m| {
            if let Some(p) = parse(m) {
                attributes(p.body, true);
                default_answer(&p, 0);
            }
            attributes(m, false);
            for kind in 0..=0xFF {
                value(&mut Bytes(m), kind);
            }
        });
        // Quelques octets annoncent 65 535 éléments sans contenu : refusé, sans remplir la mémoire.
        assert!(value(&mut Bytes(&[0x00, 0xFF, 0xFF]), 0x48).is_none());
        assert_eq!(value(&mut Bytes(&[0x20, 2, 0, 7, 8]), 0x48), Some(json!([7, 8])));
    }
}
