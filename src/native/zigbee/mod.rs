//! Zigbee sans autre logiciel : HomeSmart est le coordinateur du réseau, à travers une clé USB (ou un
//! pont réseau) Silicon Labs ou Texas Instruments.
//!
//! - `stick` (`ash` + `ezsp`, ou `znp`) : la clé ;
//! - `zcl` : le langage des appareils ; `device` : un appareil, traduit en tuile et en commandes ;
//! - ici : le réseau. Ajout d'un appareil (lecture de ses fonctions, demande de comptes rendus),
//!   commandes, présence.
//!
//! Le réseau (sa clé de chiffrement comprise) est gardé par la clé radio elle-même : HomeSmart le
//! reprend tel quel, même créé par un autre logiciel, et n'en refait un que si on le demande.

use super::{info, Ask, News, PairFound, Pairing, Start};
use crate::ha::{HaDevice, HaInfo};
use anyhow::{anyhow, bail, Context, Result};
use device::{Endpoint, Learned, Node, Step, HUE};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use stick::{Bytes, Frame, NewNetwork, Stick, StickEvent, StickInfo, HOME, OUR_ENDPOINT};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio::task::JoinSet;
use zcl::*;

mod ash;
pub mod device;
mod ezsp;
pub mod sim;
pub mod stick;
mod tuya;
mod zcl;
mod znp;

/// Attente d'une réponse. Un appareil sur pile ne relève ses messages que toutes les quelques secondes.
const ANSWER: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 10_000 });
/// Attente de l'accusé d'une commande, une fois celle-ci livrée.
const ACCEPT: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 4_000 });
/// Avant de relire l'état après une commande : la fin des transitions.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1_500 });
/// Un appareil branché muet depuis ce temps est interrogé ; un appareil sur pile est dit absent.
const PING_AFTER: u64 = 600;
const ASLEEP_FOR: u64 = 25 * 3600;
/// Un appareil inconnu qui parle est identifié, au plus une fois par :
const LOOK_AGAIN: Duration = Duration::from_secs(120);

/// Ce que HomeSmart retient, chiffré.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    nodes: Vec<Node>,
}

/// Une réponse attendue : appareil, numéro, message de service ou non.
type Wanted = (u16, u8, bool);

struct Net {
    stick: Stick,
    home: Mutex<StickInfo>,
    /// Réseau repris de la clé, ou créé maintenant.
    resumed: Mutex<bool>,
    news: mpsc::UnboundedSender<News>,
    seq: AtomicU8,
    waits: Mutex<HashMap<Wanted, oneshot::Sender<Vec<u8>>>>,
    nodes: Mutex<BTreeMap<u64, Node>>,
    /// Dernière fiche envoyée, pour ne pas répéter la même.
    shown: Mutex<HashMap<u64, HaDevice>>,
    /// Appareils dont on lit les fonctions, et inconnus déjà cherchés.
    busy: Mutex<HashSet<u64>>,
    looked: Mutex<HashMap<u16, Instant>>,
    pairing: Mutex<Option<(Instant, Pairing)>>,
    resets: Mutex<Vec<(Instant, u64, String, serde_json::Value)>>,
    /// À enregistrer : tout de suite, ou d'ici quelques minutes.
    dirty: Mutex<(bool, bool)>,
    /// La radio ne porte que quelques messages à la fois.
    air: Semaphore,
    tasks: Mutex<JoinSet<()>>,
}

fn now() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

pub async fn run(start: Start) -> Result<()> {
    let (tx, events) = mpsc::unbounded_channel();
    let stick = if start.setup.sim { Stick::attach(Box::new(sim::house()), tx).await? } else { Stick::open(&start.setup.port, tx).await? };
    live(stick, events, start).await
}

/// Le réseau, sur une clé ouverte.
async fn live(stick: Stick, mut events: mpsc::UnboundedReceiver<StickEvent>, start: Start) -> Result<()> {
    let Start { store, news, mut asks, .. } = start;
    let saved: Saved = match store {
        Some(s) => serde_json::from_slice(&s).context("liste des appareils Zigbee illisible")?,
        None => Saved::default(),
    };
    let resumed = stick.resume().await?;
    if !resumed {
        stick.form(&NewNetwork::random()).await?;
    }
    let home = stick.info().await?;
    let mut nodes = BTreeMap::new();
    for mut n in saved.nodes {
        // Un appareil sur pile est présent s'il a parlé récemment ; les autres vont être interrogés.
        n.online = n.awake || now().saturating_sub(n.seen) < ASLEEP_FOR;
        nodes.insert(n.ieee, n);
    }
    let net = Arc::new(Net::new(stick, home, resumed, news, nodes));
    // Personne n'entre tant qu'on ne l'a pas demandé.
    net.stick.permit(0).await?;
    let _ = net.news.send(News::Ready(net.infos()));
    let known: Vec<u64> = net.nodes.lock().unwrap().keys().copied().collect();
    known.iter().for_each(|i| net.show(*i));
    net.spawn(net.clone().wake_up(known));

    let r = net.clone().serve(&mut events, &mut asks).await;
    let mut tasks = std::mem::take(&mut *net.tasks.lock().unwrap());
    tasks.shutdown().await;
    net.save();
    r
}

