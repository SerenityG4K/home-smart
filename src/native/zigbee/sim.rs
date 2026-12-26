//! Une maison Zigbee simulée, derrière une fausse clé Texas Instruments : les mêmes octets qu'une
//! vraie, pour la démo et les essais.

use super::device::{Endpoint, MULTISTATE};
use super::stick::{Bytes, Frame, HOME, OUR_ENDPOINT};
use super::zcl::{self, *};
use super::znp;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;

/// Ce que la radio capte.
#[derive(Clone, Debug)]
pub enum Heard {
    Frame(Frame),
    Joined { nwk: u16, ieee: u64 },
    Left { nwk: u16, ieee: u64 },
}

#[derive(Clone, Debug)]
pub struct SimDevice {
    pub ieee: u64,
    pub nwk: u16,
    pub awake: bool,
    pub endpoints: Vec<Endpoint>,
    pub attrs: HashMap<(u8, u16, u16), (u8, Vec<u8>)>,
}

impl SimDevice {
    pub fn new(nwk: u16, maker: &str, model: &str, awake: bool, device: u16, inputs: &[u16], outputs: &[u16]) -> Self {
        let mut d = SimDevice {
            ieee: 0x00A4_C138_0000_0000 | u64::from(nwk),
            nwk,
            awake,
            endpoints: vec![Endpoint { id: 1, profile: HOME, device, inputs: [&[BASIC], inputs].concat(), outputs: outputs.to_vec() }],
            attrs: HashMap::new(),
        };
        let text = |s: &str| (0x42, [&[s.len() as u8], s.as_bytes()].concat());
        d.attrs.insert((1, BASIC, 4), text(maker));
        d.attrs.insert((1, BASIC, 5), text(model));
        d.attrs.insert((1, BASIC, 6), text("20260412"));
        d.set(1, BASIC, 0, U8, 8);
        d
    }

    pub fn set(&mut self, ep: u8, cluster: u16, attr: u16, kind: u8, v: i64) {
        self.attrs.insert((ep, cluster, attr), (kind, encode(kind, v)));
    }

    pub fn with(mut self, values: &[(u16, u16, u8, i64)]) -> Self {
        values.iter().for_each(|(c, a, k, v)| self.set(1, *c, *a, *k, *v));
        self
    }

    pub fn get(&self, ep: u8, cluster: u16, attr: u16) -> i64 {
        self.attrs.get(&(ep, cluster, attr)).map_or(0, |(_, raw)| Bytes(raw).uint(raw.len()).unwrap_or(0) as i64)
    }

    /// Message spontané de l'appareil : l'état de ces attributs.
    pub fn report(&self, ep: u8, cluster: u16, attrs: &[u16]) -> Frame {
        let mut data = vec![0x18, attrs.first().copied().unwrap_or(0) as u8 ^ 0x5A, REPORT];
        for a in attrs {
            if let Some((kind, raw)) = self.attrs.get(&(ep, cluster, *a)) {
                data.extend_from_slice(&a.to_le_bytes());
                data.push(*kind);
                data.extend_from_slice(raw);
            }
        }
        self.says(ep, cluster, data)
    }

    pub fn says(&self, ep: u8, cluster: u16, data: Vec<u8>) -> Frame {
        Frame { nwk: self.nwk, profile: HOME, cluster, src: ep, dst: OUR_ENDPOINT, lqi: 160, data }
    }

    /// Question de service ; rend la suite de la réponse, après le numéro.
    fn service(&self, cluster: u16, body: &[u8]) -> Vec<u8> {
        let [lo, hi] = self.nwk.to_le_bytes();
        match cluster {
            0x0001 => [&[0][..], &self.ieee.to_le_bytes(), &[lo, hi]].concat(),
            0x0002 => vec![0, lo, hi, if self.awake { 1 } else { 2 }, 0x40, if self.awake { 0x8E } else { 0x80 }, 0, 0, 82, 82, 0, 0, 0, 82, 0, 0],
            0x0005 => [&[0, lo, hi, self.endpoints.len() as u8][..], &self.endpoints.iter().map(|p| p.id).collect::<Vec<_>>()].concat(),
            0x0004 => {
                let Some(p) = self.endpoints.iter().find(|p| Some(&p.id) == body.get(2)) else { return vec![0x82, lo, hi, 0] };
                let mut d = vec![p.id];
                d.extend_from_slice(&p.profile.to_le_bytes());
                d.extend_from_slice(&p.device.to_le_bytes());
                d.push(1);
                for list in [&p.inputs, &p.outputs] {
                    d.push(list.len() as u8);
                    d.extend(list.iter().flat_map(|c| c.to_le_bytes()));
                }
                [&[0, lo, hi, d.len() as u8][..], &d].concat()
            }
            0x0021 | 0x0034 => vec![0],
            _ => vec![0x84],
        }
    }

