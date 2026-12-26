//! La clé radio Zigbee, quel que soit son fabricant. Deux familles couvrent presque toutes les clés
//! vendues : Silicon Labs (EZSP : SkyConnect, Sonoff ZBDongle-E, SLZB-07…) et Texas Instruments
//! (ZNP : Sonoff ZBDongle-P, SLZB-06, zzh…). La famille est reconnue toute seule à l'ouverture.

use super::ezsp::Ezsp;
use super::znp::Znp;
use super::{ash, znp};
use crate::native::port::{self, Line, Port};
use anyhow::{anyhow, Result};
use rand::RngCore;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Appareils et groupes à qui parler en diffusion : les relais (secteur).
pub const ROUTERS: u16 = 0xFFFC;
/// Notre point d'accès sur le réseau.
pub const OUR_ENDPOINT: u8 = 1;
/// Profil des appareils de la maison.
pub const HOME: u16 = 0x0104;

/// Clé de premier contact commune à tous les appareils Zigbee 3.0 (publique, dans la norme) : elle
/// ne sert qu'à remettre la clé du réseau pendant l'ajout.
pub const WELL_KNOWN_KEY: [u8; 16] = *b"ZigBeeAlliance09";

/// Un message reçu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub nwk: u16,
    pub profile: u16,
    pub cluster: u16,
    pub src: u8,
    pub dst: u8,
    pub lqi: u8,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub enum StickEvent {
    Joined { nwk: u16, ieee: u64 },
    Left { ieee: u64 },
    Frame(Frame),
    /// La clé ne répond plus : pourquoi.
    Lost(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StickInfo {
    pub ieee: u64,
    pub channel: u8,
    pub pan: u16,
    pub ext_pan: u64,
    pub family: &'static str,
    pub firmware: String,
}

/// Un réseau à créer.
#[derive(Clone)]
pub struct NewNetwork {
    pub channel: u8,
    pub pan: u16,
    pub ext_pan: [u8; 8],
    pub key: [u8; 16],
    /// Racine des clés remises à chaque appareil (clés Silicon Labs).
    pub link_root: [u8; 16],
}

impl NewNetwork {
    /// Tout au hasard, sur un canal peu gêné par le Wi-Fi.
    pub fn random() -> Self {
        let mut rng = rand::rngs::OsRng;
        let mut n = NewNetwork { channel: 0, pan: 0, ext_pan: [0; 8], key: [0; 16], link_root: [0; 16] };
        rng.fill_bytes(&mut n.ext_pan);
        rng.fill_bytes(&mut n.key);
        rng.fill_bytes(&mut n.link_root);
        n.channel = [15, 20, 25][rng.next_u32() as usize % 3];
        n.pan = 1 + (rng.next_u32() % 0xFFF0) as u16;
        n
    }
}

pub enum Stick {
    Ezsp(Ezsp),
    Znp(Znp),
}

/// Famille reconnue à l'ouverture.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Family {
    Ezsp,
    Znp,
}

impl Stick {
    /// Ouvre la clé, reconnaît sa famille et la configure. Son réseau n'est pas encore lancé.
    pub async fn open(path: &str, events: mpsc::UnboundedSender<StickEvent>) -> Result<Stick> {
        let slow = Line { baud: 115_200, raised: false };
        let lines = [slow, Line { raised: true, ..slow }, Line { baud: 460_800, raised: true }];
        for line in if port::is_network(path) { &lines[..1] } else { &lines[..] } {
            let port = port::open(path, *line).await?;
            if let Some((port, family)) = recognise(port).await? {
                return Stick::start(port, family, events).await;
            }
        }
        Err(anyhow!("rien ne répond comme une clé Zigbee sur {path} (familles reconnues : Silicon Labs et Texas Instruments)"))
    }

    /// Comme `open`, sur un flux déjà ouvert.
    pub async fn attach(port: Box<dyn Port>, events: mpsc::UnboundedSender<StickEvent>) -> Result<Stick> {
        let (port, family) = recognise(port).await?.ok_or_else(|| anyhow!("rien ne répond comme une clé Zigbee"))?;
        Stick::start(port, family, events).await
    }

    async fn start(port: Box<dyn Port>, family: Family, events: mpsc::UnboundedSender<StickEvent>) -> Result<Stick> {
        Ok(match family {
            Family::Ezsp => Stick::Ezsp(Ezsp::start(port, events).await?),
            Family::Znp => Stick::Znp(Znp::start(port, events).await?),
        })
    }

    /// Reprend le réseau gardé par la clé ; `false` : elle n'en a pas.
    pub async fn resume(&self) -> Result<bool> {
        match self {
            Stick::Ezsp(s) => s.resume().await,
            Stick::Znp(s) => s.resume().await,
        }
    }

    /// Crée un réseau, à la place de celui qu'elle gardait.
    pub async fn form(&self, n: &NewNetwork) -> Result<()> {
        match self {
            Stick::Ezsp(s) => s.form(n).await,
            Stick::Znp(s) => s.form(n).await,
        }
    }

    pub async fn info(&self) -> Result<StickInfo> {
        match self {
            Stick::Ezsp(s) => s.info().await,
            Stick::Znp(s) => s.info().await,
        }
    }

    /// Laisse entrer des appareils pendant `secs` secondes (254 au plus) ; 0 : ferme.
    pub async fn permit(&self, secs: u8) -> Result<()> {
        match self {
            Stick::Ezsp(s) => s.permit(secs).await,
            Stick::Znp(s) => s.permit(secs).await,
        }
    }

    /// Envoie un message et attend que l'appareil l'ait reçu.
    pub async fn send(&self, f: &Frame) -> Result<()> {
        match self {
            Stick::Ezsp(s) => s.send(f).await,
            Stick::Znp(s) => s.send(f).await,
        }
    }
}

/// Reconnaît la famille de la clé. Le « redémarre » d'ASH laisse les clés Texas Instruments
/// indifférentes, et leur « es-tu là » est du bruit pour les autres.
async fn recognise(mut port: Box<dyn Port>) -> Result<Option<(Box<dyn Port>, Family)>> {
    // Le temps qu'une clé qui redémarre à l'ouverture soit prête.
    tokio::time::sleep(Duration::from_millis(if cfg!(test) { 1 } else { 300 })).await;
    let mut buf = [0u8; 256];
    for _ in 0..2 {
        port.write_all(&znp::ping()).await?;
        port.flush().await?;
        let mut seen = znp::Reader::default();
        while let Ok(n) = tokio::time::timeout(Duration::from_millis(400), port.read(&mut buf)).await {
            let n = n?;
            if n == 0 {
                return Ok(None);
            }
            if seen.push(&buf[..n]).iter().any(znp::is_pong) {
                return Ok(Some((port, Family::Znp)));
            }
        }
        port.write_all(&ash::reset()).await?;
        port.flush().await?;
        let mut seen = ash::Reader::default();
        while let Ok(n) = tokio::time::timeout(Duration::from_millis(2500), port.read(&mut buf)).await {
            let n = n?;
            if n == 0 {
                return Ok(None);
            }
            if seen.push(&buf[..n]).iter().any(|(c, _)| ash::is_reset_ack(*c)) {
                return Ok(Some((port, Family::Ezsp)));
            }
        }
    }
    Ok(None)
}

/// Lecture d'une suite d'octets, petit boutiste ; chaque lecture échoue proprement à la fin.
pub struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }

    /// Entier non signé sur `n` octets (8 au plus).
    pub fn uint(&mut self, n: usize) -> Option<u64> {
        Some(self.take(n)?.iter().rev().fold(0, |v, b| (v << 8) | u64::from(*b)))
    }

    pub fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        Some(self.uint(2)? as u16)
    }

    pub fn u32(&mut self) -> Option<u32> {
        Some(self.uint(4)? as u32)
    }

    pub fn u64(&mut self) -> Option<u64> {
        self.uint(8)
    }
}