impl Net {
    fn new(stick: Stick, home: StickInfo, resumed: bool, news: mpsc::UnboundedSender<News>, nodes: BTreeMap<u64, Node>) -> Net {
        Net {
            stick,
            home: Mutex::new(home),
            resumed: Mutex::new(resumed),
            news,
            seq: AtomicU8::new(rand::random()),
            waits: Mutex::default(),
            nodes: Mutex::new(nodes),
            shown: Mutex::default(),
            busy: Mutex::default(),
            looked: Mutex::default(),
            pairing: Mutex::default(),
            resets: Mutex::default(),
            dirty: Mutex::default(),
            air: Semaphore::new(3),
            tasks: Mutex::default(),
        }
    }

    async fn serve(self: Arc<Self>, events: &mut mpsc::UnboundedReceiver<StickEvent>, asks: &mut mpsc::UnboundedReceiver<super::Request>) -> Result<()> {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut seconds = 0u64;
        loop {
            tokio::select! {
                e = events.recv() => match e {
                    Some(StickEvent::Joined { nwk, ieee }) => self.joined(nwk, ieee),
                    Some(StickEvent::Left { ieee }) => self.left(ieee),
                    Some(StickEvent::Frame(f)) => self.hear(f),
                    Some(StickEvent::Lost(why)) => bail!("clé Zigbee perdue : {why}"),
                    None => bail!("clé Zigbee perdue"),
                },
                r = asks.recv() => {
                    let Some(r) = r else { return Ok(()) };
                    let net = self.clone();
                    self.spawn(async move {
                        let _ = r.reply.send(net.answer(r.ask).await);
                    });
                }
                _ = tick.tick() => {
                    seconds += 1;
                    self.tick(seconds);
                }
            }
        }
    }

    fn spawn(&self, f: impl Future<Output = ()> + Send + 'static) {
        let mut t = self.tasks.lock().unwrap();
        while t.try_join_next().is_some() {}
        t.spawn(f);
    }

    // ---- État montré ---------------------------------------------------------------------------

    fn infos(&self) -> Vec<HaInfo> {
        let h = self.home.lock().unwrap();
        vec![
            info("Clé", h.family),
            info("Logiciel de la clé", h.firmware.clone()),
            info("Canal", h.channel.to_string()),
            info("Réseau", format!("{:04X}{}", h.pan, if *self.resumed.lock().unwrap() { "" } else { " (nouveau)" })),
        ]
    }

    /// Envoie la fiche d'un appareil, si elle a changé.
    fn show(&self, ieee: u64) {
        let Some(card) = self.nodes.lock().unwrap().get(&ieee).map(Node::card) else { return };
        if self.shown.lock().unwrap().insert(ieee, card.clone()).as_ref() != Some(&card) {
            let _ = self.news.send(News::Device(Box::new(card)));
        }
    }

    fn log(&self, warning: bool, device: &str, text: impl Into<String>) {
        let _ = self.news.send(News::Log { warning, device: device.into(), text: text.into() });
    }

    fn save(&self) {
        *self.dirty.lock().unwrap() = (false, false);
        let nodes = self.nodes.lock().unwrap().values().cloned().collect();
        if let Ok(b) = serde_json::to_vec(&Saved { nodes }) {
            let _ = self.news.send(News::Store(b));
        }
    }

    fn save_soon(&self, now: bool) {
        let mut d = self.dirty.lock().unwrap();
        *d = (d.0 || now, true);
    }

    fn found(&self, ieee: u64, f: impl FnOnce(&mut PairFound)) {
        let mut p = self.pairing.lock().unwrap();
        let Some((_, p)) = p.as_mut() else { return };
        let id = format!("zb-{ieee:016x}");
        let i = p.found.iter().position(|x| x.device == id).unwrap_or_else(|| {
            p.found.push(PairFound { device: id, name: "Nouvel appareil".into(), ..Default::default() });
            p.found.len() - 1
        });
        f(&mut p.found[i]);
        let _ = self.news.send(News::Pairing(Some(p.clone())));
    }

    fn tick(self: &Arc<Self>, seconds: u64) {
        {
            let mut p = self.pairing.lock().unwrap();
            if let Some((until, p)) = p.as_mut() {
                let left = until.saturating_duration_since(Instant::now()).as_secs() as u32;
                if left != p.left && (left % 5 == 0 || p.left == 0) {
                    p.left = left;
                    let _ = self.news.send(News::Pairing(Some(p.clone())));
                }
            }
        }
        let due: Vec<_> = {
            let mut r = self.resets.lock().unwrap();
            let (due, rest) = std::mem::take(&mut *r).into_iter().partition(|(at, ..)| *at <= Instant::now());
            *r = rest;
            due
        };
        for (_, ieee, key, v) in due {
            if let Some(n) = self.nodes.lock().unwrap().get_mut(&ieee) {
                n.expect(vec![(key, v)]);
            }
            self.show(ieee);
        }
        let dirty = *self.dirty.lock().unwrap();
        if dirty.0 || dirty.1 && seconds % 300 == 0 {
            self.save();
        }
        if seconds % 60 == 0 {
            self.presence();
        }
    }

