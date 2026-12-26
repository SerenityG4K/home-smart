//! Clés Silicon Labs : commandes EZSP (document UG100) par-dessus la liaison ASH. Protocole 8 et
//! suivants ; à partir du 14, les états tiennent sur quatre octets et quelques trames changent.

use super::ash;
use super::stick::{Bytes, Frame, NewNetwork, StickEvent, StickInfo, OUR_ENDPOINT, HOME, ROUTERS, WELL_KNOWN_KEY};
use crate::native::port::Port;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

const VERSION: u16 = 0x0000;
const ADD_ENDPOINT: u16 = 0x0002;
const SET_CONCENTRATOR: u16 = 0x0010;
const NETWORK_INIT: u16 = 0x0017;
const STACK_STATUS: u16 = 0x0019;
const FORM_NETWORK: u16 = 0x001E;
const LEAVE_NETWORK: u16 = 0x0020;
const PERMIT_JOINING: u16 = 0x0022;
const TRUST_CENTER_JOIN: u16 = 0x0024;
const GET_EUI64: u16 = 0x0026;
const GET_NETWORK_PARAMETERS: u16 = 0x0028;
const SEND_UNICAST: u16 = 0x0034;
const SEND_BROADCAST: u16 = 0x0036;
const MESSAGE_SENT: u16 = 0x003F;
const INCOMING_MESSAGE: u16 = 0x0045;
const SET_CONFIGURATION: u16 = 0x0053;
const SET_POLICY: u16 = 0x0055;
const INVALID_COMMAND: u16 = 0x0058;
const SOURCE_ROUTE_MODE: u16 = 0x005A;
const SET_SECURITY: u16 = 0x0068;
const SET_VALUE: u16 = 0x00AB;
const ADD_TRANSIENT_KEY: u16 = 0x00AF;
const CLEAR_KEY_TABLE: u16 = 0x00B1;
const IMPORT_TRANSIENT_KEY: u16 = 0x0111;

/// Confirmation demandée, route cherchée s'il le faut, adresse courte cherchée aussi.
const APS_OPTIONS: u16 = 0x0040 | 0x0100 | 0x1000;
/// Un appareil sur pile ne relève ses messages que toutes les quelques secondes.
const DELIVERED_WITHIN: Duration = Duration::from_secs(12);
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// Réseau lancé, arrêté, ou absent de la clé.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Net {
    Unknown,
    Up,
    Down,
}

type Sent = Arc<Mutex<HashMap<u8, oneshot::Sender<bool>>>>;

pub struct Ezsp {
    out: mpsc::UnboundedSender<Vec<u8>>,
    /// Une commande à la fois : la réponse suivante est la sienne.
    answers: tokio::sync::Mutex<mpsc::UnboundedReceiver<(u8, u16, Vec<u8>)>>,
    seq: AtomicU8,
    tag: AtomicU8,
    version: AtomicU8,
    stack: Mutex<u16>,
    sent: Sent,
    net: watch::Receiver<Net>,
}

