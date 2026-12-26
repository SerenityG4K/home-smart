//! Matter sans autre logiciel : HomeSmart a son propre réseau Matter, et y ajoute les appareils avec
//! leur code de partage. Tout passe par le réseau local (IPv6), chiffré de bout en bout, sans cloud.
//! Un appareil neuf, qui n'est pas encore sur le Wi-Fi, s'ajoute d'abord avec l'application de sa
//! marque ou du téléphone ; il peut faire partie de plusieurs réseaux Matter à la fois.
//!
//! - `device` : un appareil, traduit en tuiles et en commandes ;
//! - `link` : le vrai réseau ;
//! - `trust` : les fabricants reconnus par le registre public du standard ;
//! - `sim` : la maison de la démo et des essais ;
//! - ici : le fil de tout cela.

use super::{info, Ask, News, PairFound, Pairing, Start};
use crate::ha::{HaDevice, HaInfo};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use device::{Node, Step};
use link::Link;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sim::House;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use trust::Makers;

mod device;
mod link;
mod sim;
mod trust;

const TICK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 200 });
/// Une nouveauté s'enregistre aussitôt ; de simples mesures, plus tard.
const SAVE_LATER: Duration = Duration::from_secs(300);
/// Une coupure plus courte n'est pas montrée.
const GRACE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// À la connexion, l'appareil répète ses anciens événements : ce ne sont pas des appuis.
const CALM: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 1_500 });
/// Lecture d'un appareil qui vient d'être ajouté, au plus.
const READING: Duration = Duration::from_secs(40);
/// Une liste de fabricants plus récente n'est pas redemandée après un refus.
const FRESH: u64 = 6 * 3_600;

/// Ce que HomeSmart retient, chiffré.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Saved {
    /// Le réseau de la maison, tel que le garde la bibliothèque : ses clés, et ses appareils.
    network_secret: String,
    makers: Makers,
    nodes: Vec<Node>,
}

/// Le réseau de la maison, confié à la bibliothèque ; chaque changement est enregistré aussitôt.
#[derive(Default)]
struct Vault {
    network: Mutex<Option<Vec<u8>>>,
    changed: Notify,
}

impl Vault {
    fn network(&self) -> Option<Vec<u8>> {
        self.network.lock().unwrap().clone()
    }

    fn keep_network(&self, data: &[u8]) {
        *self.network.lock().unwrap() = Some(data.to_vec());
        self.changed.notify_one();
    }
}

/// Ce que dit un appareil.
#[derive(Debug)]
enum Said {
    Value { ep: u16, cluster: u32, attr: u32, value: Value },
    Event { ep: u16, cluster: u32, event: u32, number: u64, value: Value },
    Online(bool),
}

/// Pourquoi un appareil n'a pas pu être ajouté.
#[derive(Debug)]
enum Refused {
    /// Aucun appareil ne répond à ce code : à réessayer.
    Absent,
    /// Son fabricant n'est pas dans la liste.
    Maker,
    Other(anyhow::Error),
}

/// Le vrai réseau, ou une maison simulée.
#[derive(Clone)]
enum Port {
    Real(Link),
    Sim(House),
}

impl Port {
    async fn add(&self, code: &str) -> Result<u64, Refused> {
        match self {
            Port::Real(l) => l.add(code).await,
            Port::Sim(h) => h.add(code).await,
        }
    }

    async fn perform(&self, node: u64, steps: Vec<Step>) -> Result<()> {
        match self {
            Port::Real(l) => l.perform(node, steps).await,
            Port::Sim(h) => h.perform(node, steps),
        }
    }

    async fn remove(&self, node: u64, force: bool) -> Result<()> {
        match self {
            Port::Real(l) => l.remove(node, force).await,
            Port::Sim(h) => h.remove(node, force),
        }
    }

    async fn reread(&self, node: u64, said: &mpsc::UnboundedSender<(u64, Said)>) {
        match self {
            Port::Real(l) => l.reread(node, said).await,
            Port::Sim(h) => h.reread(node, said),
        }
    }