    /// Commande d'une fonction : (état, attributs changés).
    fn obey(&mut self, ep: u8, cluster: u16, cmd: u8, body: &[u8]) -> (u8, Vec<u16>) {
        let byte = |i: usize| i64::from(body.get(i).copied().unwrap_or(0));
        let word = |i: usize| byte(i) | byte(i + 1) << 8;
        match (cluster, cmd) {
            (ON_OFF, 0..=2) => {
                let on = if cmd == 2 { 1 - self.get(ep, ON_OFF, 0) } else { i64::from(cmd) };
                self.set(ep, ON_OFF, 0, BOOL, on);
                if self.attrs.contains_key(&(ep, ELECTRIC, 0x050B)) {
                    self.set(ep, ELECTRIC, 0x050B, I16, on * 42);
                }
                (0, vec![0])
            }
            (LEVEL, 0 | 4) => {
                self.set(ep, LEVEL, 0, U8, byte(0));
                if cmd == 4 {
                    self.set(ep, ON_OFF, 0, BOOL, i64::from(byte(0) > 0));
                }
                (0, vec![0])
            }
            (COLOR, 7) => {
                self.set(ep, COLOR, 3, U16, word(0));
                self.set(ep, COLOR, 4, U16, word(2));
                self.set(ep, COLOR, 8, ENUM8, 1);
                (0, vec![3, 4, 8])
            }
            (COLOR, 0x0A) => {
                self.set(ep, COLOR, 7, U16, word(0));
                self.set(ep, COLOR, 8, ENUM8, 2);
                (0, vec![7, 8])
            }
            (COVER, 0 | 1 | 5) => {
                self.set(ep, COVER, 8, U8, if cmd == 5 { byte(0) } else { i64::from(cmd) * 100 });
                (0, vec![8])
            }
            (COVER, 2) | (IDENTIFY, _) | (SIREN, 0) | (ZONE, 0) => (0, vec![]),
            (LOCK, 0 | 1) => {
                self.set(ep, LOCK, 0, ENUM8, 1 + i64::from(cmd));
                (0, vec![0])
            }
            _ => (0x81, vec![]),
        }
    }

    /// Reçoit un message ; rend ses réponses.
    fn receive(&mut self, f: &Frame) -> Vec<Frame> {
        if f.profile == 0 {
            let Some((seq, body)) = f.data.split_first() else { return vec![] };
            let data = [&[*seq][..], &self.service(f.cluster, body)].concat();
            return vec![Frame { nwk: self.nwk, cluster: f.cluster | 0x8000, data, ..Default::default() }];
        }
        let Some(m) = zcl::parse(&f.data) else { return vec![] };
        let ep = f.dst;
        let answer = |cmd: u8, body: &[u8]| self.says(ep, f.cluster, [&[0x18, m.seq, cmd], body].concat());
        if m.specific {
            let (status, changed) = self.obey(ep, f.cluster, m.cmd, m.body);
            let mut out = vec![self.says(ep, f.cluster, vec![0x18, m.seq, DEFAULT_ANSWER, m.cmd, status])];
            if !changed.is_empty() {
                out.push(self.report(ep, f.cluster, &changed));
            }
            if (f.cluster, m.cmd) == (LEVEL, 4) {
                out.push(self.report(ep, ON_OFF, &[0]));
            }
            if f.cluster == ON_OFF && self.attrs.contains_key(&(ep, ELECTRIC, 0x050B)) {
                out.push(self.report(ep, ELECTRIC, &[0x050B]));
            }
            return out;
        }
        match m.cmd {
            READ => {
                let mut body = Vec::new();
                for a in m.body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])) {
                    body.extend_from_slice(&a.to_le_bytes());
                    match self.attrs.get(&(ep, f.cluster, a)) {
                        Some((kind, raw)) => {
                            body.extend_from_slice(&[0, *kind]);
                            body.extend_from_slice(raw);
                        }
                        None => body.push(0x86),
                    }
                }
                vec![answer(READ_ANSWER, &body)]
            }
            WRITE => {
                let out = vec![answer(WRITE_ANSWER, &[0])];
                if let [lo, hi, kind, raw @ ..] = m.body {
                    self.attrs.insert((ep, f.cluster, u16::from_le_bytes([*lo, *hi])), (*kind, raw.to_vec()));
                }
                out
            }
            REPORTING => vec![answer(REPORTING_ANSWER, &[0])],
            _ => vec![],
        }
    }
}