impl Ezsp {
    /// La clé vient d'être redémarrée par `stick::recognise`.
    pub(super) async fn start(port: Box<dyn Port>, events: mpsc::UnboundedSender<StickEvent>) -> Result<Ezsp> {
        let (out, to_send) = mpsc::unbounded_channel();
        let (heard, mut raw) = mpsc::unbounded_channel::<Vec<u8>>();
        let (answer, answers) = mpsc::unbounded_channel();
        let (net_tx, net) = watch::channel(Net::Unknown);
        let sent: Sent = Arc::default();
        let link = tokio::spawn(ash::run(port, to_send, heard));
        let waiting = sent.clone();
        tokio::spawn(async move {
            // Avant de connaître la version, l'en-tête est court ; ensuite il a cinq octets.
            let mut version = 0u8;
            while let Some(m) = raw.recv().await {
                let Some((seq, callback, id, body)) = header(&m, version != 0) else { continue };
                if !callback {
                    if id == VERSION {
                        version = body.first().copied().unwrap_or(0);
                    }
                    if answer.send((seq, id, body.to_vec())).is_err() {
                        break;
                    }
                    continue;
                }
                match id {
                    STACK_STATUS => {
                        let _ = net_tx.send(match (version >= 14, Bytes(body).uint(if version >= 14 { 4 } else { 1 })) {
                            (false, Some(0x90)) | (true, Some(0x15)) => Net::Up,
                            _ => Net::Down,
                        });
                    }
                    MESSAGE_SENT => {
                        if let Some((tag, ok)) = message_sent(body, version) {
                            if let Some(tx) = waiting.lock().unwrap().remove(&tag) {
                                let _ = tx.send(ok);
                            }
                        }
                    }
                    INCOMING_MESSAGE => {
                        if let Some(f) = incoming(body, version) {
                            let _ = events.send(StickEvent::Frame(f));
                        }
                    }
                    TRUST_CENTER_JOIN => {
                        let mut b = Bytes(body);
                        if let (Some(nwk), Some(ieee), Some(status)) = (b.u16(), b.u64(), b.u8()) {
                            let _ = events.send(if status == 2 { StickEvent::Left { ieee } } else { StickEvent::Joined { nwk, ieee } });
                        }
                    }
                    _ => {}
                }
            }
            let why = match link.await {
                Ok(Err(e)) => format!("{e:#}"),
                _ => "liaison fermée".into(),
            };
            let _ = events.send(StickEvent::Lost(why));
        });
        let s = Ezsp {
            out,
            answers: tokio::sync::Mutex::new(answers),
            seq: AtomicU8::new(0),
            tag: AtomicU8::new(0),
            version: AtomicU8::new(0),
            stack: Mutex::new(0),
            sent,
            net,
        };
        s.configure().await?;
        Ok(s)
    }

    fn version(&self) -> u8 {
        self.version.load(Ordering::Relaxed)
    }

    /// Taille d'un état dans les réponses.
    fn wide(&self) -> usize {
        if self.version() >= 14 { 4 } else { 1 }
    }

    async fn call(&self, id: u16, body: &[u8]) -> Result<Vec<u8>> {
        let mut answers = self.answers.lock().await;
        while answers.try_recv().is_ok() {}
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut m = if self.version() == 0 { vec![seq, 0x00, id as u8] } else { vec![seq, 0x00, 0x01, id as u8, (id >> 8) as u8] };
        m.extend_from_slice(body);
        self.out.send(m).map_err(|_| anyhow!("la clé Zigbee ne répond plus"))?;
        tokio::time::timeout(ANSWER_WITHIN, async {
            while let Some((s, got, body)) = answers.recv().await {
                if s == seq && got == id {
                    return Ok(body);
                }
                if s == seq && got == INVALID_COMMAND {
                    bail!("commande {id:#06x} inconnue de la clé");
                }
            }
            bail!("la clé Zigbee ne répond plus")
        })
        .await
        .context("la clé Zigbee ne répond pas à temps")?
    }

    /// Commande dont la réponse commence par un état ; rend la suite.
    async fn checked(&self, id: u16, body: &[u8], what: &str) -> Result<Vec<u8>> {
        let r = self.call(id, body).await?;
        let mut b = Bytes(&r);
        match b.uint(self.wide()) {
            Some(0) => Ok(b.0.to_vec()),
            Some(e) => bail!("{what} : refusé par la clé (code {e:#x})"),
            None => bail!("{what} : réponse illisible"),
        }
    }