    async fn listen(self, node: u64, said: mpsc::UnboundedSender<(u64, Said)>) {
        match self {
            Port::Real(l) => l.listen(node, said).await,
            Port::Sim(h) => h.listen(node, said).await,
        }
    }
}

type Reply = oneshot::Sender<Result<()>>;

enum Job {
    Do { steps: Vec<Step>, expect: Vec<(String, Value)>, reply: Reply },
    Read,
}

/// Ce que rend une tâche lancée à côté : le fil principal n'attend jamais un appareil.
enum Done {
    Acted { node: u64, expect: Vec<(String, Value)>, reply: Reply, end: Result<()> },
    Added(Result<u64, Refused>),
    Removed { node: u64, reply: Reply, end: Result<()> },
    Makers(Result<Makers>),
}

/// L'écoute d'un appareil et ses commandes, l'une après l'autre.
struct Ear {
    tasks: [JoinHandle<()>; 2],
    jobs: mpsc::UnboundedSender<Job>,
    /// Muet depuis ; au-delà d'un délai de grâce, il est montré injoignable.
    lost: Option<Instant>,
    /// Ses événements comptent à partir de là.
    calm: Option<Instant>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

/// Un ajout en cours.
struct Adding {
    until: Instant,
    shown: Pairing,
    /// La page l'a quitté : ce qui est commencé se finit sans rien montrer.
    hidden: bool,
    stop: Arc<AtomicBool>,
    code: String,
    /// L'appareil est dans le réseau ; ses fonctions se lisent jusqu'à cette date.
    node: Option<(u64, Instant)>,
    busy: bool,
    retried: bool,
}

struct Net {
    saved: Saved,
    vault: Arc<Vault>,
    port: Port,
    ears: HashMap<u64, Ear>,
    said: mpsc::UnboundedSender<(u64, Said)>,
    done: mpsc::UnboundedSender<Done>,
    news: mpsc::UnboundedSender<News>,
    stale: BTreeSet<u64>,
    shown: BTreeMap<String, HaDevice>,
    adding: Option<Adding>,
    /// La liste des fabricants a changé depuis l'ouverture du réseau.
    outdated: bool,
    save_at: Option<Instant>,
}

fn now() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

/// Le code de partage, sans ses tirets ni ses espaces ; ou le texte du QR code (`MT:…`).
fn clean_code(code: &str) -> Result<String> {
    let code = code.trim();
    let wrong = "ce code n'est pas un code Matter : vérifie ses chiffres (11, ou 21)";
    if code.get(..3).is_some_and(|c| c.eq_ignore_ascii_case("mt:")) {
        let code = code.to_uppercase();
        matter_commissioning::parse_qr(&code).map_err(|_| anyhow!(wrong))?;
        return Ok(code);
    }
    let digits: String = code.chars().filter(|c| !c.is_whitespace() && !matches!(c, '-' | '‑' | '–' | '.')).collect();
    if digits.is_empty() {
        bail!("il faut le code de partage de l'appareil");
    }
    matter_commissioning::parse_manual_code(&digits).map_err(|_| anyhow!(wrong))?;
    Ok(digits)
}

pub async fn run(start: Start) -> Result<()> {
    let mut saved: Saved = match &start.store {
        Some(b) => serde_json::from_slice(b).context("données Matter illisibles")?,
        None => Saved::default(),
    };
    let vault = Arc::new(Vault::default());
    if !saved.network_secret.is_empty() {
        *vault.network.lock().unwrap() = Some(base64::engine::general_purpose::STANDARD.decode(&saved.network_secret).context("réseau Matter illisible")?);
    }
    let port = if start.setup.sim {
        let house = House::new();
        if saved.nodes.is_empty() {
            saved.nodes = house.nodes();
        }
        Port::Sim(house)
    } else {
        if saved.makers.roots.is_empty() {
            saved.makers = trust::download(now()).await?;
        }
        Port::Real(Link::open(vault.clone(), trust::trust(&saved.makers)?).await?)
    };
    drive(start, saved, vault, port).await
}

async fn drive(mut start: Start, saved: Saved, vault: Arc<Vault>, port: Port) -> Result<()> {
    let (said, mut heard) = mpsc::unbounded_channel();
    let (done, mut ended) = mpsc::unbounded_channel();
    let mut net = Net {
        saved,
        vault: vault.clone(),
        port,
        ears: HashMap::new(),
        said,
        done,
        news: start.news.clone(),
        stale: BTreeSet::new(),
        shown: BTreeMap::new(),
        adding: None,
        outdated: false,
        save_at: None,
    };
    net.adopt().await?;
    let _ = net.news.send(News::Ready(net.infos()));
    net.save();
    net.listen_all();
    if matches!(net.port, Port::Real(_)) && net.saved.makers.at + trust::OLD < now() {
        net.ask_makers();
    }
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            r = start.asks.recv() => {
                let Some(r) = r else { break };
                net.ask(r.ask, r.reply).await;
            }
            Some((node, s)) = heard.recv() => {
                net.hear(node, s);
                // Une rafale de nouvelles ne redessine la tuile qu'une fois.
                for _ in 0..2_000 {
                    let Ok((node, s)) = heard.try_recv() else { break };
                    net.hear(node, s);
                }
                net.show();
            }
            Some(d) = ended.recv() => {
                net.finish(d).await;
                net.show();
            }
            _ = vault.changed.notified() => net.save(),
            _ = tick.tick() => net.tick(),
        }
    }
    net.ears.clear();
    net.save();
    Ok(())
}

