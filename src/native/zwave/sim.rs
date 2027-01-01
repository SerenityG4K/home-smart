//! Un réseau Z-Wave simulé, pour la démo et les essais. `zwave_sim` joue la clé et des appareils
//! simples, chiffrement compris ; un relais placé devant elle y ajoute les réponses des volets,
//! thermostats et serrures.

use crate::native::port::Port;
use futures::{SinkExt, StreamExt};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio_util::codec::Framed;
use zwave_host::SecurityClass;
use zwave_serial::frame::FrameCodec;
use zwave_serial::message::{setup, ApplicationCommand, RxStatus};
use zwave_serial::{Frame, FrameType, FunctionId as F};
use zwave_sim::node::{NodeSpec, Security};
use zwave_sim::{SimConfig, SimHandle, Simulator};

/// Appareils déjà sur le réseau, dans l'ordre de leurs numéros (à partir de 2).
const JOINED: [&str; 4] = ["prise", "volet", "thermostat", "serrure"];
/// Celui qui attend d'être ajouté.
pub const NEW: &str = "capteur";

/// État des fonctions que le relais simule.
#[derive(Default, Debug)]
pub struct Extra {
    pub level: u8,
    pub mode: u8,
    pub target: u16,
    pub lock: u8,
}

#[derive(Clone)]
pub struct House {
    handle: Arc<Mutex<Option<SimHandle>>>,
    pub extra: Arc<Mutex<BTreeMap<u8, Extra>>>,
    /// Région radio : l'Europe (0) au départ.
    region: Arc<AtomicU8>,
}

fn spec(name: &str, class: (u8, u8), ccs: &[u16], product_id: u16) -> NodeSpec {
    let mut s = NodeSpec::switch(name);
    s.ccs.retain(|(c, _)| ![0x25, 0x32, 0x70, 0x7A, 0x20].contains(c));
    s.ccs.extend(ccs.iter().map(|c| (*c, 1)));
    (s.generic, s.specific, s.product_id) = (class.0, class.1, product_id);
    s
}

fn newcomer() -> NodeSpec {
    let mut s = NodeSpec::s2_sensor(NEW, vec![SecurityClass::S2Authenticated]);
    s.security = Security::S2(vec![SecurityClass::S2Authenticated]);
    s
}

impl House {
    pub fn new() -> Self {
        let extra = BTreeMap::from([(3, Extra { level: 99, ..Default::default() }), (4, Extra { mode: 1, target: 200, ..Default::default() }), (5, Extra { lock: 0xFF, ..Default::default() })]);
        House { handle: Arc::default(), extra: Arc::new(Mutex::new(extra)), region: Arc::default() }
    }

    /// Branche la clé simulée ; de nouveau, après une remise à neuf.
    pub async fn plug(&self) -> Box<dyn Port> {
        let (host, relay_in) = tokio::io::duplex(8192);
        let (relay_out, stick) = tokio::io::duplex(8192);
        tokio::spawn(relay(relay_in, relay_out, self.extra.clone(), self.region.clone()));
        let old = self.handle.lock().unwrap().clone();
        match old {
            Some(h) => h.attach(stick).await,
            None => {
                let sim = Simulator::new(SimConfig { long_range: false, ..Default::default() })
                    .with_joined_node(NodeSpec::switch(JOINED[0]))
                    .with_joined_node(spec(JOINED[1], (0x11, 6), &[0x26], 11))
                    .with_joined_node(spec(JOINED[2], (0x08, 6), &[0x31, 0x40, 0x42, 0x43], 12))
                    .with_joined_node(spec(JOINED[3], (0x40, 3), &[0x62], 13))
                    .with_node(newcomer());
                *self.handle.lock().unwrap() = Some(sim.spawn(stick));
            }
        }
        Box::new(host)
    }

    pub fn handle(&self) -> SimHandle {
        self.handle.lock().unwrap().clone().expect("clé simulée branchée")
    }

    /// Code écrit sur l'appareil à ajouter.
    pub fn pin(&self) -> String {
        format!("{:05}", newcomer().dsk().pin())
    }

    /// Quelqu'un appuie bientôt sur le bouton de cet appareil ; `None` : celui à ajouter.
    pub fn press_soon(&self, node: Option<u16>) {
        let h = self.handle();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(if cfg!(test) { 500 } else { 2_500 })).await;
            let mut who = NEW;
            for name in JOINED {
                if node.is_some() && h.node_id(name).await == node {
                    who = name;
                }
            }
            h.press(who).await;
        });
    }
}

