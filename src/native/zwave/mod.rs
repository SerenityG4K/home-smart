//! Z-Wave sans autre logiciel : HomeSmart commande la clé USB (ou un pont réseau) par la
//! bibliothèque `zwave_host`, qui porte la radio, le chiffrement (S0 et S2) et la lecture des
//! appareils.
//!
//! - `device` : un appareil, traduit en tuile et en commandes ;
//! - ici : le réseau. Ajout (avec le code de l'appareil), retrait, commandes, présence.
//!
//! La clé radio garde le réseau et la liste de ses appareils ; les clés de chiffrement, elles, sont
//! chez HomeSmart, chiffrées. Un réseau créé par un autre logiciel est donc repris, mais ses
//! appareils chiffrés sont à ajouter de nouveau.

use super::port::{self, Line, Port};
use super::{info, Ask, News, PairFound, PairQuestion, Pairing, Start};
use crate::ha::{HaDevice, HaInfo};
use anyhow::{anyhow, bail, Context, Result};
use device::{Node, Step};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use zwave_cc::Command;
use zwave_host::node::InterviewStage;
use zwave_host::store::StoreData;
use zwave_serial::message::RfRegion;
use zwave_host::{Controller, Error, Event, Events, GrantPolicy, HostConfig, InclusionOptions, NetworkKeys, NodeStatus};

pub mod device;
pub mod sim;

/// Attente d'une réponse d'un appareil branché.
const ANSWER: Duration = Duration::from_millis(if cfg!(test) { 600 } else { 5_000 });
/// Quand relire l'état après une commande : la fin des transitions, puis celle d'une course de volet.
const SETTLE: [Duration; 3] = if cfg!(test) {
    [Duration::from_millis(30), Duration::from_millis(30), Duration::from_millis(30)]
} else {
    [Duration::from_millis(1_500), Duration::from_secs(8), Duration::from_secs(25)]
};
/// Temps laissé pour appuyer sur le bouton de l'appareil à retirer.
const LEAVE: Duration = Duration::from_secs(40);
/// Un appareil branché muet depuis ce temps est interrogé ; un appareil sur pile est dit absent.
const PING_AFTER: u64 = 600;
const ASLEEP_FOR: u64 = 25 * 3600;

/// Ce que HomeSmart retient, chiffré.
#[derive(Serialize, Deserialize)]
struct Saved {
    /// Le nom de ce champ le fait reconnaître comme secret par `stored_secrets`.
    secret_keys: NetworkKeys,
    #[serde(default)]
    network: StoreData,
    #[serde(default)]
    nodes: Vec<Node>,
}

/// La bibliothèque ne reprend ses appareils que d'un fichier : il est écrit le temps du démarrage,
/// sans aucune clé, et supprimé avec cet objet.
struct WorkFile(PathBuf);

impl WorkFile {
    fn new(data: &StoreData) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("homesmart-zwave-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).context("dossier temporaire du réseau Z-Wave")?;
        let w = WorkFile(dir);
        zwave_host::store::save(&w.path(), data).map_err(|e| anyhow!(e))?;
        Ok(w)
    }

    fn path(&self) -> PathBuf {
        self.0.join("network.json")
    }
}

impl Drop for WorkFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum End {
    /// Plus de demandes à venir.
    Closed,
    /// La clé est remise à neuf : tout reprendre.
    Anew,
    /// La clé redémarre, avec le même réseau.
    Again,
}

struct Net {
    radio: Controller,
    home: u32,
    keys: NetworkKeys,
    /// Clés créées à ce démarrage.
    new: bool,
    news: mpsc::UnboundedSender<News>,
    nodes: Mutex<BTreeMap<u16, Node>>,
    /// Dernière fiche envoyée, pour ne pas répéter la même.
    shown: Mutex<HashMap<u16, HaDevice>>,
    pairing: Mutex<Option<(Instant, Pairing)>>,
    /// Appareils ajoutés sans le chiffrement qu'ils demandaient.
    open: Mutex<HashSet<u16>>,
    /// À enregistrer : tout de suite, ou d'ici quelques minutes.
    dirty: Mutex<(bool, bool)>,
    tasks: Mutex<JoinSet<()>>,
    /// Démo et essais : qui appuie sur les boutons.
    sim: Option<sim::House>,
}