impl Net {
    fn log(&self, device: &str, text: impl Into<String>) {
        let _ = self.news.send(News::Log { warning: false, device: device.into(), text: text.into() });
    }

    fn infos(&self) -> Vec<HaInfo> {
        let mut out = vec![info("Réseau", "Propre à HomeSmart"), info("Connexion", "Réseau local, chiffrée de bout en bout")];
        let m = &self.saved.makers;
        if let Some(day) = chrono::DateTime::from_timestamp(m.at as i64, 0).filter(|_| !m.roots.is_empty()) {
            out.push(info("Fabricants reconnus", format!("{}, liste du {}", m.roots.len(), day.with_timezone(&chrono::Local).format("%d/%m/%Y"))));
        }
        out
    }

    fn save(&mut self) {
        self.save_at = None;
        self.saved.network_secret = self.vault.network().map(|n| base64::engine::general_purpose::STANDARD.encode(n)).unwrap_or_default();
        match serde_json::to_vec(&self.saved) {
            Ok(b) => drop(self.news.send(News::Store(b))),
            Err(e) => tracing::warn!("matter : {e}"),
        }
    }

    fn save_in(&mut self, d: Duration) {
        let at = Instant::now() + d;
        self.save_at = Some(self.save_at.map_or(at, |old| old.min(at)));
    }

    fn node(&mut self, node: u64) -> Option<&mut Node> {
        self.saved.nodes.iter_mut().find(|n| n.node == node)
    }

    /// Un appareil ajouté juste avant une panne est dans le réseau sans être dans la liste.
    async fn adopt(&mut self) -> Result<()> {
        let Port::Real(l) = &self.port else { return Ok(()) };
        for node in l.nodes().await? {
            if self.node(node).is_none() {
                self.saved.nodes.push(new_node(node));
            }
        }
        Ok(())
    }

    // ---- Écoute --------------------------------------------------------------------------------

    fn listen_all(&mut self) {
        let all: Vec<u64> = self.saved.nodes.iter().map(|n| n.node).collect();
        all.into_iter().for_each(|n| self.listen(n));
    }