    /// Interroge les appareils branchés devenus muets ; dit absents ceux sur pile qui se taisent.
    fn presence(self: &Arc<Self>) {
        let mut quiet = Vec::new();
        let mut gone = Vec::new();
        for n in self.nodes.lock().unwrap().values_mut() {
            let silent = now().saturating_sub(n.seen);
            if n.awake && silent > PING_AFTER {
                quiet.push(n.ieee);
            } else if !n.awake && n.online && silent > ASLEEP_FOR {
                n.online = false;
                gone.push(n.ieee);
            }
        }
        gone.into_iter().for_each(|i| self.show(i));
        if !quiet.is_empty() {
            let net = self.clone();
            self.spawn(async move {
                for ieee in quiet {
                    net.ping(ieee).await;
                }
            });
        }
    }

    async fn ping(&self, ieee: u64) {
        let Some((nwk, ep)) = self.nodes.lock().unwrap().get(&ieee).map(|n| (n.nwk, main_endpoint(n))) else { return };
        for _ in 0..2 {
            if self.ask(nwk, ep, BASIC, |s| read(s, &[0])).await.is_ok() {
                return;
            }
        }
        self.absent(ieee);
    }

    fn absent(&self, ieee: u64) {
        if let Some(n) = self.nodes.lock().unwrap().get_mut(&ieee) {
            n.online = false;
        }
        self.show(ieee);
    }

    /// Au démarrage : relit l'état des appareils branchés.
    async fn wake_up(self: Arc<Self>, all: Vec<u64>) {
        for ieee in all {
            let (awake, ready) = self.nodes.lock().unwrap().get(&ieee).map(|n| (n.awake, n.ready)).unwrap_or_default();
            if awake && ready && self.read_state(ieee, false).await.is_err() {
                self.absent(ieee);
            } else if awake && !ready {
                self.clone().interview(ieee).await;
            }
        }
    }

    // ---- Messages ------------------------------------------------------------------------------

    fn next(&self) -> u8 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    async fn exchange(&self, f: Frame, seq: u8, within: Duration) -> Result<Vec<u8>> {
        let wanted = (f.nwk, seq, f.profile == 0);
        let (tx, rx) = oneshot::channel();
        self.waits.lock().unwrap().insert(wanted, tx);
        let r = async {
            {
                let _turn = self.air.acquire().await?;
                self.stick.send(&f).await?;
            }
            tokio::time::timeout(within, rx).await.map_err(|_| anyhow!("l'appareil ne répond pas"))?.map_err(|_| anyhow!("l'appareil ne répond pas"))
        }
        .await;
        self.waits.lock().unwrap().remove(&wanted);
        r
    }

    /// Question de service (norme ZDO) ; rend la réponse après son état.
    async fn service(&self, nwk: u16, cluster: u16, body: &[u8]) -> Result<Vec<u8>> {
        let seq = self.next();
        let data = [&[seq], body].concat();
        let r = self.exchange(Frame { nwk, cluster, data, ..Default::default() }, seq, ANSWER).await?;
        match r.split_first() {
            Some((0, rest)) => Ok(rest.to_vec()),
            Some((e, _)) => bail!("refusé par l'appareil (code {e:#04x})"),
            None => bail!("réponse vide"),
        }
    }

    /// Message à une fonction de l'appareil ; rend sa réponse complète.
    async fn ask(&self, nwk: u16, ep: u8, cluster: u16, make: impl FnOnce(u8) -> Vec<u8>) -> Result<Vec<u8>> {
        let seq = self.next();
        self.exchange(Frame { nwk, profile: HOME, cluster, src: OUR_ENDPOINT, dst: ep, data: make(seq), ..Default::default() }, seq, ANSWER).await
    }

    /// Commande : livrée, et pas refusée. Tous les appareils n'accusent pas réception.
    async fn order(&self, nwk: u16, ep: u8, cluster: u16, make: impl FnOnce(u8) -> Vec<u8>) -> Result<()> {
        let seq = self.next();
        let wanted = (nwk, seq, false);
        let (tx, rx) = oneshot::channel();
        self.waits.lock().unwrap().insert(wanted, tx);
        let r = async {
            {
                let _turn = self.air.acquire().await?;
                self.stick.send(&Frame { nwk, profile: HOME, cluster, src: OUR_ENDPOINT, dst: ep, data: make(seq), ..Default::default() }).await?;
            }
            if let Ok(Ok(r)) = tokio::time::timeout(ACCEPT, rx).await {
                refusal(&r)?;
            }
            Ok(())
        }
        .await;
        self.waits.lock().unwrap().remove(&wanted);
        r
    }