    async fn configure(&self) -> Result<()> {
        let v = self.call(VERSION, &[8]).await.context("version de la clé")?;
        let version = *v.first().ok_or_else(|| anyhow!("version de la clé illisible"))?;
        if version < 8 {
            bail!("le logiciel de cette clé est trop ancien (EZSP {version}) : mets-la à jour, il faut EmberZNet 6.7 ou plus récent");
        }
        self.version.store(version, Ordering::Relaxed);
        let v = self.call(VERSION, &[version]).await.context("version de la clé")?;
        *self.stack.lock().unwrap() = Bytes(v.get(2..).unwrap_or_default()).u16().unwrap_or(0);

        // Réglages conseillés pour un coordinateur ; une clé qui en refuse un garde le sien.
        for (id, value) in [(0x19u8, 2u16), (0x12, 7680), (0x10, 30), (0x2D, 1), (0x0C, 2), (0x0D, 5), (0x11, 32), (0x13, 8), (0x36, 300)] {
            let [lo, hi] = value.to_le_bytes();
            if let Err(e) = self.checked(SET_CONFIGURATION, &[id, lo, hi], "réglage").await {
                tracing::debug!("zigbee : réglage {id:#04x} = {value} : {e:#}");
            }
        }
        self.policies(false).await?;
        // Les fonctions que nous écoutons et celles que nous commandons.
        let inputs = [0x0000u16, 0x0003, 0x0006, 0x000A, 0x0019, 0x0500, 0x0501];
        let outputs = [0x0000u16, 0x0003, 0x0004, 0x0005, 0x0006, 0x0008, 0x0020, 0x0101, 0x0102, 0x0201, 0x0202, 0x0300, 0x0400, 0x0402, 0x0405, 0x0406, 0x0500, 0x0502, 0x0702, 0x0B04, 0xEF00];
        let mut b = vec![OUR_ENDPOINT, HOME as u8, (HOME >> 8) as u8, 0x05, 0x00, 0, inputs.len() as u8, outputs.len() as u8];
        b.extend(inputs.iter().chain(&outputs).flat_map(|c| c.to_le_bytes()));
        self.checked(ADD_ENDPOINT, &b, "point d'accès").await?;
        Ok(())
    }

    /// Qui peut entrer. Fermé : seuls les appareils déjà connus reviennent.
    async fn policies(&self, open: bool) -> Result<()> {
        for (id, decision) in [(0x00u8, if open { 0x03u8 } else { 0x02 }), (0x01, 0x12), (0x04, 0x40), (0x05, 0x51), (0x06, 0x60)] {
            self.checked(SET_POLICY, &[id, decision], "règle d'entrée").await?;
        }
        Ok(())
    }

    /// Attend que le réseau soit dans cet état.
    async fn wait(&self, wanted: Net, within: Duration) -> bool {
        let mut rx = self.net.clone();
        let r = tokio::time::timeout(within, rx.wait_for(|n| *n == wanted)).await;
        matches!(r, Ok(Ok(_)))
    }

    pub(super) async fn resume(&self) -> Result<bool> {
        let r = self.call(NETWORK_INIT, &[0x03, 0x00]).await?;
        match (self.wide(), Bytes(&r).uint(self.wide())) {
            (_, Some(0)) => {}
            // « Pas de réseau ».
            (1, Some(0x93)) | (4, Some(0x17)) => return Ok(false),
            (_, e) => bail!("reprise du réseau refusée par la clé (code {:#x})", e.unwrap_or(0xFF)),
        }
        if !self.wait(Net::Up, Duration::from_secs(15)).await {
            bail!("le réseau Zigbee ne démarre pas");
        }
        self.running().await?;
        Ok(true)
    }

    /// Le réseau tourne : routes vers les appareils éloignés.
    async fn running(&self) -> Result<()> {
        self.checked(SET_CONCENTRATOR, &[1, 0xF9, 0xFF, 10, 0, 60, 0, 3, 1, 0], "routes").await?;
        let _ = self.call(SOURCE_ROUTE_MODE, &[2]).await;
        Ok(())
    }

