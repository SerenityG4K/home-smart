//! Clés Texas Instruments : protocole ZNP de Z-Stack 3 (documents « Z-Stack Monitor and Test API »).
//! Trame : FE, longueur, deux octets de commande, données, contrôle (XOR).

use super::stick::{Bytes, Frame, NewNetwork, StickEvent, StickInfo, HOME, OUR_ENDPOINT, ROUTERS};
use crate::native::port::Port;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

const START: u8 = 0xFE;

// Sous-systèmes : demande avec réponse (0x2_), réponse (0x6_), nouvelle spontanée (0x4_).
const SYS: u8 = 0x01;
const AF: u8 = 0x04;
const ZDO: u8 = 0x05;
const UTIL: u8 = 0x07;
const APP: u8 = 0x0F;
const ASK: u8 = 0x20;
const TELL: u8 = 0x40;
const ANSWER: u8 = 0x60;

// Mémoire de la clé.
const NV_STARTUP: u16 = 0x0003;
const NV_NIB: u16 = 0x0021;
const NV_EXT_PAN: u16 = 0x002D;
const NV_APS_EXT_PAN: u16 = 0x0047;
const NV_CONFIGURED: u16 = 0x0060;
const NV_KEY: u16 = 0x0062;
const NV_KEY_SHARED: u16 = 0x0063;
const NV_PAN: u16 = 0x0083;
const NV_CHANNELS: u16 = 0x0084;
const NV_ROLE: u16 = 0x0087;
const NV_DIRECT: u16 = 0x008F;

const DELIVERED_WITHIN: Duration = Duration::from_secs(12);
/// « Coordinateur lancé ».
const COORDINATOR: u8 = 9;

/// Une trame : (sous-système et genre, commande, données).
pub type Message = (u8, u8, Vec<u8>);

pub fn frame(a: u8, b: u8, data: &[u8]) -> Vec<u8> {
    let mut m = vec![START, data.len() as u8, a, b];
    m.extend_from_slice(data);
    m.push(m[1..].iter().fold(0, |x, b| x ^ b));
    m
}

pub fn ping() -> Vec<u8> {
    frame(ASK | SYS, 0x01, &[])
}

pub fn is_pong(m: &Message) -> bool {
    (m.0, m.1) == (ANSWER | SYS, 0x01)
}

/// Découpe le flux en trames valides.
#[derive(Default)]
pub struct Reader(Vec<u8>);

impl Reader {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Message> {
        self.0.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            match self.0.iter().position(|b| *b == START) {
                Some(0) => {}
                Some(n) => drop(self.0.drain(..n)),
                None => {
                    self.0.clear();
                    return out;
                }
            }
            // Une longueur ou un genre impossible : ce FE n'était pas un début.
            let odd = |b: Option<&u8>, ok: fn(u8) -> bool| b.is_some_and(|b| !ok(*b));
            if odd(self.0.get(1), |len| len <= 250) || odd(self.0.get(2), |a| (1..=3).contains(&(a >> 5)) && a & 0x1F <= 0x15) {
                self.0.drain(..1);
                continue;
            }
            let Some(len) = self.0.get(1).map(|l| *l as usize) else { return out };
            if self.0.len() < len + 5 {
                return out;
            }
            if self.0[1..len + 4].iter().fold(0, |x, b| x ^ b) == self.0[len + 4] {
                out.push((self.0[2], self.0[3], self.0[4..len + 4].to_vec()));
                self.0.drain(..len + 5);
            } else {
                self.0.drain(..1);
            }
        }
    }
}

/// Une question ZDO en cours : son numéro, à remettre dans la réponse.
type Asked = Arc<Mutex<HashMap<(u16, u16), u8>>>;
type Sent = Arc<Mutex<HashMap<u8, oneshot::Sender<bool>>>>;

pub struct Znp {
    out: mpsc::UnboundedSender<Vec<u8>>,
    answers: tokio::sync::Mutex<mpsc::UnboundedReceiver<Message>>,
    tag: AtomicU8,
    sent: Sent,
    asked: Asked,
    state: tokio::sync::watch::Receiver<u8>,
    resets: tokio::sync::watch::Receiver<u32>,
    firmware: Mutex<String>,
}