/// Les appareils à portée de la clé.
#[derive(Default)]
pub struct World {
    pub devices: Vec<SimDevice>,
    /// Arriveront quand le réseau s'ouvrira.
    pub waiting: Vec<SimDevice>,
    /// Ne répondent plus.
    pub silent: HashSet<u16>,
    pub open: bool,
    /// Messages reçus par les appareils : (appareil, fonction, données).
    pub heard: Vec<(u16, u16, Vec<u8>)>,
}

impl World {
    /// Un message part : livré ou non, et ce qui revient.
    pub fn send(&mut self, f: &Frame) -> (bool, Vec<Heard>) {
        self.heard.push((f.nwk, f.cluster, f.data.clone()));
        let silent = self.silent.contains(&f.nwk);
        let Some(i) = self.devices.iter().position(|d| d.nwk == f.nwk).filter(|_| !silent) else { return (false, vec![]) };
        let mut out: Vec<Heard> = self.devices[i].receive(f).into_iter().map(Heard::Frame).collect();
        if (f.profile, f.cluster) == (0, 0x0034) {
            let d = self.devices.remove(i);
            out.push(Heard::Left { nwk: d.nwk, ieee: d.ieee });
        }
        (true, out)
    }

    /// Le réseau s'ouvre : qui attendait entre.
    pub fn permit(&mut self, secs: u8) -> Vec<Heard> {
        self.open = secs > 0;
        if !self.open {
            return vec![];
        }
        let new = std::mem::take(&mut self.waiting);
        let out = new.iter().map(|d| Heard::Joined { nwk: d.nwk, ieee: d.ieee }).collect();
        self.devices.extend(new);
        out
    }
}

pub type Shared = Arc<Mutex<World>>;

/// Fausse clé Texas Instruments ; `formed` : elle a déjà un réseau. `say` : ce que les appareils
/// disent d'eux-mêmes.
pub fn stick(world: Shared, formed: bool, say: (mpsc::UnboundedSender<Heard>, mpsc::UnboundedReceiver<Heard>), join_after: Duration) -> DuplexStream {
    let (ours, mut port) = tokio::io::duplex(64 * 1024);
    let (tx, mut rx) = say;
    tokio::spawn(async move {
        let mut key = Key { nv: HashMap::new(), running: false, registered: false };
        if formed {
            key.nv.insert(0x0060, vec![0x55]);
            key.nv.insert(0x0021, vec![1; 116]);
        }
        let mut reader = znp::Reader::default();
        let mut buf = [0u8; 1024];
        loop {
            let mut out = Vec::new();
            tokio::select! {
                n = port.read(&mut buf) => {
                    let Ok(n @ 1..) = n else { return };
                    for m in reader.push(&buf[..n]) {
                        // Ouverture du réseau : les nouveaux arrivent un peu après.
                        if (m.0, m.1) == (0x25, 0x36) {
                            for h in world.lock().unwrap().permit(m.2.get(3).copied().unwrap_or(0)) {
                                let tx = tx.clone();
                                tokio::spawn(async move {
                                    tokio::time::sleep(join_after).await;
                                    let _ = tx.send(h);
                                });
                            }
                        }
                        out.extend(key.answer(&m, &world));
                    }
                }
                Some(h) = rx.recv() => out.push(told(&h)),
            }
            for m in out {
                if port.write_all(&m).await.is_err() {
                    return;
                }
            }
        }
    });
    ours
}

struct Key {
    nv: HashMap<u16, Vec<u8>>,
    running: bool,
    registered: bool,
}