    fn listen(&mut self, node: u64) {
        let (jobs, mut todo) = mpsc::unbounded_channel();
        let ear = tokio::spawn(self.port.clone().listen(node, self.said.clone()));
        let (port, said, done) = (self.port.clone(), self.said.clone(), self.done.clone());
        let hand = tokio::spawn(async move {
            while let Some(j) = todo.recv().await {
                match j {
                    Job::Do { steps, expect, reply } => {
                        let end = port.perform(node, steps).await;
                        let _ = done.send(Done::Acted { node, expect, reply, end });
                    }
                    Job::Read => port.reread(node, &said).await,
                }
            }
        });
        self.ears.insert(node, Ear { tasks: [ear, hand], jobs, lost: Some(Instant::now()), calm: None });
    }

    fn hear(&mut self, node: u64, s: Said) {
        let Some(ear) = self.ears.get_mut(&node) else { return };
        let Some(n) = self.saved.nodes.iter_mut().find(|n| n.node == node) else { return };
        match s {
            Said::Online(true) => {
                (ear.lost, ear.calm) = (None, Some(Instant::now() + CALM));
                n.online = true;
                self.stale.insert(node);
            }
            Said::Online(false) => {
                ear.lost = ear.lost.or(Some(Instant::now()));
                ear.calm = None;
            }
            Said::Value { ep, cluster, attr, value } => {
                if !device::useful(ep, cluster) || !n.learn(ep, cluster, attr, value) {
                    return;
                }
                // Un pont a un appareil de plus : ses fonctions ne viennent pas toujours toutes seules.
                if n.missing() && ear.calm.is_some() {
                    let _ = ear.jobs.send(Job::Read);
                }
                self.stale.insert(node);
                self.save_in(SAVE_LATER);
            }
            Said::Event { ep, cluster, event, number, value } => {
                if number <= n.event {
                    return;
                }
                n.event = number;
                self.save_at = self.save_at.or(Some(Instant::now() + SAVE_LATER));
                if cluster != device::SWITCH || !ear.calm.is_some_and(|t| t <= Instant::now()) {
                    return;
                }
                if let Some((id, text)) = n.press(ep, event, &value, now()) {
                    self.log(&id, text);
                    self.stale.insert(node);
                }
            }
        }
    }

    /// Envoie les fiches qui ont changé.
    fn show(&mut self) {
        for node in std::mem::take(&mut self.stale) {
            let Some(n) = self.saved.nodes.iter().find(|n| n.node == node) else { continue };
            // Pas encore joint depuis le démarrage : ni bonne ni mauvaise nouvelle.
            if !n.online && self.ears.get(&node).is_some_and(|e| e.lost.is_some_and(|t| t.elapsed() < GRACE)) {
                continue;
            }
            // Un appareil qui vient d'être ajouté se montre quand il est lu.
            if !n.ready() && n.online {
                continue;
            }
            let (id, cards) = (n.id(), n.cards());
            let gone: Vec<String> = self.shown.keys().filter(|k| belongs(k, &id) && !cards.iter().any(|c| &c.id == *k)).cloned().collect();
            for k in gone {
                self.shown.remove(&k);
                self.log(&k, "N'est plus relié à son pont");
                let _ = self.news.send(News::Gone(k));
            }
            for c in cards {
                if self.shown.get(&c.id) != Some(&c) {
                    self.shown.insert(c.id.clone(), c.clone());
                    let _ = self.news.send(News::Device(Box::new(c)));
                }
            }
            self.added(node);
        }
    }

    fn tick(&mut self) {
        for (node, ear) in &mut self.ears {
            if ear.lost.is_some_and(|t| t.elapsed() >= GRACE) {
                if let Some(n) = self.saved.nodes.iter_mut().find(|n| n.node == *node) {
                    if n.online || !self.shown.contains_key(&n.id()) {
                        n.online = false;
                        self.stale.insert(*node);
                    }
                }
            }
        }
        self.show();
        self.count_down();
        if self.save_at.is_some_and(|at| at <= Instant::now()) {
            self.save();
        }
    }

    // ---- Ajout ---------------------------------------------------------------------------------

    fn tell_pairing(&self) {
        let _ = self.news.send(News::Pairing(self.adding.as_ref().filter(|a| !a.hidden).map(|a| a.shown.clone())));
    }