impl Znp {
    pub(super) async fn start(mut port: Box<dyn Port>, events: mpsc::UnboundedSender<StickEvent>) -> Result<Znp> {
        let (out, mut to_send) = mpsc::unbounded_channel::<Vec<u8>>();
        let (answer, answers) = mpsc::unbounded_channel();
        let (state_tx, state) = tokio::sync::watch::channel(0u8);
        let (resets_tx, resets) = tokio::sync::watch::channel(0u32);
        let (sent, asked): (Sent, Asked) = Default::default();
        let (waiting, questions) = (sent.clone(), asked.clone());
        tokio::spawn(async move {
            let mut reader = Reader::default();
            let mut buf = [0u8; 512];
            let why = loop {
                tokio::select! {
                    n = port.read(&mut buf) => {
                        let n = match n {
                            Ok(0) => break "la clé a été débranchée".to_string(),
                            Ok(n) => n,
                            Err(e) => break e.to_string(),
                        };
                        for m in reader.push(&buf[..n]) {
                            if m.0 & 0xE0 == ANSWER {
                                let _ = answer.send(m);
                                continue;
                            }
                            match (m.0, m.1) {
                                (0x41, 0x80) => resets_tx.send_modify(|n| *n += 1),
                                (0x45, 0xC0) => {
                                    let _ = state_tx.send(m.2.first().copied().unwrap_or(0));
                                }
                                (0x44, 0x80) => {
                                    if let [status, _, tag, ..] = m.2[..] {
                                        if let Some(tx) = waiting.lock().unwrap().remove(&tag) {
                                            let _ = tx.send(status == 0);
                                        }
                                    }
                                }
                                _ => {
                                    if let Some(e) = event(&m, &questions) {
                                        let _ = events.send(e);
                                    }
                                }
                            }
                        }
                    }
                    m = to_send.recv() => {
                        let Some(m) = m else { return };
                        if let Err(e) = port.write_all(&m).await {
                            break e.to_string();
                        }
                    }
                }
            };
            let _ = events.send(StickEvent::Lost(why));
        });
        let s = Znp { out, answers: tokio::sync::Mutex::new(answers), tag: AtomicU8::new(0), sent, asked, state, resets, firmware: Mutex::default() };
        let v = s.call(SYS, 0x02, &[]).await.context("version de la clé")?;
        let [_, product, major, minor, patch, ref rest @ ..] = v[..] else { bail!("version de la clé illisible") };
        // 0 : Z-Stack 1.2 (CC2530, CC2531), des clés de 2010 que Texas Instruments ne suit plus.
        if product == 0 {
            bail!("cette clé (Z-Stack 1.2, CC2531) est trop ancienne : il faut une clé CC2652 ou CC1352, ou une clé Silicon Labs");
        }
        let revision = Bytes(rest).u32().map(|r| format!(" ({r})")).unwrap_or_default();
        *s.firmware.lock().unwrap() = format!("Z-Stack {major}.{minor}.{patch}{revision}");
        Ok(s)
    }

    async fn call(&self, system: u8, cmd: u8, data: &[u8]) -> Result<Vec<u8>> {
        let mut answers = self.answers.lock().await;
        while answers.try_recv().is_ok() {}
        self.out.send(frame(ASK | system, cmd, data)).map_err(|_| anyhow!("la clé Zigbee ne répond plus"))?;
        tokio::time::timeout(Duration::from_secs(8), async {
            while let Some((a, b, body)) = answers.recv().await {
                if (a, b) == (ANSWER | system, cmd) {
                    return Ok(body);
                }
                if a == ANSWER {
                    bail!("commande {system:#x}/{cmd:#04x} inconnue de la clé");
                }
            }
            bail!("la clé Zigbee ne répond plus")
        })
        .await
        .context("la clé Zigbee ne répond pas à temps")?
    }