impl Key {
    fn answer(&mut self, m: &znp::Message, world: &Shared) -> Vec<Vec<u8>> {
        let (a, b, d) = (m.0, m.1, &m.2[..]);
        let ok = |body: &[u8]| znp::frame(a & 0x1F | 0x60, b, body);
        let id = || u16::from_le_bytes([d[0], d[1]]);
        match (a, b) {
            (0x21, 0x01) => vec![ok(&[0x59, 0x06])],
            (0x21, 0x02) => vec![ok(&[2, 1, 2, 7, 1, 0x10, 0x27, 0x35, 0x01])],
            (0x41, 0x00) => {
                if self.nv.get(&0x0003).is_some_and(|v| v[0] & 2 != 0) {
                    self.nv.retain(|k, _| *k == 0x0003);
                }
                (self.running, self.registered) = (false, false);
                vec![znp::frame(0x41, 0x80, &[0, 2, 1, 2, 7, 1])]
            }
            (0x21, 0x07) => {
                let new = !self.nv.contains_key(&id());
                self.nv.entry(id()).or_insert_with(|| d[5..].to_vec());
                vec![ok(&[if new { 9 } else { 0 }])]
            }
            (0x21, 0x08) => vec![match self.nv.get(&id()) {
                Some(v) => ok(&[&[0, v.len() as u8][..], v].concat()),
                None => ok(&[2, 0]),
            }],
            (0x21, 0x09) => {
                self.nv.insert(id(), d[4..].to_vec());
                vec![ok(&[0])]
            }
            (0x27, 0x00) => vec![ok(&[&[0][..], &0x00124B00_DEC0DE01u64.to_le_bytes(), &[0, 0, 7, if self.running { 9 } else { 0 }, 0]].concat())],
            (0x25, 0x40) | (0x2F, 0x05) => {
                self.running = true;
                self.nv.entry(0x0021).or_insert_with(|| vec![1; 116]);
                vec![ok(&[0]), znp::frame(0x45, 0xC0, &[9])]
            }
            (0x25, 0x50) => {
                let pan = self.nv.get(&0x0083).cloned().unwrap_or(vec![0x62, 0x1A]);
                let channels = self.nv.get(&0x0084).map_or(1 << 15, |v| Bytes(v).u32().unwrap_or(0));
                vec![ok(&[&[0, 0, 9][..], &pan, &[0, 0], &[0xDD; 8], &[0; 8], &[channels.trailing_zeros() as u8]].concat())]
            }
            (0x24, 0x00) => vec![ok(&[if std::mem::replace(&mut self.registered, true) { 0xB8 } else { 0 }])],
            (0x24, 0x01) => {
                let f = Frame { nwk: id(), profile: HOME, cluster: u16::from_le_bytes([d[4], d[5]]), src: d[3], dst: d[2], lqi: 0, data: d[10..].to_vec() };
                let (delivered, back) = world.lock().unwrap().send(&f);
                let mut out = vec![ok(&[0]), znp::frame(0x44, 0x80, &[if delivered { 0 } else { 0xE9 }, d[3], d[6]])];
                out.extend(back.iter().map(told));
                out
            }
            (0x25, 0x36) => vec![ok(&[0])],
            // Questions de service.
            (0x25, c) => {
                let (nwk, body) = if c == 1 { (id(), d) } else { (id(), &d[2..]) };
                let f = Frame { nwk, cluster: c.into(), data: [&[0][..], body].concat(), ..Default::default() };
                let (_, back) = world.lock().unwrap().send(&f);
                std::iter::once(ok(&[0])).chain(back.iter().map(told)).collect()
            }
            (0x2F, 0x08) => vec![ok(&[0])],
            _ => vec![znp::frame(0x60, 0x00, &[2, a, b])],
        }
    }
}

/// Une nouvelle, comme la clé la dit.
fn told(h: &Heard) -> Vec<u8> {
    match h {
        Heard::Joined { nwk, ieee } => znp::frame(0x45, 0xCA, &[&nwk.to_le_bytes()[..], &ieee.to_le_bytes(), &[0, 0]].concat()),
        Heard::Left { nwk, ieee } => znp::frame(0x45, 0xC9, &[&nwk.to_le_bytes()[..], &ieee.to_le_bytes(), &[1, 0, 0]].concat()),
        Heard::Frame(f) if f.profile == 0 => {
            let (_, body) = f.data.split_first().expect("numéro");
            let src = if f.cluster == 0x8001 { vec![] } else { f.nwk.to_le_bytes().to_vec() };
            znp::frame(0x45, 0x80 | f.cluster as u8, &[&src[..], body].concat())
        }
        Heard::Frame(f) => {
            let mut b = vec![0, 0];
            b.extend_from_slice(&f.cluster.to_le_bytes());
            b.extend_from_slice(&f.nwk.to_le_bytes());
            b.extend_from_slice(&[f.src, f.dst, 0, f.lqi, 0, 0, 0, 0, 0, 0, f.data.len() as u8]);
            b.extend_from_slice(&f.data);
            b.extend_from_slice(&[0, 0, 30]);
            znp::frame(0x44, 0x81, &b)
        }
    }
}

// ---- Démo ----------------------------------------------------------------------------------------