    pub(super) async fn form(&self, n: &NewNetwork) -> Result<()> {
        // Un réseau précédent est quitté ; sans réseau, la clé refuse et c'est très bien.
        if self.checked(LEAVE_NETWORK, if self.version() >= 14 { &[0] } else { &[] }, "départ").await.is_ok() {
            self.wait(Net::Down, Duration::from_secs(10)).await;
        }
        let mut b = 0x0B84u16.to_le_bytes().to_vec();
        b.extend_from_slice(&n.link_root);
        b.extend_from_slice(&n.key);
        b.push(0);
        b.extend_from_slice(&[0; 8]);
        self.checked(SET_SECURITY, &b, "sécurité du réseau").await?;
        // Clé de contact commune, et personne ne peut faire quitter le réseau à un autre.
        let _ = self.call(SET_VALUE, &[0x0A, 2, 0x10, 0x01]).await;
        let _ = self.call(CLEAR_KEY_TABLE, &[]).await;
        let mut b = n.ext_pan.to_vec();
        b.extend_from_slice(&n.pan.to_le_bytes());
        b.extend_from_slice(&[8, n.channel, 0, 0, 0, 0]);
        b.extend_from_slice(&(1u32 << n.channel).to_le_bytes());
        self.checked(FORM_NETWORK, &b, "création du réseau").await?;
        if !self.wait(Net::Up, Duration::from_secs(20)).await {
            bail!("la clé n'a pas réussi à créer le réseau");
        }
        self.running().await
    }

    pub(super) async fn info(&self) -> Result<StickInfo> {
        let eui = self.call(GET_EUI64, &[]).await?;
        let p = self.checked(GET_NETWORK_PARAMETERS, &[], "état du réseau").await?;
        let mut b = Bytes(&p);
        let read = (|| {
            b.u8()?;
            let ext_pan = b.u64()?;
            let pan = b.u16()?;
            b.u8()?;
            Some((ext_pan, pan, b.u8()?))
        })();
        let (ext_pan, pan, channel) = read.ok_or_else(|| anyhow!("état du réseau illisible"))?;
        let v = *self.stack.lock().unwrap();
        Ok(StickInfo {
            ieee: Bytes(&eui).u64().ok_or_else(|| anyhow!("adresse de la clé illisible"))?,
            channel,
            pan,
            ext_pan,
            family: "Silicon Labs",
            firmware: format!("EmberZNet {}.{}.{} (EZSP {})", v >> 12, (v >> 8) & 15, (v >> 4) & 15, self.version()),
        })
    }

    pub(super) async fn permit(&self, secs: u8) -> Result<()> {
        self.policies(secs > 0).await?;
        if secs > 0 {
            let mut b = vec![0xFF; 8];
            b.extend_from_slice(&WELL_KNOWN_KEY);
            let r = match self.version() {
                // Cette réponse-là tient toujours sur quatre octets.
                v if v >= 13 => {
                    if v == 13 {
                        b.push(0);
                    }
                    Bytes(&self.call(IMPORT_TRANSIENT_KEY, &b).await?).u32()
                }
                _ => Bytes(&self.call(ADD_TRANSIENT_KEY, &b).await?).u8().map(u32::from),
            };
            if r != Some(0) {
                bail!("la clé refuse d'ouvrir le réseau (code {:#x})", r.unwrap_or(0xFF));
            }
        }
        self.checked(PERMIT_JOINING, &[secs], "ouverture du réseau").await?;
        // Les relais aussi laissent entrer.
        let seq = self.seq.load(Ordering::Relaxed);
        self.broadcast(0x0036, &[seq, secs, 1]).await
    }

    async fn broadcast(&self, cluster: u16, data: &[u8]) -> Result<()> {
        let aps = aps_frame(0, cluster, 0, 0, 0x0100);
        let mut b = Vec::new();
        if self.version() >= 14 {
            b.extend_from_slice(&[0xFF, 0xFF]);
            b.extend_from_slice(&ROUTERS.to_le_bytes());
            b.push(0);
            b.extend_from_slice(&aps);
            b.extend_from_slice(&[12, 0, 0]);
        } else {
            b.extend_from_slice(&ROUTERS.to_le_bytes());
            b.extend_from_slice(&aps);
            b.extend_from_slice(&[12, 0]);
        }
        b.push(data.len() as u8);
        b.extend_from_slice(data);
        self.checked(SEND_BROADCAST, &b, "diffusion").await.map(drop)
    }