    async fn checked(&self, system: u8, cmd: u8, data: &[u8], what: &str) -> Result<()> {
        match self.call(system, cmd, data).await?.first() {
            Some(0) => Ok(()),
            Some(e) => bail!("{what} : refusé par la clé (code {e:#04x})"),
            None => bail!("{what} : réponse illisible"),
        }
    }

    async fn nv_read(&self, id: u16) -> Result<Vec<u8>> {
        let [lo, hi] = id.to_le_bytes();
        let r = self.call(SYS, 0x08, &[lo, hi, 0]).await?;
        Ok(if r.first() == Some(&0) { r.get(2..).unwrap_or_default().to_vec() } else { Vec::new() })
    }

    async fn nv_write(&self, id: u16, value: &[u8]) -> Result<()> {
        let [lo, hi] = id.to_le_bytes();
        let n = value.len() as u8;
        // Crée la case si elle manque (0 : elle existait, 9 : créée), puis écrit.
        let mut b = vec![lo, hi, n, 0, n];
        b.extend_from_slice(value);
        let r = self.call(SYS, 0x07, &b).await?;
        if !matches!(r.first(), Some(0 | 9)) {
            bail!("mémoire de la clé : écriture refusée");
        }
        let mut b = vec![lo, hi, 0, n];
        b.extend_from_slice(value);
        self.checked(SYS, 0x09, &b, "mémoire de la clé").await
    }

    async fn reset(&self) -> Result<()> {
        let mut rx = self.resets.clone();
        rx.mark_unchanged();
        self.out.send(frame(TELL | SYS, 0x00, &[1])).map_err(|_| anyhow!("la clé Zigbee ne répond plus"))?;
        tokio::time::timeout(Duration::from_secs(30), rx.changed()).await.context("la clé ne redémarre pas")?.context("la clé ne redémarre pas")
    }

    async fn wait_coordinator(&self, within: Duration) -> Result<()> {
        let mut rx = self.state.clone();
        let up = matches!(tokio::time::timeout(within, rx.wait_for(|s| *s == COORDINATOR)).await, Ok(Ok(_)));
        if up { Ok(()) } else { Err(anyhow!("le réseau Zigbee ne démarre pas")) }
    }

    pub(super) async fn resume(&self) -> Result<bool> {
        if self.nv_read(NV_CONFIGURED).await?.first() != Some(&0x55) || self.nv_read(NV_NIB).await?.is_empty() {
            return Ok(false);
        }
        let d = self.call(UTIL, 0x00, &[]).await?;
        if d.get(12) != Some(&COORDINATOR) {
            // 0 et 1 veulent dire « réseau repris » et « réseau nouveau ».
            self.call(ZDO, 0x40, &[100, 0]).await?;
            self.wait_coordinator(Duration::from_secs(60)).await?;
        }
        self.listen().await?;
        Ok(true)
    }

    /// Déclare notre point d'accès. Une clé qui n'a pas redémarré le connaît déjà.
    async fn listen(&self) -> Result<()> {
        let inputs = [0x0000u16, 0x0003, 0x0006, 0x000A, 0x0019, 0x0500, 0x0501];
        let outputs = [0x0000u16, 0x0003, 0x0006, 0x0008, 0x0101, 0x0102, 0x0201, 0x0202, 0x0300, 0x0402, 0x0405, 0x0406, 0x0500, 0x0502, 0x0702, 0x0B04];
        let mut b = vec![OUR_ENDPOINT, HOME as u8, (HOME >> 8) as u8, 0x05, 0x00, 0, 0, inputs.len() as u8];
        b.extend(inputs.iter().flat_map(|c| c.to_le_bytes()));
        b.push(outputs.len() as u8);
        b.extend(outputs.iter().flat_map(|c| c.to_le_bytes()));
        match self.call(AF, 0x00, &b).await?.first() {
            Some(0 | 0xB8) => Ok(()),
            e => bail!("point d'accès refusé par la clé (code {:#04x})", e.copied().unwrap_or(0xFF)),
        }
    }