/// Ce que répond un appareil simulé ici à une commande en clair.
fn reply(node: u8, x: &mut Extra, c: &[u8]) -> Option<Vec<u8>> {
    match (node, c) {
        // « Commande suivie » : la clé simulée en accuse réception.
        (_, [0x6C, 1, _, _, inner @ ..]) => return reply(node, x, inner),
        (3, [0x26, 1, v, ..]) => x.level = *v,
        (3, [0x26, 2]) => return Some(vec![0x26, 3, x.level]),
        (4, [0x40, 1, m, ..]) => x.mode = *m,
        (4, [0x40, 2]) => return Some(vec![0x40, 3, x.mode]),
        // Éteint, chauffage, éco.
        (4, [0x40, 4]) => return Some(vec![0x40, 5, 0b0000_0011, 0b0000_1000]),
        (4, [0x42, 2]) => return Some(vec![0x42, 3, u8::from(x.mode == 1)]),
        (4, [0x43, 1, _, _, hi, lo]) => x.target = u16::from_be_bytes([*hi, *lo]),
        (4, [0x43, 2, kind]) => {
            let [hi, lo] = if *kind == 11 { 170u16 } else { x.target }.to_be_bytes();
            return Some(vec![0x43, 3, *kind, 0x22, hi, lo]);
        }
        (5, [0x62, 1, m, ..]) => x.lock = *m,
        (5, [0x62, 2]) => return Some(vec![0x62, 3, x.lock, 0, 0, 0xFE, 0xFE]),
        _ => {}
    }
    None
}

/// Passe les trames entre HomeSmart et la clé simulée, en y glissant les réponses de `reply` et la
/// région radio (`zwave_sim` se dit toujours américaine au départ).
async fn relay(host: DuplexStream, stick: DuplexStream, extra: Arc<Mutex<BTreeMap<u8, Extra>>>, region: Arc<AtomicU8>) {
    let (mut host, mut stick) = (Framed::new(host, FrameCodec::default()), Framed::new(stick, FrameCodec::default()));
    pass(&mut host, &mut stick, extra, region).await;
    // HomeSmart est parti, peut-être avec une trame encore en route : `zwave_sim` s'arrête pour de bon
    // s'il ne peut plus en accuser réception. Il finit donc de répondre, puis attend le prochain branchement.
    drop(host);
    let _ = SinkExt::<Frame>::close(&mut stick).await;
    while let Some(Ok(_)) = stick.next().await {}
}

type Line = Framed<DuplexStream, FrameCodec>;

/// Jusqu'à ce qu'un des deux côtés se ferme.
async fn pass(host: &mut Line, stick: &mut Line, extra: Arc<Mutex<BTreeMap<u8, Extra>>>, region: Arc<AtomicU8>) {
    let (late, mut due) = mpsc::unbounded_channel::<Frame>();
    loop {
        tokio::select! {
            f = host.next() => {
                let Some(Ok(f)) = f else { return };
                if let Frame::Data(d) = &f {
                    if let (true, [setup::SET_RF_REGION, r, ..]) = (d.function == F::SERIAL_API_SETUP.0, d.payload.as_slice()) {
                        region.store(*r, Relaxed);
                    }
                    // Envoi à un appareil : numéro, longueur, commande, options.
                    if let (FrameType::Request, true, [node, len, rest @ ..]) = (d.kind, d.function == F::SEND_DATA.0, d.payload.as_slice()) {
                        let answer = extra.lock().unwrap().get_mut(node).and_then(|x| reply(*node, x, rest.get(..usize::from(*len))?));
                        if let Some(command) = answer {
                            let frame = ApplicationCommand { rx_status: RxStatus(0), source: (*node).into(), destination: None, command, rssi: Some(-60) }.to_frame(1);
                            let late = late.clone();
                            // Après l'accusé radio, comme un vrai.
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(40)).await;
                                let _ = late.send(Frame::Data(frame));
                            });
                        }
                    }
                }
                if stick.send(f).await.is_err() { return }
            }
            f = stick.next() => {
                let Some(Ok(mut f)) = f else { return };
                if let Frame::Data(d) = &mut f {
                    if d.function == F::SERIAL_API_SETUP.0 && d.payload.first() == Some(&setup::GET_RF_REGION) {
                        d.payload = vec![setup::GET_RF_REGION, region.load(Relaxed)];
                    }
                }
                if host.send(f).await.is_err() { return }
            }
            Some(f) = due.recv() => if host.send(f).await.is_err() { return },
        }
    }
}