    pub(super) async fn send(&self, f: &Frame) -> Result<()> {
        // 0 est réservé aux diffusions, dont on n'attend pas de nouvelles.
        let tag = loop {
            let t = self.tag.fetch_add(1, Ordering::Relaxed);
            if t != 0 {
                break t;
            }
        };
        let mut b = vec![0u8];
        b.extend_from_slice(&f.nwk.to_le_bytes());
        b.extend_from_slice(&aps_frame(f.profile, f.cluster, f.src, f.dst, APS_OPTIONS));
        b.push(tag);
        if self.version() >= 14 {
            b.push(0);
        }
        b.push(u8::try_from(f.data.len()).context("message trop long")?);
        b.extend_from_slice(&f.data);
        let (tx, rx) = oneshot::channel();
        self.sent.lock().unwrap().insert(tag, tx);
        if let Err(e) = self.checked(SEND_UNICAST, &b, "envoi").await {
            self.sent.lock().unwrap().remove(&tag);
            return Err(e);
        }
        match tokio::time::timeout(DELIVERED_WITHIN, rx).await {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => bail!("l'appareil ne répond pas"),
            _ => {
                self.sent.lock().unwrap().remove(&tag);
                bail!("l'appareil ne répond pas")
            }
        }
    }
}

/// Adresse d'un message : profil, fonction, points d'accès, options, groupe, numéro.
fn aps_frame(profile: u16, cluster: u16, src: u8, dst: u8, options: u16) -> Vec<u8> {
    let mut b = profile.to_le_bytes().to_vec();
    b.extend_from_slice(&cluster.to_le_bytes());
    b.extend_from_slice(&[src, dst]);
    b.extend_from_slice(&options.to_le_bytes());
    b.extend_from_slice(&[0, 0, 0]);
    b
}

/// En-tête d'une réponse : (numéro, événement spontané, commande, suite).
fn header(m: &[u8], long: bool) -> Option<(u8, bool, u16, &[u8])> {
    let (seq, control) = (*m.first()?, *m.get(1)?);
    // Réponse à `version` en en-tête court : trois octets, commande 0.
    if !long {
        return Some((seq, false, u16::from(*m.get(2)?), m.get(3..)?));
    }
    Some((seq, control & 0x18 != 0, u16::from_le_bytes([*m.get(3)?, *m.get(4)?]), m.get(5..)?))
}

fn message_sent(body: &[u8], version: u8) -> Option<(u8, bool)> {
    let mut b = Bytes(body);
    if version >= 14 {
        let status = b.u32()?;
        b.take(3 + 11)?;
        return Some((b.u16()? as u8, status == 0));
    }
    b.take(3 + 11)?;
    Some((b.u8()?, b.u8()? == 0))
}

fn incoming(body: &[u8], version: u8) -> Option<Frame> {
    let mut b = Bytes(body);
    b.u8()?;
    let (profile, cluster, src, dst) = (b.u16()?, b.u16()?, b.u8()?, b.u8()?);
    b.take(5)?;
    let (nwk, lqi) = if version >= 14 {
        let nwk = b.u16()?;
        b.take(8 + 2)?;
        let lqi = b.u8()?;
        b.take(1 + 4)?;
        (nwk, lqi)
    } else {
        let lqi = b.u8()?;
        b.u8()?;
        let nwk = b.u16()?;
        b.take(2)?;
        (nwk, lqi)
    };
    let n = b.u8()? as usize;
    Some(Frame { nwk, profile, cluster, src, dst, lqi, data: b.take(n)?.to_vec() })
}