    pub(super) async fn form(&self, n: &NewNetwork) -> Result<()> {
        // Efface l'ancien réseau.
        self.nv_write(NV_STARTUP, &[3]).await?;
        self.reset().await?;
        self.nv_write(NV_STARTUP, &[0]).await?;
        let mut ext = n.ext_pan;
        ext.reverse();
        let channels = (1u32 << n.channel).to_le_bytes();
        for (id, value) in [
            (NV_ROLE, &[0u8][..]),
            (NV_DIRECT, &[1]),
            (NV_CHANNELS, &channels),
            (NV_PAN, &n.pan.to_le_bytes()),
            (NV_EXT_PAN, &ext),
            (NV_APS_EXT_PAN, &ext),
            (NV_KEY_SHARED, &[0]),
            (NV_KEY, &n.key),
        ] {
            self.nv_write(id, value).await?;
        }
        let mut b = vec![1];
        b.extend_from_slice(&channels);
        self.checked(APP, 0x08, &b, "canal").await?;
        self.checked(APP, 0x08, &[0, 0, 0, 0, 0], "canal").await?;
        self.checked(APP, 0x05, &[0x04], "création du réseau").await?;
        self.wait_coordinator(Duration::from_secs(100)).await?;
        // La clé range son réseau en mémoire peu après l'avoir lancé.
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 1500 })).await;
            if !self.nv_read(NV_NIB).await?.is_empty() {
                self.nv_write(NV_CONFIGURED, &[0x55]).await?;
                return self.listen().await;
            }
        }
        bail!("la clé n'a pas gardé son nouveau réseau")
    }

    pub(super) async fn info(&self) -> Result<StickInfo> {
        let d = self.call(UTIL, 0x00, &[]).await?;
        let n = self.call(ZDO, 0x50, &[]).await?;
        let mut b = Bytes(&n);
        let read = (|| {
            b.take(3)?;
            let pan = b.u16()?;
            b.take(2)?;
            let ext_pan = b.u64()?;
            b.take(8)?;
            Some((pan, ext_pan, b.u8()?))
        })();
        let (pan, ext_pan, channel) = read.ok_or_else(|| anyhow!("état du réseau illisible"))?;
        Ok(StickInfo {
            ieee: d.get(1..9).and_then(|b| Bytes(b).u64()).ok_or_else(|| anyhow!("adresse de la clé illisible"))?,
            channel,
            pan,
            ext_pan,
            family: "Texas Instruments",
            firmware: self.firmware.lock().unwrap().clone(),
        })
    }

    pub(super) async fn permit(&self, secs: u8) -> Result<()> {
        // En diffusion : la clé elle-même et tous les relais.
        let [lo, hi] = ROUTERS.to_le_bytes();
        self.checked(ZDO, 0x36, &[0x0F, lo, hi, secs, 1], "ouverture du réseau").await
    }

    pub(super) async fn send(&self, f: &Frame) -> Result<()> {
        if f.profile == 0 {
            // Questions de service : une commande chacune, du même numéro que dans la norme.
            let (seq, body) = f.data.split_first().ok_or_else(|| anyhow!("message vide"))?;
            self.asked.lock().unwrap().insert((f.nwk, f.cluster | 0x8000), *seq);
            let mut b = if f.cluster == 0x0001 { Vec::new() } else { f.nwk.to_le_bytes().to_vec() };
            b.extend_from_slice(body);
            return self.checked(ZDO, f.cluster as u8, &b, "envoi").await;
        }
        let tag = self.tag.fetch_add(1, Ordering::Relaxed);
        let mut b = f.nwk.to_le_bytes().to_vec();
        b.extend_from_slice(&[f.dst, f.src]);
        b.extend_from_slice(&f.cluster.to_le_bytes());
        // Confirmation demandée, route cherchée s'il le faut.
        b.extend_from_slice(&[tag, 0x30, 30, u8::try_from(f.data.len()).context("message trop long")?]);
        b.extend_from_slice(&f.data);
        let (tx, rx) = oneshot::channel();
        self.sent.lock().unwrap().insert(tag, tx);
        let r = self.checked(AF, 0x01, &b, "envoi").await;
        let ok = match r {
            Ok(()) => matches!(tokio::time::timeout(DELIVERED_WITHIN, rx).await, Ok(Ok(true))),
            Err(e) => {
                self.sent.lock().unwrap().remove(&tag);
                return Err(e);
            }
        };
        self.sent.lock().unwrap().remove(&tag);
        if ok { Ok(()) } else { Err(anyhow!("l'appareil ne répond pas")) }
    }
}