    fn count_down(&mut self) {
        let Some(a) = &mut self.adding else { return };
        if a.node.is_some_and(|(_, end)| end <= Instant::now()) {
            self.added_silent();
            return;
        }
        let left = a.until.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u32;
        // Ce qui est commencé se finit.
        let left = if a.busy { left.max(1) } else { 0 };
        if left != a.shown.left {
            a.shown.left = left;
            self.tell_pairing();
        }
        if left == 0 {
            self.adding = None;
        }
    }

    fn pair(&mut self, secs: u32, code: String) {
        let stop = Arc::new(AtomicBool::new(false));
        let until = Instant::now() + Duration::from_secs(secs.into());
        let found = PairFound { name: "Appareil Matter".into(), step: "Recherche sur le réseau…".into(), ..Default::default() };
        self.adding = Some(Adding { until, shown: Pairing { left: secs, found: vec![found], ..Default::default() }, hidden: false, stop, code, node: None, busy: true, retried: false });
        self.tell_pairing();
        self.look();
    }

    /// Cherche l'appareil et l'ajoute ; il peut mettre un moment à s'annoncer.
    fn look(&self) {
        let Some(a) = &self.adding else { return };
        let (port, done, code, stop, until) = (self.port.clone(), self.done.clone(), a.code.clone(), a.stop.clone(), a.until);
        tokio::spawn(async move {
            let end = loop {
                match port.add(&code).await {
                    Err(Refused::Absent) if Instant::now() < until && !stop.load(Ordering::Relaxed) => tokio::time::sleep(TICK).await,
                    end => break end,
                }
            };
            let _ = done.send(Done::Added(end));
        });
    }

    fn step(&mut self, f: impl FnOnce(&mut PairFound)) {
        if let Some(x) = self.adding.as_mut().and_then(|a| a.shown.found.first_mut()) {
            f(x);
        }
        self.tell_pairing();
    }

    fn joined(&mut self, node: u64) {
        // Le numéro d'un appareil retiré peut resservir.
        self.saved.nodes.retain(|n| n.node != node);
        self.saved.nodes.push(new_node(node));
        if let Some(a) = &mut self.adding {
            a.node = Some((node, Instant::now() + READING));
        }
        self.step(|f| f.step = "Lecture de ses fonctions…".into());
        self.save();
        self.listen(node);
    }