/// Lampe de couleur.
pub fn lamp(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "IKEA of Sweden", "TRADFRI bulb E27 CWS 806lm", true, 0x010D, &[IDENTIFY, 0x0004, SCENES, ON_OFF, LEVEL, COLOR], &[SCENES, 0x0019, 0x0020]).with(&[
        (ON_OFF, 0, BOOL, 1),
        (ON_OFF, 0x4003, ENUM8, 255),
        (LEVEL, 0, U8, 165),
        (COLOR, 0x400A, MAP16, 0x1F),
        (COLOR, 0x400B, U16, 153),
        (COLOR, 0x400C, U16, 500),
        (COLOR, 3, U16, 30_138),
        (COLOR, 4, U16, 26_909),
        (COLOR, 7, U16, 370),
        (COLOR, 8, ENUM8, 2),
    ])
}

/// Prise qui mesure.
pub fn plug(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "_TZ3000_gjnozsaz", "TS011F", true, 0x0051, &[IDENTIFY, 0x0004, SCENES, ON_OFF, METERING, ELECTRIC], &[0x000A, 0x0019]).with(&[
        (ON_OFF, 0, BOOL, 1),
        (ON_OFF, 0x8000, BOOL, 0),
        (ON_OFF, 0x8002, ENUM8, 2),
        (METERING, 0, U48, 1284),
        (METERING, 0x0300, ENUM8, 0),
        (ELECTRIC, 0x0505, U16, 231),
        (ELECTRIC, 0x0508, U16, 183),
        (ELECTRIC, 0x050B, I16, 42),
    ])
}

fn climate(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "LUMI", "lumi.weather", false, 0x5F01, &[IDENTIFY, POWER, TEMPERATURE, HUMIDITY, PRESSURE, 0xFFFF], &[0x0000, 0x0004]).with(&[
        (POWER, 0x0021, U8, 178),
        (TEMPERATURE, 0, I16, 2070),
        (HUMIDITY, 0, U16, 4830),
        (PRESSURE, 0, I16, 1018),
    ])
}

fn contact(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "_TZ3000_26fmupbb", "TS0203", false, 0x0402, &[POWER, IDENTIFY, ZONE], &[0x0019]).with(&[(POWER, 0x0021, U8, 200), (ZONE, 1, MAP16, 0x0015), (ZONE, 2, MAP16, 0)])
}

fn shutter(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "Legrand", "Shutter switch with neutral", true, 0x0202, &[IDENTIFY, 0x0004, SCENES, COVER], &[0x0019]).with(&[(COVER, 8, U8, 35)])
}

fn valve(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "SONOFF", "TRVZB", false, 0x0301, &[POWER, IDENTIFY, THERMOSTAT], &[0x000A, 0x0019]).with(&[
        (POWER, 0x0021, U8, 142),
        (THERMOSTAT, 0x0000, I16, 1940),
        (THERMOSTAT, 0x0012, I16, 2000),
        (THERMOSTAT, 0x0015, I16, 400),
        (THERMOSTAT, 0x0016, I16, 3500),
        (THERMOSTAT, 0x001B, ENUM8, 2),
        (THERMOSTAT, 0x001C, ENUM8, 4),
        (THERMOSTAT, 0x0029, MAP16, 1),
    ])
}

fn remote(nwk: u16) -> SimDevice {
    SimDevice::new(nwk, "LUMI", "lumi.remote.b1acn01", false, 0x0100, &[IDENTIFY, POWER, MULTISTATE], &[]).with(&[(POWER, 0x0021, U8, 164), (MULTISTATE, 0x55, U16, 1)])
}

/// La maison de la démo, et une prise qui attend d'être ajoutée.
pub fn house() -> DuplexStream {
    let devices = vec![lamp(0x1A01), climate(0x1A02), contact(0x1A03), shutter(0x1A04), valve(0x1A05), remote(0x1A06)];
    let (tx, rx) = mpsc::unbounded_channel();
    // Une fois la clé ouverte, les appareils déjà sur le réseau se font connaître.
    let hello: Vec<Heard> = devices.iter().map(|d| Heard::Joined { nwk: d.nwk, ieee: d.ieee }).collect();
    let button = devices[5].report(1, MULTISTATE, &[0x55]);
    let later = tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        for h in hello {
            let _ = later.send(h);
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
        let _ = later.send(Heard::Frame(button));
    });
    let world = Arc::new(Mutex::new(World { devices, waiting: vec![plug(0x1A07)], ..Default::default() }));
    stick(world, true, (tx, rx), Duration::from_secs(4))
}
