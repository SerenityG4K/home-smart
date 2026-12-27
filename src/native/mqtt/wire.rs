//! Les messages de MQTT 3.1.1 (norme OASIS), lus et écrits : ce que parlent Zigbee2MQTT, Tasmota,
//! ESPHome et la plupart des serveurs. Sert aux deux bouts : à la connexion et au serveur intégré.

use anyhow::{bail, ensure, Result};
use tokio_util::bytes::{Buf, BufMut, BytesMut};
use tokio_util::codec::{Decoder, Encoder};

/// Plus gros message accepté : la liste des appareils de Zigbee2MQTT dépasse vite le mégaoctet.
pub const MAX: usize = 8 << 20;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Publish {
    pub topic: String,
    pub payload: Vec<u8>,
    pub qos: u8,
    pub retain: bool,
    pub dup: bool,
    /// Numéro, si l'autre bout doit accuser réception.
    pub id: u16,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Connect {
    pub client: String,
    pub level: u8,
    pub clean: bool,
    pub keep_alive: u16,
    pub user: Option<String>,
    pub password: Option<Vec<u8>>,
    /// Message publié si ce client disparaît sans prévenir.
    pub will: Option<Publish>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Packet {
    Connect(Box<Connect>),
    ConnAck { present: bool, code: u8 },
    Publish(Publish),
    PubAck(u16),
    PubRec(u16),
    PubRel(u16),
    PubComp(u16),
    Subscribe { id: u16, filters: Vec<(String, u8)> },
    SubAck { id: u16, codes: Vec<u8> },
    Unsubscribe { id: u16, filters: Vec<String> },
    UnsubAck(u16),
    PingReq,
    PingResp,
    Disconnect,
}

/// Découpe le flux en messages ; `max` : taille acceptée.
pub struct Codec {
    pub max: usize,
}

fn put_bytes(b: &mut BytesMut, s: &[u8]) -> Result<()> {
    ensure!(s.len() <= 0xFFFF, "texte trop long pour MQTT");
    b.put_u16(s.len() as u16);
    b.put_slice(s);
    Ok(())
}

fn get_u16(b: &mut BytesMut) -> Result<u16> {
    ensure!(b.len() >= 2, "message MQTT tronqué");
    Ok(b.get_u16())
}

fn get_bytes(b: &mut BytesMut) -> Result<Vec<u8>> {
    let n = usize::from(get_u16(b)?);
    ensure!(b.len() >= n, "message MQTT tronqué");
    Ok(b.split_to(n).to_vec())
}

fn get_text(b: &mut BytesMut) -> Result<String> {
    let s = String::from_utf8(get_bytes(b)?)?;
    ensure!(!s.contains('\0'), "texte MQTT invalide");
    Ok(s)
}

impl Encoder<Packet> for Codec {
    type Error = anyhow::Error;

    fn encode(&mut self, p: Packet, out: &mut BytesMut) -> Result<()> {
        let mut b = BytesMut::new();
        let first = match p {
            Packet::Connect(c) => {
                put_bytes(&mut b, b"MQTT")?;
                b.put_u8(4);
                let will = c.will.as_ref().map_or(0, |w| 0x04 | w.qos << 3 | u8::from(w.retain) << 5);
                b.put_u8(u8::from(c.clean) << 1 | will | u8::from(c.password.is_some()) << 6 | u8::from(c.user.is_some()) << 7);
                b.put_u16(c.keep_alive);
                put_bytes(&mut b, c.client.as_bytes())?;
                if let Some(w) = &c.will {
                    put_bytes(&mut b, w.topic.as_bytes())?;
                    put_bytes(&mut b, &w.payload)?;
                }
                if let Some(u) = &c.user {
                    put_bytes(&mut b, u.as_bytes())?;
                }
                if let Some(p) = &c.password {
                    put_bytes(&mut b, p)?;
                }
                0x10
            }
            Packet::ConnAck { present, code } => {
                b.put_slice(&[u8::from(present), code]);
                0x20
            }
            Packet::Publish(p) => {
                put_bytes(&mut b, p.topic.as_bytes())?;
                if p.qos > 0 {
                    b.put_u16(p.id);
                }
                b.put_slice(&p.payload);
                0x30 | u8::from(p.dup) << 3 | p.qos << 1 | u8::from(p.retain)
            }
            Packet::PubAck(id) => {
                b.put_u16(id);
                0x40
            }
            Packet::PubRec(id) => {
                b.put_u16(id);
                0x50
            }
            Packet::PubRel(id) => {
                b.put_u16(id);
                0x62
            }
            Packet::PubComp(id) => {
                b.put_u16(id);
                0x70
            }
            Packet::Subscribe { id, filters } => {
                b.put_u16(id);
                for (f, qos) in filters {
                    put_bytes(&mut b, f.as_bytes())?;
                    b.put_u8(qos);
                }
                0x82
            }
            Packet::SubAck { id, codes } => {
                b.put_u16(id);
                b.put_slice(&codes);
                0x90
            }
            Packet::Unsubscribe { id, filters } => {
                b.put_u16(id);
                for f in filters {
                    put_bytes(&mut b, f.as_bytes())?;
                }
                0xA2
            }
            Packet::UnsubAck(id) => {
                b.put_u16(id);
                0xB0
            }
            Packet::PingReq => 0xC0,
            Packet::PingResp => 0xD0,
            Packet::Disconnect => 0xE0,
        };
        ensure!(b.len() < 1 << 28, "message trop long pour MQTT");
        out.put_u8(first);
        let mut n = b.len();
        loop {
            let low = (n & 0x7F) as u8;
            n >>= 7;
            out.put_u8(if n > 0 { low | 0x80 } else { low });
            if n == 0 {
                break;
            }
        }
        out.extend_from_slice(&b);
        Ok(())
    }
}

impl Decoder for Codec {
    type Item = Packet;
    type Error = anyhow::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Packet>> {
        let Some(&first) = src.first() else { return Ok(None) };
        let (mut len, mut used) = (0usize, 0usize);
        loop {
            ensure!(used < 4, "longueur MQTT invalide");
            let Some(&b) = src.get(1 + used) else { return Ok(None) };
            len |= usize::from(b & 0x7F) << (7 * used);
            used += 1;
            if b & 0x80 == 0 {
                break;
            }
        }
        ensure!(len <= self.max, "message MQTT trop long ({len} octets)");
        if src.len() < 1 + used + len {
            src.reserve(1 + used + len - src.len());
            return Ok(None);
        }
        src.advance(1 + used);
        let mut b = src.split_to(len);
        let flags = first & 0x0F;
        Ok(Some(match first >> 4 {
            1 => {
                let name = get_text(&mut b)?;
                ensure!(name == "MQTT" || name == "MQIsdp", "ce n'est pas du MQTT");
                ensure!(b.len() >= 2, "message MQTT tronqué");
                let (level, f) = (b.get_u8(), b.get_u8());
                let keep_alive = get_u16(&mut b)?;
                if level > 4 {
                    // Le reste a une autre forme en version 5 : inutile de la lire pour refuser.
                    return Ok(Some(Packet::Connect(Box::new(Connect { level, ..Default::default() }))));
                }
                let client = get_text(&mut b)?;
                let will = if f & 0x04 != 0 {
                    Some(Publish { topic: get_text(&mut b)?, payload: get_bytes(&mut b)?, qos: f >> 3 & 3, retain: f & 0x20 != 0, ..Default::default() })
                } else {
                    None
                };
                let user = if f & 0x80 != 0 { Some(get_text(&mut b)?) } else { None };
                let password = if f & 0x40 != 0 { Some(get_bytes(&mut b)?) } else { None };
                Packet::Connect(Box::new(Connect { client, level, clean: f & 2 != 0, keep_alive, user, password, will }))
            }
            2 => {
                ensure!(b.len() >= 2, "message MQTT tronqué");
                Packet::ConnAck { present: b[0] & 1 != 0, code: b[1] }
            }
            3 => {
                let qos = flags >> 1 & 3;
                ensure!(qos < 3, "message MQTT invalide");
                let topic = get_text(&mut b)?;
                ensure!(!topic.is_empty() && !topic.contains(['+', '#']), "sujet MQTT invalide");
                let id = if qos > 0 { get_u16(&mut b)? } else { 0 };
                Packet::Publish(Publish { topic, payload: b.to_vec(), qos, retain: flags & 1 != 0, dup: flags & 8 != 0, id })
            }
            4 => Packet::PubAck(get_u16(&mut b)?),
            5 => Packet::PubRec(get_u16(&mut b)?),
            6 => Packet::PubRel(get_u16(&mut b)?),
            7 => Packet::PubComp(get_u16(&mut b)?),
            8 => {
                let id = get_u16(&mut b)?;
                let mut filters = Vec::new();
                while !b.is_empty() {
                    let f = get_text(&mut b)?;
                    ensure!(!b.is_empty(), "message MQTT tronqué");
                    filters.push((f, b.get_u8() & 3));
                }
                Packet::Subscribe { id, filters }
            }
            9 => Packet::SubAck { id: get_u16(&mut b)?, codes: b.to_vec() },
            10 => {
                let id = get_u16(&mut b)?;
                let mut filters = Vec::new();
                while !b.is_empty() {
                    filters.push(get_text(&mut b)?);
                }
                Packet::Unsubscribe { id, filters }
            }
            11 => Packet::UnsubAck(get_u16(&mut b)?),
            12 => Packet::PingReq,
            13 => Packet::PingResp,
            14 => Packet::Disconnect,
            n => bail!("message MQTT inconnu ({n})"),
        }))
    }
}

/// Un abonnement est-il bien formé ? `+` occupe un niveau entier, `#` le dernier.
pub fn valid_filter(f: &str) -> bool {
    let n = f.split('/').count();
    !f.is_empty() && f.split('/').enumerate().all(|(i, l)| match l {
        "+" => true,
        "#" => i + 1 == n,
        l => !l.contains(['+', '#']),
    })
}

/// Ce sujet répond-il à cet abonnement ? Les sujets `$…` du serveur ne répondent pas aux jokers.
pub fn matches(filter: &str, topic: &str) -> bool {
    if topic.starts_with('$') && filter.starts_with(['+', '#']) {
        return false;
    }
    let (mut f, mut t) = (filter.split('/'), topic.split('/'));
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) | (None, None) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_survive_the_trip_even_cut() {
        let long = Publish { topic: "zigbee2mqtt/bridge/devices".into(), payload: vec![b'x'; 70_000], qos: 1, retain: true, id: 9, ..Default::default() };
        let all = [
            Packet::Connect(Box::new(Connect { client: "tasmota".into(), level: 4, clean: true, keep_alive: 30, user: Some("u".into()), password: Some(b"p".to_vec()), will: Some(Publish { topic: "t/LWT".into(), payload: b"Offline".to_vec(), qos: 1, retain: true, ..Default::default() }) })),
            Packet::ConnAck { present: false, code: 5 },
            Packet::Publish(long),
            Packet::PubAck(1),
            Packet::PubRel(2),
            Packet::Subscribe { id: 3, filters: vec![("a/#".into(), 1), ("b/+/c".into(), 0)] },
            Packet::SubAck { id: 3, codes: vec![0, 0x80] },
            Packet::Unsubscribe { id: 4, filters: vec!["a/#".into()] },
            Packet::PingReq,
            Packet::Disconnect,
        ];
        let mut c = Codec { max: MAX };
        let mut bytes = BytesMut::new();
        all.iter().for_each(|p| c.encode(p.clone(), &mut bytes).unwrap());
        let (mut read, mut got) = (BytesMut::new(), Vec::new());
        for part in bytes.chunks(777) {
            read.extend_from_slice(part);
            while let Some(p) = c.decode(&mut read).unwrap() {
                got.push(p);
            }
        }
        assert_eq!(got, all);
        // Un message plus long que permis est refusé dès son annonce.
        let mut b = BytesMut::from(&[0x30u8, 0xFF, 0xFF, 0x7F][..]);
        assert!(Codec { max: 1000 }.decode(&mut b).is_err());
    }

    #[test]
    fn topics_match_as_the_norm_says() {
        for (f, t, ok) in [("a/#", "a", true), ("a/#", "a/b/c", true), ("+/b", "a/b", true), ("+", "a/b", false), ("a/+", "a", false), ("#", "$SYS/x", false), ("$SYS/#", "$SYS/x", true), ("a/b", "a/b", true), ("a/b", "a/c", false)] {
            assert_eq!(matches(f, t), ok, "{f} / {t}");
        }
        assert!(valid_filter("a/+/#") && !valid_filter("a/#/b") && !valid_filter("a+") && !valid_filter(""));
    }

    #[test]
    fn damaged_packets_never_stop_the_server() {
        let write = |p: Packet| {
            let mut b = BytesMut::new();
            Codec { max: 4096 }.encode(p, &mut b).unwrap();
            b.to_vec()
        };
        let will = Some(Publish { topic: "a/b".into(), payload: b"off".to_vec(), qos: 1, ..Default::default() });
        let hello = write(Packet::Connect(Box::new(Connect { client: "lampe".into(), level: 4, clean: true, keep_alive: 30, user: Some("u".into()), password: Some(b"p".to_vec()), will })));
        let say = write(Packet::Publish(Publish { topic: "a/b".into(), payload: b"on".to_vec(), qos: 1, id: 7, ..Default::default() }));
        let listen = write(Packet::Subscribe { id: 3, filters: vec![("a/#".into(), 1), ("+/b".into(), 0)] });
        crate::noise::damaged(&[&hello, &say, &listen], |m| {
            // Chaque genre de message, avec ce contenu.
            for first in std::iter::once(m.first().copied().unwrap_or(0)).chain((1..=15).map(|k| k << 4 | m.len() as u8 & 0x0F)) {
                let body = m.get(2..).unwrap_or_default();
                let mut b = BytesMut::from(&[&[first, (body.len() & 0x7F) as u8], body].concat()[..]);
                while let Ok(Some(_)) = (Codec { max: 4096 }).decode(&mut b) {}
            }
            let mut b = BytesMut::from(m);
            while let Ok(Some(_)) = (Codec { max: 4096 }).decode(&mut b) {}
            let text = String::from_utf8_lossy(m);
            valid_filter(&text);
            matches(&text, "a/b/c");
            matches("a/+/#", &text);
        });
    }
}