    fn hear(self: &Arc<Self>, f: Frame) {
        // La clé s'entend elle-même.
        if f.nwk == 0 {
            return;
        }
        if f.profile == 0 {
            if f.cluster & 0x8000 != 0 {
                if let Some((seq, rest)) = f.data.split_first() {
                    if let Some(tx) = self.waits.lock().unwrap().remove(&(f.nwk, *seq, true)) {
                        let _ = tx.send(rest.to_vec());
                    }
                }
            } else if f.cluster == 0x0013 {
                let mut b = Bytes(f.data.get(1..).unwrap_or_default());
                if let (Some(nwk), Some(ieee)) = (b.u16(), b.u64()) {
                    self.joined(nwk, ieee);
                }
            }
            return;
        }
        let Some(m) = parse(&f.data) else { return };
        let is_answer = !m.specific && matches!(m.cmd, READ_ANSWER | WRITE_ANSWER | REPORTING_ANSWER | DEFAULT_ANSWER);
        // Prévient celui qui attend cette réponse. En dernier : il lit aussitôt ce qui vient d'être rangé.
        let announce = || {
            if is_answer {
                if let Some(tx) = self.waits.lock().unwrap().remove(&(f.nwk, m.seq, false)) {
                    let _ = tx.send(f.data.clone());
                }
            }
        };
        let known = {
            let mut nodes = self.nodes.lock().unwrap();
            nodes.values_mut().find(|n| n.nwk == f.nwk).map(|n| {
                n.seen = now();
                n.online = true;
                if f.lqi > 0 {
                    n.lqi = f.lqi;
                }
                let learned = n.take(f.src, f.cluster, &m, n.seen);
                (n.ieee, n.ready, n.id(), learned)
            })
        };
        let Some((ieee, ready, id, Learned { changed, pressed, reset })) = known else {
            announce();
            self.look_for(f.nwk);
            return;
        };
        if let Some((key, v, secs)) = reset {
            let mut r = self.resets.lock().unwrap();
            r.retain(|(_, i, k, _)| (*i, k) != (ieee, &key));
            r.push((Instant::now() + Duration::from_secs(secs), ieee, key, v));
        }
        if let Some(text) = pressed {
            self.log(false, &id, text);
        }
        if changed {
            self.save_soon(false);
        }
        self.show(ieee);
        // Il parle, donc il écoute : c'est le moment de finir de le connaître.
        if !ready && !self.busy.lock().unwrap().contains(&ieee) {
            self.spawn(self.clone().interview(ieee));
        }
        announce();
        if !is_answer {
            let answers = answers(&m, f.cluster);
            if !answers.is_empty() {
                let net = self.clone();
                let (nwk, cluster, dst) = (f.nwk, f.cluster, f.src);
                self.spawn(async move {
                    for data in answers {
                        let _ = net.stick.send(&Frame { nwk, profile: HOME, cluster, src: OUR_ENDPOINT, dst, data, ..Default::default() }).await;
                    }
                });
            }
        }
    }

    /// Un inconnu parle sur notre réseau (repris d'un autre logiciel) : qui est-ce ?
    fn look_for(self: &Arc<Self>, nwk: u16) {
        {
            let mut l = self.looked.lock().unwrap();
            if l.get(&nwk).is_some_and(|t| t.elapsed() < LOOK_AGAIN) {
                return;
            }
            l.insert(nwk, Instant::now());
        }
        let net = self.clone();
        self.spawn(async move {
            // Réponse : adresse complète, puis adresse courte.
            let [lo, hi] = nwk.to_le_bytes();
            if let Some(ieee) = net.service(nwk, 0x0001, &[lo, hi, 0, 0]).await.ok().and_then(|r| Bytes(&r).u64()) {
                net.joined(nwk, ieee);
            }
        });
    }

    // ---- Arrivées et départs --------------------------------------------------------------------

    fn joined(self: &Arc<Self>, nwk: u16, ieee: u64) {
        if ieee == 0 || ieee == self.home.lock().unwrap().ieee {
            return;
        }
        let (new, ready, awake) = {
            let mut nodes = self.nodes.lock().unwrap();
            // Une adresse courte ne sert qu'à un appareil.
            nodes.values_mut().filter(|n| n.nwk == nwk && n.ieee != ieee).for_each(|n| n.nwk = 0xFFFE);
            let new = !nodes.contains_key(&ieee);
            let n = nodes.entry(ieee).or_insert_with(|| Node { ieee, ..Default::default() });
            (n.nwk, n.seen, n.online) = (nwk, now(), true);
            (new, n.ready, n.awake)
        };
        self.save_soon(true);
        if new || !ready {
            self.found(ieee, |f| f.step = "Appareil trouvé".into());
            self.spawn(self.clone().interview(ieee));
        } else {
            self.show(ieee);
            if awake {
                // De retour après une coupure : son état a pu changer.
                let net = self.clone();
                self.spawn(async move {
                    tokio::time::sleep(SETTLE).await;
                    let _ = net.read_state(ieee, false).await;
                });
            }
        }
    }