    /// L'appareil qu'on ajoute est lu et montré.
    fn added(&mut self, node: u64) {
        if !self.adding.as_ref().is_some_and(|a| a.node.is_some_and(|(n, _)| n == node)) {
            return;
        }
        let Some(d) = self.node(node).filter(|n| n.online).map(|n| n.id()).and_then(|id| self.shown.get(&id)).cloned() else { return };
        let children = self.shown.keys().filter(|k| *k != &d.id && belongs(k, &d.id)).count();
        let what = [d.maker.as_str(), d.model.as_str()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        self.log(&d.id, if what.is_empty() { "Ajouté au réseau Matter".into() } else { format!("Ajouté au réseau Matter ({what})") });
        self.step(|f| {
            f.step = match children {
                0 => "Ajouté".into(),
                1 => "Ajouté, avec 1 appareil relié".into(),
                n => format!("Ajouté, avec {n} appareils reliés"),
            };
            (f.device, f.name, f.done) = (d.id, d.name, true);
        });
        self.end_adding();
        self.save();
    }

    /// Ajouté, mais muet depuis : il est montré tel quel, et sera lu dès qu'il répondra.
    fn added_silent(&mut self) {
        let Some((node, _)) = self.adding.as_ref().and_then(|a| a.node) else { return };
        let id = self.node(node).map(|n| n.id()).unwrap_or_default();
        self.step(|f| (f.device, f.step, f.done) = (id, "Ajouté, mais il ne répond pas encore".into(), true));
        self.end_adding();
    }

    fn end_adding(&mut self) {
        if let Some(a) = &mut self.adding {
            (a.busy, a.node, a.until) = (false, None, Instant::now());
        }
    }

    fn refused(&mut self, why: Refused) {
        let Some(a) = &mut self.adding else { return };
        // Un fabricant récent peut manquer à une liste déjà ancienne.
        if matches!(why, Refused::Maker) && !a.retried && matches!(self.port, Port::Real(_)) && self.saved.makers.at + FRESH < now() {
            a.retried = true;
            self.step(|f| f.step = "Fabricant inconnu : mise à jour de la liste…".into());
            self.ask_makers();
            return;
        }
        let text = match why {
            Refused::Absent => "Aucun appareil ne répond à ce code. S'il est neuf, ajoute-le d'abord avec l'application de sa marque ou de ton téléphone, puis demande-lui un code de partage : il ne marche que quelques minutes.".into(),
            Refused::Maker => "Son fabricant n'est pas dans le registre Matter : c'est un appareil d'essai, ou une copie.".into(),
            Refused::Other(e) => capital(&format!("{e:#}")),
        };
        let _ = self.news.send(News::Log { warning: true, device: String::new(), text: format!("Ajout impossible : {text}") });
        self.step(|f| (f.step, f.failed) = (text, true));
        self.end_adding();
    }

    fn ask_makers(&self) {
        let done = self.done.clone();
        tokio::spawn(async move { drop(done.send(Done::Makers(trust::download(now()).await))) });
    }

    /// Rouvre le réseau avec la nouvelle liste de fabricants.
    async fn reopen(&mut self) -> Result<()> {
        let trust = trust::trust(&self.saved.makers)?;
        self.ears.clear();
        self.port = Port::Real(Link::open(self.vault.clone(), trust).await?);
        self.outdated = false;
        self.listen_all();
        Ok(())
    }

    async fn makers(&mut self, r: Result<Makers>) {
        match r {
            Ok(m) => {
                self.outdated |= (&m.roots, &m.signers) != (&self.saved.makers.roots, &self.saved.makers.signers);
                self.saved.makers = m;
                self.save();
                let _ = self.news.send(News::Info(self.infos()));
            }
            Err(e) => tracing::debug!("matter : {e:#}"),
        }
        // Un ajout attendait cette liste.
        if self.adding.as_ref().is_some_and(|a| a.retried && a.busy && a.node.is_none()) {
            if !self.outdated {
                return self.refused(Refused::Maker);
            }
            match self.reopen().await {
                Ok(()) => self.look(),
                Err(e) => self.refused(Refused::Other(e)),
            }
        }
    }

    // ---- Suites et demandes ----------------------------------------------------------------------

    async fn finish(&mut self, d: Done) {
        match d {
            Done::Acted { node, expect, reply, end } => {
                if end.is_ok() {
                    if let Some(n) = self.node(node) {
                        n.expect(expect);
                    }
                    self.stale.insert(node);
                    self.save_in(SAVE_LATER);
                }
                let _ = reply.send(end);
            }
            Done::Added(Ok(node)) => self.joined(node),
            Done::Added(Err(why)) => self.refused(why),
            Done::Removed { node, reply, end } => {
                if end.is_ok() {
                    self.ears.remove(&node);
                    if let Some(id) = self.node(node).map(|n| n.id()) {
                        let all: Vec<String> = self.shown.keys().filter(|k| belongs(k, &id)).cloned().collect();
                        for k in all {
                            self.shown.remove(&k);
                            let _ = self.news.send(News::Gone(k));
                        }
                    }
                    self.saved.nodes.retain(|n| n.node != node);
                    self.save();
                }
                let _ = reply.send(end);
            }
            Done::Makers(r) => self.makers(r).await,
        }
    }

    async fn ask(&mut self, ask: Ask, reply: Reply) {
        if let Err((e, reply)) = self.try_ask(ask, reply).await {
            let _ = reply.send(Err(e));
        }
    }

    /// Répond tout de suite, ou confie la réponse à la tâche qui s'en occupe.
    async fn try_ask(&mut self, ask: Ask, reply: Reply) -> std::result::Result<(), (anyhow::Error, Reply)> {
        match ask {
            Ask::Set { device, entity, key, value } => {
                let r = self.find(&device).and_then(|n| {
                    if !n.online {
                        bail!("l'appareil est injoignable");
                    }
                    Ok((n.node, n.plan(&entity, &key, &value)?))
                });
                match r {
                    Ok((node, p)) => self.send(node, Job::Do { steps: p.steps, expect: p.expect, reply }),
                    Err(e) => return Err((e, reply)),
                }
            }
            Ask::Refresh { device } => match self.find(&device).map(|n| (n.node, n.online)) {
                Err(e) => return Err((e, reply)),
                Ok((node, true)) => {
                    self.send(node, Job::Read);
                    let _ = reply.send(Ok(()));
                }
                Ok((node, false)) => {
                    // Il est cherché de nouveau tout de suite, sans attendre le prochain essai.
                    self.listen(node);
                    let _ = reply.send(Ok(()));
                }
            },
            Ask::Forget { device, force } => {
                let (node, name, id) = match self.find(&device) {
                    Ok(n) => (n.node, n.cards().into_iter().next().map(|c| c.name).unwrap_or_default(), n.id()),
                    Err(e) => return Err((e, reply)),
                };
                if device != id {
                    return Err((anyhow!("il vient de « {name} » : retire-le dans l'application de ce pont, ou retire le pont entier"), reply));
                }
                let (port, done) = (self.port.clone(), self.done.clone());
                tokio::spawn(async move {
                    let end = port.remove(node, force).await.map_err(|e| e.context("il n'a pas confirmé son départ"));
                    let _ = done.send(Done::Removed { node, reply, end });
                });
            }
            Ask::Pair { secs: 0, .. } => {
                if let Some(a) = &mut self.adding {
                    a.stop.store(true, Ordering::Relaxed);
                    a.hidden = true;
                }
                self.tell_pairing();
                let _ = reply.send(Ok(()));
            }
            Ask::Pair { secs, code } => {
                let ready = async {
                    let code = clean_code(&code)?;
                    if self.adding.as_ref().is_some_and(|a| a.busy) {
                        bail!("un ajout est déjà en cours : il finit dans un instant");
                    }
                    if self.outdated {
                        self.reopen().await?;
                    }
                    Ok(code)
                };
                match ready.await {
                    Ok(code) => {
                        self.pair(secs, code);
                        let _ = reply.send(Ok(()));
                    }
                    Err(e) => return Err((e, reply)),
                }
            }
            Ask::Reset => {
                let mut all = tokio::task::JoinSet::new();
                for n in &self.saved.nodes {
                    let (port, done, node) = (self.port.clone(), self.done.clone(), n.node);
                    all.spawn(async move {
                        let end = port.remove(node, true).await;
                        let _ = done.send(Done::Removed { node, reply: oneshot::channel().0, end });
                    });
                }
                tokio::spawn(async move {
                    while all.join_next().await.is_some() {}
                    let _ = reply.send(Ok(()));
                });
            }
            Ask::Free { .. } | Ask::Answer { .. } | Ask::Region { .. } => return Err((anyhow!("ce réseau n'en a pas besoin"), reply)),
        }
        Ok(())
    }

    fn send(&self, node: u64, j: Job) {
        if let Some(e) = self.ears.get(&node) {
            let _ = e.jobs.send(j);
        }
    }

    fn find(&self, id: &str) -> Result<&Node> {
        self.saved.nodes.iter().find(|n| belongs(id, &n.id())).ok_or_else(|| anyhow!("appareil inconnu"))
    }
}

/// Est-ce cet appareil, ou l'un de ceux qu'il relie ?
fn belongs(id: &str, node: &str) -> bool {
    id.strip_prefix(node).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

fn new_node(node: u64) -> Node {
    Node { key: format!("{:08x}", rand::random::<u32>()), node, ..Default::default() }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests;