fn now() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

/// L'erreur de la bibliothèque, en clair.
fn plain(e: Error) -> anyhow::Error {
    match e {
        Error::NoAck(_) | Error::TransmitFailed(..) | Error::Timeout(_) => anyhow!("l'appareil ne répond pas"),
        Error::Busy => anyhow!("un ajout ou un retrait est déjà en cours"),
        Error::UnknownNode(_) => anyhow!("appareil inconnu"),
        Error::Serial(_) | Error::Stopped => anyhow!("la clé Z-Wave ne répond plus"),
        Error::Controller(e) if e.contains("does not support") => anyhow!("l'appareil ne sait pas faire cela"),
        Error::Controller(e) if e.contains("failed the command") => anyhow!("l'appareil refuse cette commande"),
        e => anyhow!("{e}"),
    }
}

pub async fn run(mut start: Start) -> Result<()> {
    let sim = start.setup.sim.then(sim::House::new);
    loop {
        let port = match &sim {
            Some(h) => h.plug().await,
            None => port::open(&start.setup.port, Line { baud: 115_200, raised: true }).await?,
        };
        match live(port, &mut start, sim.clone()).await? {
            End::Closed => return Ok(()),
            // De nouvelles clés pour un nouveau réseau ; la clé radio redémarre.
            End::Anew => start.store = None,
            End::Again => {}
        }
        tokio::time::sleep(Duration::from_millis(if cfg!(test) { 50 } else { 2_000 })).await;
    }
}

/// Le réseau, sur une clé ouverte.
async fn live(port: Box<dyn Port>, start: &mut Start, sim: Option<sim::House>) -> Result<End> {
    let new = start.store.is_none();
    let saved = match &start.store {
        Some(s) => serde_json::from_slice(s).context("données du réseau Z-Wave illisibles")?,
        None => Saved { secret_keys: NetworkKeys::generate().map_err(|e| anyhow!("création des clés : {e}"))?, network: StoreData::default(), nodes: Vec::new() },
    };
    let work = WorkFile::new(&saved.network)?;
    let mut cfg = HostConfig::new(saved.secret_keys.clone(), Some(work.path()));
    cfg.request_timeout = ANSWER;
    let (radio, mut events) = tokio::time::timeout(Duration::from_secs(25), Controller::start(port, cfg))
        .await
        .map_err(|_| anyhow!("la clé ne répond pas"))
        .and_then(|r| r.map_err(plain))
        .with_context(|| format!("aucune clé Z-Wave ne répond sur {}", start.setup.port))?;
    let home = radio.info().home_id;
    let same = saved.network.home_id == Some(home);
    let mut kept: BTreeMap<u16, Node> = saved.nodes.into_iter().filter(|_| same).map(|n| (n.id, n)).collect();
    let nodes: BTreeMap<u16, Node> = radio
        .nodes()
        .into_iter()
        .map(|r| {
            let mut n = kept.remove(&r.id).unwrap_or_else(|| Node::new(r.clone()));
            n.record = r;
            // Un appareil sur pile est présent s'il a parlé récemment ; les autres vont être interrogés.
            n.online = !n.sleeping() || now().saturating_sub(n.seen) < ASLEEP_FOR;
            (n.id, n)
        })
        .collect();
    let net = Arc::new(Net {
        radio,
        home,
        keys: saved.secret_keys,
        new,
        news: start.news.clone(),
        nodes: Mutex::new(nodes),
        shown: Mutex::default(),
        pairing: Mutex::default(),
        open: Mutex::default(),
        dirty: Mutex::default(),
        tasks: Mutex::default(),
        sim,
    });
    // Les clés d'abord : sans elles, un appareil chiffré ajouté entre-temps serait perdu.
    net.save();
    let _ = net.news.send(News::Ready(net.infos()));
    let known: Vec<u16> = net.nodes.lock().unwrap().keys().copied().collect();
    if new && !known.is_empty() && net.sim.is_none() {
        net.log(true, "", format!("{} appareil(s) déjà sur cette clé. Ceux que l'ancien logiciel chiffrait (serrures, détecteurs récents) ne répondront pas : retire-les, puis ajoute-les de nouveau", known.len()));
    }
    known.iter().for_each(|i| net.show(*i));
    net.spawn(net.clone().wake_up(known));

    let r = net.clone().serve(&mut events, &mut start.asks).await;
    let mut tasks = std::mem::take(&mut *net.tasks.lock().unwrap());
    tasks.shutdown().await;
    if !matches!(r, Ok(End::Anew)) {
        net.save();
        start.store = net.saved();
    }
    let _ = net.radio.close();
    drop(work);
    r
}