    fn left(&self, ieee: u64) {
        let gone = {
            let mut nodes = self.nodes.lock().unwrap();
            nodes.get_mut(&ieee).map(|n| {
                n.online = false;
                n.id()
            })
        };
        if let Some(id) = gone {
            self.log(true, &id, "A quitté le réseau Zigbee : il faudra le rajouter s'il ne revient pas");
            self.show(ieee);
        }
    }

    /// Lit ce que l'appareil sait faire et lui demande des comptes rendus. Un seul essai à la fois.
    async fn interview(self: Arc<Self>, ieee: u64) {
        if !self.busy.lock().unwrap().insert(ieee) {
            return;
        }
        let r = self.know(ieee).await;
        self.busy.lock().unwrap().remove(&ieee);
        let id = format!("zb-{ieee:016x}");
        match r {
            Ok(()) => {
                let Some((name, what)) = self.nodes.lock().unwrap().get(&ieee).map(|n| {
                    let c = n.card();
                    (c.name, [c.maker, c.model].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "))
                }) else {
                    return;
                };
                self.show(ieee);
                self.save_soon(true);
                self.log(false, &id, if what.is_empty() { "Ajouté au réseau Zigbee".into() } else { format!("Ajouté au réseau Zigbee ({what})") });
                self.found(ieee, |f| (f.name, f.step, f.done, f.failed) = (name, if what.is_empty() { "Prêt".into() } else { format!("Prêt : {what}") }, true, false));
            }
            Err(e) => {
                tracing::debug!("zigbee : lecture de {id} : {e:#}");
                self.show(ieee);
                self.found(ieee, |f| (f.step, f.failed) = ("Il s'est rendormi trop tôt : appuie sur son bouton pour finir".into(), true));
            }
        }
    }

    async fn know(&self, ieee: u64) -> Result<()> {
        let nwk = self.nodes.lock().unwrap().get(&ieee).map(|n| n.nwk).ok_or_else(|| anyhow!("appareil oublié"))?;
        let [lo, hi] = nwk.to_le_bytes();
        let step = |text: &str| self.found(ieee, |f| (f.step, f.failed) = (text.into(), false));
        step("Lecture de ses fonctions");

        let address = [lo, hi];
        let desc = self.insist(|| self.service(nwk, 0x0002, &address)).await?;
        // Après l'adresse : genre, fréquence, puis ce que sait faire sa radio (bit 3 : toujours à l'écoute).
        let awake = desc.get(4).is_some_and(|c| c & 0x08 != 0);
        let list = self.insist(|| self.service(nwk, 0x0005, &address)).await?;
        let ids: Vec<u8> = list.get(3..).unwrap_or_default().to_vec();
        let mut endpoints = Vec::new();
        for ep in ids {
            // 242 : relais « Green Power », sans fonction à montrer.
            if ep == 242 {
                continue;
            }
            let part = [lo, hi, ep];
            let d = self.insist(|| self.service(nwk, 0x0004, &part)).await?;
            if let Some(p) = simple(&d) {
                endpoints.push(p);
            }
        }
        if endpoints.is_empty() {
            bail!("aucune fonction annoncée");
        }

        // Ces attributs, lus ensemble, disent aussi aux produits Tuya qu'ils ont trouvé leur passerelle.
        let first = endpoints.iter().find(|p| p.inputs.contains(&BASIC)).map_or(endpoints[0].id, |p| p.id);
        let mut basic = attributes_of(&self.insist(|| self.ask(nwk, first, BASIC, |s| read(s, &[4, 0, 1, 5, 7, 0xFFFE]))).await?);
        if let Ok(more) = self.ask(nwk, first, BASIC, |s| read(s, &[0x4000, 6])).await {
            basic.extend(attributes_of(&more));
        }
        let text = |attr: u16| basic.iter().find(|(a, _)| *a == attr).and_then(|(_, v)| v.as_str()).unwrap_or_default().trim().to_string();
        {
            let mut nodes = self.nodes.lock().unwrap();
            let n = nodes.get_mut(&ieee).ok_or_else(|| anyhow!("appareil oublié"))?;
            (n.maker, n.model, n.awake, n.endpoints) = (text(4), text(5), awake, endpoints);
            n.version = Some(text(0x4000)).filter(|s| !s.is_empty()).unwrap_or_else(|| text(6));
            // Ce détecteur de fuite Aqara ne dit pas ce qu'il surveille.
            if n.model.starts_with("lumi.sensor_wleak") {
                n.endpoints[0].inputs.push(ZONE);
                n.expect(vec![(device::key(n.endpoints[0].id, ZONE, 1), json!(0x2A))]);
            }
        }
        step("Réglage de ses comptes rendus");
        self.configure(ieee, nwk).await;
        // Son état arrive avec ses comptes rendus si cette lecture échoue.
        let _ = self.read_state(ieee, true).await;

        let mut nodes = self.nodes.lock().unwrap();
        let taken: Vec<String> = nodes.values().filter(|n| n.ieee != ieee).map(|n| n.label.clone()).collect();
        let n = nodes.get_mut(&ieee).ok_or_else(|| anyhow!("appareil oublié"))?;
        n.ready = true;
        if n.label.is_empty() {
            let name = n.plain_name();
            n.label = (1..).map(|i| if i == 1 { name.to_string() } else { format!("{name} {i}") }).find(|l| !taken.contains(l)).unwrap_or_default();
        }
        Ok(())
    }

    /// Trois essais : un message sur cent se perd, et un appareil qui arrive est occupé.
    async fn insist<F: Future<Output = Result<Vec<u8>>>>(&self, f: impl Fn() -> F) -> Result<Vec<u8>> {
        let mut last = anyhow!("l'appareil ne répond pas");
        for _ in 0..3 {
            match f().await {
                Ok(r) => return Ok(r),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Lie l'appareil à HomeSmart et lui demande de dire ses changements. Ce qu'il refuse est laissé.
    async fn configure(&self, ieee: u64, nwk: u16) {
        let Some(n) = self.nodes.lock().unwrap().get(&ieee).cloned() else { return };
        let home = self.home.lock().unwrap().ieee;
        let failed = |what: &str, r: Result<()>| {
            if let Err(e) = r {
                tracing::debug!("zigbee : {} {what} : {e:#}", n.id());
            }
        };
        // Les capteurs Aqara ont leurs propres comptes rendus : y toucher les fait taire.
        if !n.is_lumi() {
            for p in &n.endpoints {
                let mut bound: Vec<u16> = p.inputs.iter().copied().filter(|c| REPORTS.iter().any(|r| r.0 == *c)).collect();
                if n.is_remote(p) {
                    bound.extend(p.outputs.iter().filter(|c| [ON_OFF, LEVEL, SCENES, COVER, COLOR].contains(c)));
                    bound.extend(p.inputs.iter().filter(|c| **c == HUE));
                }
                for c in bound {
                    let mut b = ieee.to_le_bytes().to_vec();
                    b.push(p.id);
                    b.extend_from_slice(&c.to_le_bytes());
                    b.push(3);
                    b.extend_from_slice(&home.to_le_bytes());
                    b.push(OUR_ENDPOINT);
                    failed("liaison", self.service(nwk, 0x0021, &b).await.map(drop));
                    if p.inputs.contains(&c) {
                        if let Some(m) = reporting(0, c) {
                            failed("comptes rendus", self.ask(nwk, p.id, c, |s| [&[m[0], s], &m[2..]].concat()).await.map(drop));
                        }
                    }
                }
            }
        }
        for p in &n.endpoints {
            if p.inputs.contains(&ZONE) && !n.is_lumi() {
                // Un détecteur d'alarme n'écrit qu'à la centrale qu'on lui a désignée.
                let mut b = vec![0x10, 0, IEEE];
                b.extend_from_slice(&home.to_le_bytes());
                failed("centrale", self.ask(nwk, p.id, ZONE, |s| general(s, WRITE, &b)).await.map(drop));
                failed("inscription", self.order(nwk, p.id, ZONE, |s| command(s, 0, &[0, 0])).await);
            }
            if p.inputs.contains(&TUYA) {
                failed("points", self.order(nwk, p.id, TUYA, |s| command(s, 3, &[])).await);
            }
        }
        if n.model == "TS004F" {
            // Un bouton par action, au lieu de commander une lampe directement.
            failed("mode", self.ask(nwk, 1, ON_OFF, |s| general(s, WRITE, &[0x04, 0x80, ENUM8, 1])).await.map(drop));
        }
    }

    /// Relit les valeurs suivies ; `extras` : aussi celles qui ne changent pas (limites, unités).
    async fn read_state(&self, ieee: u64, extras: bool) -> Result<()> {
        let Some(n) = self.nodes.lock().unwrap().get(&ieee).cloned() else { bail!("appareil oublié") };
        let mut wanted: Vec<(u8, u16, Vec<u16>)> = Vec::new();
        for p in n.endpoints.iter().filter(|p| !n.is_remote(p)) {
            for c in &p.inputs {
                let mut attrs: Vec<u16> = REPORTS.iter().filter(|r| r.0 == *c).map(|r| r.1).collect();
                if *c == ON_OFF && n.is_tuya() && n.awake {
                    attrs.extend([0x8000, 0x8002]);
                }
                if !attrs.is_empty() {
                    wanted.push((p.id, *c, attrs));
                }
                if extras || *c == ON_OFF && n.awake {
                    wanted.extend(EXTRAS.iter().filter(|x| x.0 == *c).map(|x| (p.id, *c, x.1.to_vec())));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let mut answered = false;
        for (ep, c, attrs) in wanted {
            // La réponse est rangée à son arrivée, comme un compte rendu.
            match self.ask(n.nwk, ep, c, |s| read(s, &attrs)).await {
                Ok(_) => answered = true,
                // Muet deux fois de suite : inutile d'insister.
                Err(e) if !answered && self.ask(n.nwk, ep, c, |s| read(s, &attrs)).await.is_err() => return Err(e),
                Err(_) => answered = true,
            }
        }
        Ok(())
    }

    // ---- Demandes ------------------------------------------------------------------------------

    fn find(&self, id: &str) -> Result<Node> {
        self.nodes.lock().unwrap().values().find(|n| n.id() == id).cloned().ok_or_else(|| anyhow!("appareil inconnu"))
    }

    async fn answer(self: Arc<Self>, ask: Ask) -> Result<()> {
        match ask {
            Ask::Set { device, entity, key, value } => {
                let ieee = self.find(&device)?.ieee;
                let (nwk, plan) = {
                    let mut nodes = self.nodes.lock().unwrap();
                    let n = nodes.get_mut(&ieee).ok_or_else(|| anyhow!("appareil inconnu"))?;
                    (n.nwk, n.plan(&entity, &key, &value)?)
                };
                for s in plan.steps {
                    self.perform(nwk, s).await?;
                }
                if let Some(n) = self.nodes.lock().unwrap().get_mut(&ieee) {
                    n.expect(plan.expect);
                }
                if entity.starts_with("siren.") {
                    // Elle s'arrête seule.
                    let ep = entity[6..].parse().unwrap_or(1);
                    self.resets.lock().unwrap().push((Instant::now() + Duration::from_secs(180), ieee, device::key(ep, SIREN, 0xFFFF), json!(false)));
                }
                self.save_soon(true);
                self.show(ieee);
                let net = self.clone();
                self.spawn(async move {
                    tokio::time::sleep(SETTLE).await;
                    for (ep, c) in plan.check {
                        let attrs: Vec<u16> = REPORTS.iter().filter(|r| r.0 == c).map(|r| r.1).collect();
                        let _ = net.ask(nwk, ep, c, |s| read(s, &attrs)).await;
                    }
                });
                Ok(())
            }
            Ask::Refresh { device } => {
                let n = self.find(&device)?;
                if !n.ready {
                    self.clone().interview(n.ieee).await;
                    return if self.find(&device)?.ready { Ok(()) } else { Err(anyhow!("il ne répond pas : réveille-le en appuyant sur son bouton, puis réessaie")) };
                }
                if !n.awake {
                    bail!("cet appareil dort entre deux messages : il donnera ses nouvelles à son prochain réveil");
                }
                self.read_state(n.ieee, false).await.inspect_err(|_| self.absent(n.ieee))
            }
            Ask::Forget { device, force } => {
                let n = self.find(&device)?;
                // « Quitte le réseau », pour qu'il soit prêt à être ajouté ailleurs.
                let mut b = n.ieee.to_le_bytes().to_vec();
                b.push(0);
                if let Err(e) = self.service(n.nwk, 0x0034, &b).await {
                    if !force {
                        return Err(e.context("il n'a pas confirmé son départ"));
                    }
                }
                self.nodes.lock().unwrap().remove(&n.ieee);
                self.shown.lock().unwrap().remove(&n.ieee);
                let _ = self.news.send(News::Gone(device));
                self.save();
                Ok(())
            }
            Ask::Pair { secs, .. } => {
                // 255 voudrait dire « pour toujours ».
                let secs = secs.min(254) as u8;
                self.stick.permit(secs).await?;
                let mut p = self.pairing.lock().unwrap();
                let open = p.as_ref().is_some_and(|(_, p)| p.left > 0);
                *p = match (secs, p.take()) {
                    (0, Some((_, old))) if open => Some((Instant::now(), Pairing { left: 0, ..old })),
                    (0, _) => None,
                    _ => Some((Instant::now() + Duration::from_secs(secs.into()), Pairing { left: secs.into(), ..Default::default() })),
                };
                let _ = self.news.send(News::Pairing(p.as_ref().map(|(_, p)| p.clone())));
                Ok(())
            }
            Ask::Answer { .. } => bail!("aucune question en attente"),
            Ask::Free { .. } => bail!("un appareil Zigbee se libère en le réinitialisant"),
            Ask::Region { .. } => bail!("le Zigbee n'a pas de région radio"),
            Ask::Reset => {
                self.stick.form(&NewNetwork::random()).await?;
                *self.home.lock().unwrap() = self.stick.info().await?;
                *self.resumed.lock().unwrap() = false;
                let gone: Vec<String> = std::mem::take(&mut *self.nodes.lock().unwrap()).values().map(Node::id).collect();
                self.shown.lock().unwrap().clear();
                self.looked.lock().unwrap().clear();
                for id in gone {
                    let _ = self.news.send(News::Gone(id));
                }
                self.save();
                let _ = self.news.send(News::Info(self.infos()));
                Ok(())
            }
        }
    }

    async fn perform(&self, nwk: u16, s: Step) -> Result<()> {
        match s {
            Step::Command { ep, cluster, cmd, body } => self.order(nwk, ep, cluster, |s| command(s, cmd, &body)).await,
            Step::Write { ep, cluster, attr, kind, value } => {
                let [lo, hi] = attr.to_le_bytes();
                let body = [&[lo, hi, kind][..], &encode(kind, value)].concat();
                refusal(&self.ask(nwk, ep, cluster, |s| general(s, WRITE, &body)).await?)
            }
            Step::Point { dp, value } => self.order(nwk, 1, TUYA, |s| command(s, 0, &tuya::order(s, dp, &value))).await,
        }
    }
}

/// L'appareil a-t-il refusé (accusé, ou réponse à une écriture) ?
fn refusal(data: &[u8]) -> Result<()> {
    let Some(m) = parse(data) else { return Ok(()) };
    let status = match m.cmd {
        DEFAULT_ANSWER => m.body.get(1),
        WRITE_ANSWER => m.body.first(),
        _ => None,
    };
    match status.copied().unwrap_or(0) {
        0 => Ok(()),
        0x81 | 0x82 | 0x86 => bail!("l'appareil ne sait pas faire cela"),
        0x87 => bail!("l'appareil refuse cette valeur"),
        e => bail!("l'appareil refuse cette commande (code {e:#04x})"),
    }
}

fn attributes_of(data: &[u8]) -> Vec<(u16, serde_json::Value)> {
    parse(data).map(|m| attributes(m.body, true)).unwrap_or_default()
}

fn main_endpoint(n: &Node) -> u8 {
    n.endpoints.iter().find(|p| p.inputs.contains(&BASIC)).or(n.endpoints.first()).map_or(1, |p| p.id)
}

/// Description d'une partie de l'appareil, après l'état : adresse, longueur, puis son contenu.
fn simple(d: &[u8]) -> Option<Endpoint> {
    let mut b = Bytes(d.get(3..)?);
    let (id, profile, device) = (b.u8()?, b.u16()?, b.u16()?);
    b.u8()?;
    let list = |b: &mut Bytes| -> Option<Vec<u16>> { (0..b.u8()?).map(|_| b.u16()).collect() };
    let inputs = list(&mut b)?;
    let outputs = list(&mut b)?;
    // Profil propre au « Green Power » ou aux essais du fabricant : rien pour nous.
    (profile == HOME || profile == 0xC05E || !inputs.is_empty()).then_some(Endpoint { id, profile, device, inputs, outputs })
}

/// Ce qu'il faut répondre à un message : accusé de réception, heure, inscription…
fn answers(m: &Message, cluster: u16) -> Vec<Vec<u8>> {
    const Y2000: i64 = 946_684_800;
    let here = chrono::Local::now();
    let clock = (here.timestamp(), here.timestamp() + i64::from(here.offset().local_minus_utc()));
    match (cluster, m.specific, m.cmd) {
        // « Quelle heure est-il ? »
        (TIME, false, READ) => {
            let mut body = Vec::new();
            for id in m.body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])) {
                body.extend_from_slice(&id.to_le_bytes());
                let v = match id {
                    0 => Some((0xE2u8, (clock.0 - Y2000) as u32)),
                    2 => Some((0x2B, here.offset().local_minus_utc() as u32)),
                    7 => Some((0x23, (clock.1 - Y2000) as u32)),
                    1 => {
                        body.extend_from_slice(&[0, MAP8, 3]);
                        continue;
                    }
                    _ => None,
                };
                match v {
                    Some((kind, v)) => {
                        body.extend_from_slice(&[0, kind]);
                        body.extend_from_slice(&v.to_le_bytes());
                    }
                    None => body.push(0x86),
                }
            }
            vec![[&[0x18, m.seq, READ_ANSWER], &body[..]].concat()]
        }
        (TUYA, true, 0x24) => vec![command(m.seq, 0x24, &tuya::clock(clock.0 as u32, clock.1 as u32))],
        // « M'acceptes-tu comme détecteur ? » : oui.
        (ZONE, true, 1) if m.from_server => vec![command(m.seq, 0, &[0, 0])],
        // « Une mise à jour ? » : aucune (HomeSmart ne met pas à jour les appareils).
        (0x0019, true, 1) => vec![[0x19, m.seq, 0x02, 0x98].to_vec()],
        _ if m.quiet => vec![],
        // Une lecture de nos attributs : nous n'en avons pas d'autres.
        (_, false, READ) => vec![[&[0x18, m.seq, READ_ANSWER][..], &m.body.chunks_exact(2).flat_map(|c| [c[0], c[1], 0x86]).collect::<Vec<_>>()].concat()],
        _ => vec![default_answer(m, 0)],
    }
}

#[cfg(test)]
mod tests;