/// Une nouvelle de la clé, dans la forme commune.
fn event(m: &Message, asked: &Asked) -> Option<StickEvent> {
    let mut b = Bytes(&m.2);
    match (m.0, m.1) {
        // Message d'un appareil.
        (0x44, 0x81) => {
            b.u16()?;
            let (cluster, nwk, src, dst) = (b.u16()?, b.u16()?, b.u8()?, b.u8()?);
            b.u8()?;
            let lqi = b.u8()?;
            b.take(1 + 4 + 1)?;
            let n = b.u8()? as usize;
            Some(StickEvent::Frame(Frame { nwk, profile: HOME, cluster, src, dst, lqi, data: b.take(n)?.to_vec() }))
        }
        (0x45, 0xCA) => Some(StickEvent::Joined { nwk: b.u16()?, ieee: b.u64()? }),
        (0x45, 0xC9) => {
            b.u16()?;
            let ieee = b.u64()?;
            b.take(2)?;
            // Il part pour revenir aussitôt : rien à dire.
            (b.u8() != Some(1)).then_some(StickEvent::Left { ieee })
        }
        // Un appareil s'annonce : même contenu que dans la norme, après l'adresse de l'émetteur.
        (0x45, 0xC1) => {
            let nwk = b.u16()?;
            let mut data = vec![0];
            data.extend_from_slice(b.0);
            Some(StickEvent::Frame(Frame { nwk, cluster: 0x0013, data, ..Default::default() }))
        }
        // Réponse à une question de service.
        (0x45, c @ 0x80..=0xB8) => {
            let cluster = 0x8000 | u16::from(c & 0x7F);
            let nwk = if c == 0x81 { Bytes(m.2.get(9..)?).u16()? } else { b.u16()? };
            let mut data = vec![asked.lock().unwrap().remove(&(nwk, cluster)).unwrap_or(0)];
            data.extend_from_slice(b.0);
            Some(StickEvent::Frame(Frame { nwk, cluster, data, ..Default::default() }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_noise_and_cuts() {
        // « Es-tu là ? » : exemple de la documentation de Texas Instruments.
        assert_eq!(ping(), [0xFE, 0x00, 0x21, 0x01, 0x20]);
        let good = frame(0x61, 0x01, &[0x59, 0xFE]);
        let mut all = vec![0x00, 0xFE, 0xFF];
        all.extend_from_slice(&good);
        let mut bad = good.clone();
        bad[4] ^= 1;
        all.extend(bad);
        all.extend_from_slice(&good);
        let mut r = Reader::default();
        let got: Vec<_> = all.chunks(2).flat_map(|c| r.push(c)).collect();
        assert_eq!(got.iter().filter(|m| is_pong(m)).count(), 2, "{got:?}");
    }

    #[test]
    fn damaged_frames_never_stop_the_server() {
        let heard = [0, 0, 6, 0, 0x34, 0x12, 1, 1, 0, 200, 0, 1, 2, 3, 4, 9, 3, 0x18, 7, 1];
        let asked = Asked::default();
        crate::noise::damaged(&[&heard, &frame(0x44, 0x81, &heard), &ping()], |m| {
            let mut r = Reader::default();
            let (a, b) = m.split_at(m.len() / 2);
            r.push(a);
            r.push(b);
            for (a, b) in [(0x44, 0x81), (0x45, 0xCA), (0x45, 0xC9), (0x45, 0xC1), (0x45, 0x81), (0x45, 0x84)] {
                event(&(a, b, m.to_vec()), &asked);
            }
        });
    }
}