impl Net {
    async fn serve(self: Arc<Self>, events: &mut Events, asks: &mut mpsc::UnboundedReceiver<super::Request>) -> Result<End> {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut seconds = 0u64;
        loop {
            tokio::select! {
                e = events.recv() => match e {
                    Some(e) => self.hear(e),
                    None => bail!("clé Z-Wave perdue"),
                },
                r = asks.recv() => {
                    let Some(r) = r else { return Ok(End::Closed) };
                    if r.ask == Ask::Reset {
                        let done = self.reset().await;
                        let anew = done.is_ok();
                        let _ = r.reply.send(done);
                        if anew {
                            return Ok(End::Anew);
                        }
                        continue;
                    }
                    if let Ask::Region { region } = &r.ask {
                        let done = self.set_region(region).await;
                        let again = done.is_ok();
                        let _ = r.reply.send(done);
                        if again {
                            return Ok(End::Again);
                        }
                        continue;
                    }
                    let net = self.clone();
                    self.spawn(async move {
                        let _ = r.reply.send(net.answer(r.ask).await);
                    });
                }
                _ = tick.tick() => {
                    if !self.radio.serial().is_open() {
                        bail!("clé Z-Wave perdue");
                    }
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
        let i = self.radio.info();
        let mut out = Vec::new();
        if let Some(chip @ 5..) = i.chip_type {
            out.push(info("Clé", format!("Série {chip}00")));
        }
        out.push(info("Logiciel de la clé", format!("{} ({})", i.library_version, i.firmware)));
        // Chaque continent a sa fréquence : une clé d'ailleurs n'entend pas les appareils d'ici.
        if let Some(r) = i.region {
            out.push(info(super::REGION, region(&r)));
        }
        out.push(info("Réseau", format!("{:08X}{}", i.home_id, if self.new { " (nouveau)" } else { "" })));
        out
    }

    /// Envoie la fiche d'un appareil, si elle a changé.
    fn show(&self, id: u16) {
        let Some(card) = self.nodes.lock().unwrap().get(&id).map(|n| n.card(self.home)) else { return };
        if self.shown.lock().unwrap().insert(id, card.clone()).as_ref() != Some(&card) {
            let _ = self.news.send(News::Device(Box::new(card)));
        }
    }

    fn log(&self, warning: bool, device: &str, text: impl Into<String>) {
        let _ = self.news.send(News::Log { warning, device: device.into(), text: text.into() });
    }

    fn log_node(&self, warning: bool, id: u16, text: impl Into<String>) {
        self.log(warning, &Node::device_id(self.home, id), text);
    }

    fn save(&self) {
        *self.dirty.lock().unwrap() = (false, false);
        if let Some(b) = self.saved() {
            let _ = self.news.send(News::Store(b));
        }
    }

    /// Ce qu'il faut garder du réseau.
    fn saved(&self) -> Option<Vec<u8>> {
        let network = StoreData { home_id: Some(self.home), nodes: self.radio.nodes().into_iter().map(|r| (r.id, r)).collect(), ..Default::default() };
        let nodes = self.nodes.lock().unwrap().values().cloned().collect();
        serde_json::to_vec(&Saved { secret_keys: self.keys.clone(), network, nodes }).ok()
    }

    fn save_soon(&self, now: bool) {
        let mut d = self.dirty.lock().unwrap();
        *d = (d.0 || now, true);
    }

    fn pairing(&self, f: impl FnOnce(&mut Pairing)) {
        let mut p = self.pairing.lock().unwrap();
        let Some((_, p)) = p.as_mut() else { return };
        f(p);
        let _ = self.news.send(News::Pairing(Some(p.clone())));
    }

    /// Suit un appareil en cours d'ajout ; les autres, relus en même temps, ne sont pas montrés.
    fn found(&self, id: u16, f: impl Fn(&mut PairFound)) {
        let device = Node::device_id(self.home, id);
        let known = self.pairing.lock().unwrap().as_ref().is_some_and(|(_, p)| p.found.iter().any(|x| x.device == device));
        if known {
            self.pairing(|p| p.found.iter_mut().filter(|x| x.device == device).for_each(f));
        }
    }

    fn open_pairing(&self, secs: u32, removing: bool) {
        *self.pairing.lock().unwrap() = Some((Instant::now() + Duration::from_secs(secs.into()), Pairing { removing, ..Default::default() }));
        self.pairing(|p| p.left = secs);
    }

    fn tick(self: &Arc<Self>, seconds: u64) {
        {
            let mut p = self.pairing.lock().unwrap();
            if let Some((until, p)) = p.as_mut().filter(|(_, p)| p.left > 0) {
                let left = (until.saturating_duration_since(Instant::now()).as_secs() as u32).max(1);
                if left != p.left && left % 5 == 0 {
                    p.left = left;
                    let _ = self.news.send(News::Pairing(Some(p.clone())));
                }
            }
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
            if !n.sleeping() && silent > PING_AFTER {
                quiet.push(n.id);
            } else if n.sleeping() && n.online && silent > ASLEEP_FOR {
                n.online = false;
                gone.push(n.id);
            }
        }
        gone.into_iter().for_each(|i| self.show(i));
        if !quiet.is_empty() {
            let net = self.clone();
            self.spawn(async move {
                for id in quiet {
                    let here = net.radio.ping(id).await || net.radio.ping(id).await;
                    net.present(id, here);
                }
            });
        }
    }

    fn present(&self, id: u16, here: bool) {
        if let Some(n) = self.nodes.lock().unwrap().get_mut(&id) {
            n.online = here;
            if here {
                n.seen = now();
            }
        }
        self.show(id);
    }

    /// Au démarrage : relit l'état des appareils branchés.
    async fn wake_up(self: Arc<Self>, all: Vec<u16>) {
        for id in all {
            let Some(n) = self.nodes.lock().unwrap().get(&id).cloned() else { continue };
            if !n.sleeping() && n.record.stage == InterviewStage::Complete {
                let _ = self.read(&n, None).await;
            }
        }
    }

    /// Relit des valeurs ; sans réponse à la première question, l'appareil est dit absent.
    async fn read(&self, n: &Node, after: Option<&str>) -> Result<()> {
        let list = n.reads(after);
        if list.is_empty() {
            return if n.sleeping() || self.radio.ping(n.id).await { Ok(()) } else { Err(anyhow!("l'appareil ne répond pas")) };
        }
        let mut answered = false;
        for (ep, c) in list {
            match self.question(n.id, ep, c).await {
                Ok(()) => answered = true,
                Err(e) if !answered => {
                    self.present(n.id, false);
                    return Err(e);
                }
                Err(_) => {}
            }
        }
        self.present(n.id, true);
        Ok(())
    }

    /// Une question et sa réponse, dont le numéro suit toujours celui de la question.
    async fn question(&self, id: u16, ep: u8, c: Command) -> Result<()> {
        let (cc, wanted) = (c.cc(), c.command_id() + 1);
        let r = self.radio.request(id, ep, c, move |c| c.cc() == cc && c.command_id() == wanted).await.map_err(plain)?;
        // Les autres réponses passent par les événements.
        if let Command::Unknown(raw) = &r {
            if let Some(n) = self.nodes.lock().unwrap().get_mut(&id) {
                n.learn_raw(ep, raw, now());
            }
        }
        Ok(())
    }

    // ---- Messages ------------------------------------------------------------------------------

    fn hear(self: &Arc<Self>, e: Event) {
        match e {
            Event::Value(u) => {
                let id = u.id.node;
                if let Some(n) = self.nodes.lock().unwrap().get_mut(&id) {
                    (n.seen, n.online) = (now(), true);
                    n.learn(&u);
                }
                self.save_soon(false);
                self.show(id);
            }
            Event::Command { node, endpoint, command: Command::Unknown(raw) } => {
                let pressed = self.nodes.lock().unwrap().get_mut(&node).and_then(|n| {
                    (n.seen, n.online) = (now(), true);
                    n.learn_raw(endpoint, &raw, n.seen)
                });
                if let Some(text) = pressed {
                    self.log_node(false, node, text);
                }
                self.save_soon(false);
                self.show(node);
            }
            Event::Command { node, command: Command::DeviceResetLocally(_), .. } => {
                self.log_node(true, node, "A été réinitialisé : il a quitté le réseau Z-Wave");
                self.present(node, false);
                let net = self.clone();
                self.spawn(async move {
                    // La clé ne l'oublie qu'après l'avoir trouvé muet.
                    let _ = net.radio.ping(node).await;
                    let _ = net.radio.remove_failed_node(node).await;
                });
            }
            Event::NodeAdded { node } => {
                if let Some(r) = self.radio.node(node) {
                    let mut n = Node::new(r);
                    (n.seen, n.online) = (now(), true);
                    self.nodes.lock().unwrap().insert(node, n);
                }
                // Un appareil à la fois : la radio de la clé est à lui pendant sa lecture.
                self.pairing(|p| {
                    p.left = 0;
                    p.found.push(PairFound { device: Node::device_id(self.home, node), name: "Nouvel appareil".into(), step: "Appareil trouvé".into(), ..Default::default() });
                });
                self.save_soon(true);
            }
            Event::NodeRemoved { node } => self.removed(node),
            Event::ValidateDsk { node, .. } => {
                let code = self.sim.as_ref().map(|s| format!(" (démo : {})", s.pin())).unwrap_or_default();
                self.found(node, |f| f.step = "Il attend son code".into());
                self.pairing(|p| {
                    p.ask = Some(PairQuestion {
                        text: format!("Quel est le code à 5 chiffres de l'appareil ? Il est imprimé dessus ou sur sa notice, sous le QR code : ce sont les 5 premiers chiffres, souvent soulignés{code}."),
                        kind: "text".into(),
                        hint: "12345".into(),
                    });
                });
            }
            Event::SecurityBootstrapped { node, .. } => {
                self.pairing(|p| p.ask = None);
                self.found(node, |f| f.step = "Lecture de ses fonctions".into());
                self.save_soon(true);
            }
            Event::SecurityFailed { node, reason } => {
                tracing::debug!("z-wave : chiffrement de {node} refusé : {reason}");
                self.open.lock().unwrap().insert(node);
                self.pairing(|p| p.ask = None);
                self.log_node(true, node, "Ajouté sans chiffrement : son code n'a pas été confirmé");
                self.found(node, |f| f.step = "Lecture de ses fonctions".into());
            }
            Event::InterviewCompleted { node } => self.spawn(self.clone().finish(node)),
            Event::InterviewFailed { node, reason } => {
                tracing::debug!("z-wave : lecture de {node} : {reason}");
                self.refresh_record(node);
                self.show(node);
                self.found(node, |f| (f.step, f.failed) = ("Il s'est rendormi trop tôt : appuie sur son bouton pour finir".into(), true));
            }
            Event::InterviewStage { node, .. } | Event::NodeUpdated { node } => {
                self.refresh_record(node);
                self.show(node);
            }
            Event::NodeStatus { node, status } => match status {
                NodeStatus::Dead => self.present(node, false),
                NodeStatus::Alive | NodeStatus::Awake => {
                    if let Some(n) = self.nodes.lock().unwrap().get_mut(&node) {
                        (n.seen, n.online, n.waiting) = (now(), true, false);
                    }
                    self.show(node);
                }
                NodeStatus::Asleep | NodeStatus::Unknown => {}
            },
            _ => {}
        }
    }

    fn refresh_record(&self, id: u16) {
        if let (Some(r), Some(n)) = (self.radio.node(id), self.nodes.lock().unwrap().get_mut(&id)) {
            n.record = r;
        }
    }

    fn removed(&self, id: u16) {
        if self.nodes.lock().unwrap().remove(&id).is_none() {
            return;
        }
        self.shown.lock().unwrap().remove(&id);
        self.open.lock().unwrap().remove(&id);
        let _ = self.news.send(News::Gone(Node::device_id(self.home, id)));
        self.save();
    }

    /// La bibliothèque a fini de lire l'appareil : le compléter et l'annoncer.
    async fn finish(self: Arc<Self>, id: u16) {
        self.refresh_record(id);
        let Some(n) = self.nodes.lock().unwrap().get(&id).cloned() else { return };
        for (ep, c) in n.questions() {
            let _ = self.question(id, ep, c).await;
        }
        let Some(n) = self.nodes.lock().unwrap().get(&id).cloned() else { return };
        let _ = self.read(&n, None).await;
        let (first, name, what) = {
            let mut nodes = self.nodes.lock().unwrap();
            let taken: Vec<String> = nodes.values().filter(|n| n.id != id).map(|n| n.label.clone()).collect();
            let Some(n) = nodes.get_mut(&id) else { return };
            let first = n.label.is_empty();
            if first {
                let name = n.plain_name();
                n.label = (1..).map(|i| if i == 1 { name.to_string() } else { format!("{name} {i}") }).find(|l| !taken.contains(l)).unwrap_or_default();
            }
            let c = n.card(self.home);
            (first, c.name, c.maker)
        };
        self.show(id);
        self.save_soon(true);
        if first {
            self.log_node(false, id, if what.is_empty() { "Ajouté au réseau Z-Wave".into() } else { format!("Ajouté au réseau Z-Wave ({what})") });
        }
        let open = self.open.lock().unwrap().contains(&id);
        let step = match (open, what.is_empty()) {
            (true, _) => "Prêt, mais sans chiffrement : pour le protéger, retire-le et recommence avec son code".into(),
            (_, true) => "Prêt".into(),
            (_, false) => format!("Prêt : {what}"),
        };
        self.found(id, |f| (f.name, f.step, f.done, f.failed) = (name.clone(), step.clone(), true, false));
    }

    // ---- Demandes ------------------------------------------------------------------------------

    fn find(&self, id: &str) -> Result<Node> {
        self.nodes.lock().unwrap().values().find(|n| Node::device_id(self.home, n.id) == id).cloned().ok_or_else(|| anyhow!("appareil inconnu"))
    }

    async fn answer(self: Arc<Self>, ask: Ask) -> Result<()> {
        match ask {
            Ask::Set { device, entity, key, value } => {
                let n = self.find(&device)?;
                let steps = n.plan(&entity, &key, &value)?;
                if n.sleeping() && self.radio.status(n.id) != NodeStatus::Awake {
                    // Il n'écoute qu'à son réveil : la commande l'attend.
                    if let Some(n) = self.nodes.lock().unwrap().get_mut(&n.id) {
                        n.waiting = true;
                    }
                    self.show(n.id);
                    let net = self.clone();
                    self.spawn(async move {
                        if let Err(e) = net.clone().perform(&n, steps, &entity).await {
                            net.log_node(true, n.id, format!("Commande envoyée à son réveil, sans succès : {e:#}"));
                        }
                    });
                    return Ok(());
                }
                self.clone().perform(&n, steps, &entity).await
            }
            Ask::Refresh { device } => {
                let n = self.find(&device)?;
                if n.sleeping() {
                    bail!("cet appareil dort entre deux messages : il donnera ses nouvelles à son prochain réveil");
                }
                if !n.ready() {
                    return self.radio.reinterview(n.id).map_err(plain);
                }
                self.read(&n, None).await?;
                self.show(n.id);
                Ok(())
            }
            Ask::Forget { device, force } => {
                let n = self.find(&device)?;
                if force {
                    // La clé n'oublie qu'un appareil qu'elle a trouvé muet.
                    if self.radio.ping(n.id).await {
                        bail!("il répond encore : retire-le en appuyant sur son bouton");
                    }
                    return self.radio.remove_failed_node(n.id).await.map_err(|_| anyhow!("la clé ne le croit pas encore perdu : réessaie dans une minute"));
                }
                match self.leave(LEAVE, Some(n.id)).await? {
                    Some(id) if id == n.id => Ok(()),
                    Some(_) => bail!("c'est un autre appareil qui a répondu : il a été retiré à sa place"),
                    None => bail!("l'appareil qui a répondu n'était pas sur ce réseau"),
                }
            }
            Ask::Free { secs } => {
                let net = self.clone();
                self.spawn(async move {
                    let r = net.leave(Duration::from_secs(secs.into()), None).await;
                    net.pairing(|p| {
                        if r.is_ok() {
                            p.found.push(PairFound { name: "Appareil".into(), step: "Libéré : tu peux maintenant l'ajouter".into(), done: true, ..Default::default() });
                        }
                    });
                });
                Ok(())
            }
            Ask::Pair { secs: 0, .. } => {
                self.radio.stop_inclusion();
                self.radio.validate_dsk(None);
                self.pairing(|p| (p.left, p.ask) = (0, None));
                Ok(())
            }
            Ask::Pair { secs, code } => {
                let pin = if code.trim().is_empty() { None } else { Some(pin(&code)?) };
                if self.pairing.lock().unwrap().as_ref().is_some_and(|(_, p)| p.left > 0) {
                    bail!("un ajout ou un retrait est déjà en cours");
                }
                self.open_pairing(secs, false);
                if let Some(s) = &self.sim {
                    s.press_soon(None);
                }
                let net = self.clone();
                self.spawn(async move {
                    let opts = InclusionOptions { grant: GrantPolicy::Requested, pin, timeout: Some(Duration::from_secs(secs.into())), ..Default::default() };
                    if let Err(e) = net.radio.include(opts).await {
                        tracing::debug!("z-wave : ajout : {e}");
                    }
                    net.pairing(|p| (p.left, p.ask) = (0, None));
                });
                Ok(())
            }
            Ask::Answer { text } => {
                let pin = pin(&text)?;
                if !self.radio.validate_dsk(Some(pin)) {
                    bail!("aucune question en attente");
                }
                self.pairing(|p| p.ask = None);
                Ok(())
            }
            // Traités par `serve`, qui doit tout reprendre ensuite.
            Ask::Reset | Ask::Region { .. } => Ok(()),
        }
    }

    /// Ouvre le retrait et attend qu'on appuie sur un appareil ; rend celui qui est parti.
    async fn leave(&self, within: Duration, who: Option<u16>) -> Result<Option<u16>> {
        if self.pairing.lock().unwrap().as_ref().is_some_and(|(_, p)| p.left > 0) {
            bail!("un ajout ou un retrait est déjà en cours");
        }
        self.open_pairing(within.as_secs() as u32, true);
        if let Some(s) = &self.sim {
            s.press_soon(who);
        }
        let r = self.radio.exclude(Some(within)).await;
        self.pairing(|p| p.left = 0);
        r.map_err(|e| match e {
            Error::Inclusion(_) => anyhow!("aucun appareil n'a répondu : appuie une fois sur son bouton pendant le retrait"),
            e => plain(e),
        })
    }

    async fn perform(self: Arc<Self>, n: &Node, steps: Vec<Step>, entity: &str) -> Result<()> {
        // L'accusé « commande suivie » dit aussi si l'appareil l'a refusée.
        let supervised = n.record.root().supports(zwave_cc::supervision::ID);
        for s in steps {
            match s {
                Step::Value(id, v) => self.radio.set_value(&id, &v).await,
                Step::Raw(ep, c) if supervised => self.radio.send_supervised(n.id, ep, &c).await.map(drop),
                Step::Raw(ep, c) => self.radio.send(n.id, ep, &c).await,
            }
            .map_err(plain)?;
        }
        let net = self.clone();
        let (id, entity) = (n.id, entity.to_string());
        self.spawn(async move {
            // Volets et serrures mettent du temps ; tous ne disent pas quand ils ont fini.
            let slow = entity.starts_with("cover") || entity.starts_with("lock");
            for wait in &SETTLE[..if slow { 3 } else { 1 }] {
                tokio::time::sleep(*wait).await;
                let Some(n) = net.nodes.lock().unwrap().get(&id).cloned() else { return };
                if n.sleeping() && net.radio.status(id) != NodeStatus::Awake {
                    return;
                }
                let _ = net.read(&n, Some(&entity)).await;
                net.save_soon(true);
            }
        });
        Ok(())
    }

    async fn set_region(&self, name: &str) -> Result<()> {
        let (r, _) = REGIONS.iter().find(|(_, n)| *n == name).ok_or_else(|| anyhow!("région inconnue"))?;
        self.radio.set_region(*r).await.map_err(|e| match e {
            Error::Controller(e) if e.contains("refused") => anyhow!("la clé refuse cette région"),
            e => plain(e),
        })
    }

    async fn reset(&self) -> Result<()> {
        self.radio.factory_reset().await.map_err(plain)?;
        let gone: Vec<u16> = std::mem::take(&mut *self.nodes.lock().unwrap()).into_keys().collect();
        for id in gone {
            let _ = self.news.send(News::Gone(Node::device_id(self.home, id)));
        }
        let _ = self.news.send(News::Pairing(None));
        Ok(())
    }
}

/// Le code saisi : ses cinq premiers chiffres, même si tout le numéro a été recopié.
fn pin(text: &str) -> Result<u16> {
    let digits: String = text.chars().filter(char::is_ascii_digit).take(5).collect();
    digits.parse::<u16>().ok().filter(|_| digits.len() == 5).ok_or_else(|| anyhow!("il faut les 5 premiers chiffres du code écrit sur l'appareil"))
}

/// Chaque partie du monde a ses fréquences : un appareil n'entend que la sienne.
const REGIONS: [(RfRegion, &str); 12] = [
    (RfRegion::Europe, "Europe"),
    (RfRegion::EuropeLongRange, "Europe, longue portée"),
    (RfRegion::Usa, "États-Unis"),
    (RfRegion::UsaLongRange, "États-Unis, longue portée"),
    (RfRegion::AustraliaNewZealand, "Australie et Nouvelle-Zélande"),
    (RfRegion::China, "Chine"),
    (RfRegion::Korea, "Corée"),
    (RfRegion::HongKong, "Hong Kong"),
    (RfRegion::India, "Inde"),
    (RfRegion::Israel, "Israël"),
    (RfRegion::Japan, "Japon"),
    (RfRegion::Russia, "Russie"),
];

pub fn regions() -> Vec<String> {
    REGIONS.iter().map(|(_, n)| n.to_string()).collect()
}

/// La région telle que la bibliothèque la nomme, en clair.
fn region(name: &str) -> String {
    REGIONS.iter().find(|(r, _)| format!("{r:?}") == name).map_or(name, |(_, n)| n).into()
}

#[cfg(test)]
mod tests;
