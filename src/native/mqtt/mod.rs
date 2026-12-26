//! MQTT sans autre logiciel : HomeSmart a son propre serveur MQTT, ou se joint à celui de la maison,
//! et y trouve les appareils qui s'annoncent (Zigbee2MQTT, ESPHome, Tasmota, passerelles…).
//!
//! - `wire` : les messages MQTT 3.1.1 ;
//! - `broker` : le serveur intégré ;
//! - `link` : une connexion à un serveur, chiffrée ou non ;
//! - `discovery` : les annonces des appareils ;
//! - `template` et `words` : lire leurs messages, et les dire en français ;
//! - `device` : un appareil, traduit en tuile et en commandes ;
//! - ici : le fil de tout cela.

use super::{info, Ask, News, PairFound, Pairing, Start};
use crate::ha::{HaDevice, HaInfo};
use anyhow::{anyhow, bail, Context, Result};
use broker::Broker;
use device::Dev;
use discovery::Found;
use link::{Address, Link};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use wire::Publish;

pub mod broker;
pub mod device;
pub mod discovery;
pub mod link;
pub mod sim;
mod template;
pub mod wire;
mod words;

/// Un appareil s'annonce en plusieurs messages ; il est montré quand ils sont passés.
const QUIET: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 400 });
const QUIET_MAX: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 200 });
/// Enregistrement : peu après une nouveauté, plus tard pour de simples mesures.
const SAVE_SOON: Duration = Duration::from_secs(2);
const SAVE_LATER: Duration = Duration::from_secs(300);
/// Au-delà, le serveur MQTT n'est pas celui d'une maison.
const DEVICES: usize = 1_000;

/// Ce que HomeSmart retient, chiffré.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Saved {
    /// Mot de passe du serveur intégré, à donner aux appareils.
    own_password: String,
    /// Serveur de la maison : adresse, mot de passe, empreinte du certificat s'il est fait maison.
    server: String,
    password: String,
    cert: Option<String>,
    devices: Vec<Dev>,
    /// Appareils retirés, qui s'annoncent toujours.
    ignored: BTreeSet<String>,
}

fn now() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

/// Un mot de passe facile à recopier : ni o, ni 0, ni l, ni 1.
fn new_password() -> String {
    use rand::Rng;
    const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut rng = rand::rngs::OsRng;
    (0..4).map(|_| (0..5).map(|_| LETTERS[rng.gen_range(0..LETTERS.len())] as char).collect::<String>()).collect::<Vec<_>>().join("-")
}

/// Le mot de passe du serveur intégré, tel qu'il est gardé.
pub fn own_password(store: &[u8]) -> Option<String> {
    serde_json::from_slice::<Saved>(store).ok().map(|s| s.own_password).filter(|p| !p.is_empty())
}

/// Le serveur intégré en marche ; il s'arrête avec cet objet.
struct Server {
    broker: Broker,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.iter().for_each(|t| t.abort());
        self.broker.close();
    }
}

struct Net {
    saved: Saved,
    server: Option<Server>,
    house: Option<sim::House>,
    link: Link,
    user: String,
    news: mpsc::UnboundedSender<News>,
    /// Sujet → appareils que ses messages concernent.
    routes: HashMap<String, BTreeSet<String>>,
    /// Appareils dont l'annonce vient de changer, et depuis quand.
    fresh: BTreeSet<String>,
    fresh_at: Option<(Instant, Instant)>,
    /// Appareils à montrer de nouveau.
    stale: BTreeSet<String>,
    shown: HashMap<String, HaDevice>,
    tasmota: HashMap<String, (Option<Value>, Option<Value>)>,
    pairing: Option<(Instant, Pairing)>,
    save_at: Option<Instant>,
    clients: usize,
}

pub async fn run(mut start: Start) -> Result<()> {
    let mut saved: Saved = match &start.store {
        Some(b) => serde_json::from_slice(b).context("données MQTT illisibles")?,
        None => Saved::default(),
    };
    let setup = &start.setup;
    let own = setup.sim || setup.port.is_empty();
    let mut house = None;
    let (port, server) = if own {
        if saved.own_password.is_empty() {
            saved.own_password = new_password();
        }
        let broker = Broker::new(&saved.own_password);
        let task = if setup.sim {
            house = Some(sim::House::new(&broker));
            None
        } else {
            let socket = tokio::net::TcpListener::bind(("0.0.0.0", broker::PORT)).await.map_err(|e| match e.kind() {
                std::io::ErrorKind::AddrInUse => anyhow!("un autre serveur MQTT tourne déjà sur cette machine : choisis « Mon serveur MQTT », avec l'adresse 127.0.0.1"),
                _ => anyhow!("le serveur MQTT ne peut pas s'ouvrir sur le port {} : {e}", broker::PORT),
            })?;
            Some(tokio::spawn(broker.clone().listen(socket)))
        };
        (broker.inside(broker::From::Inside), Some(Server { broker, task }))
    } else {
        // Un autre serveur : ni son mot de passe ni son certificat ne valent pour celui-ci.
        if saved.server != setup.port {
            (saved.server, saved.password, saved.cert) = (setup.port.clone(), String::new(), None);
        }
        if !setup.secret.is_empty() {
            saved.password = setup.secret.clone();
        }
        // Sans utilisateur, ce serveur n'en demande pas : un ancien mot de passe ne lui est pas donné.
        if setup.user.is_empty() {
            saved.password.clear();
        }
        // Gardé avant même d'avoir répondu : un redémarrage ne doit pas le redemander.
        let _ = start.news.send(News::Store(serde_json::to_vec(&saved)?));
        let (port, cert) = link::dial(&Address::parse(&setup.port)?, saved.cert.as_deref()).await?;
        saved.cert = cert.or(saved.cert);
        (port, None)
    };
    let (user, password) = if own { (String::new(), String::new()) } else { (setup.user.clone(), saved.password.clone()) };
    let client = format!("homesmart-{:08x}", rand::random::<u32>());
    let (link, mut heard) = Link::open(port, &client, &user, &password).await?;
    let mut net = Net {
        saved,
        server,
        house,
        link,
        user,
        news: start.news.clone(),
        routes: HashMap::new(),
        fresh: BTreeSet::new(),
        fresh_at: None,
        stale: BTreeSet::new(),
        shown: HashMap::new(),
        tasmota: HashMap::new(),
        pairing: None,
        save_at: None,
        clients: 0,
    };
    let _ = net.news.send(News::Ready(net.infos()));
    net.save();
    let known: Vec<String> = net.saved.devices.iter().map(|d| d.key.clone()).collect();
    known.iter().for_each(|k| net.renew(k));
    net.search()?;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let end = loop {
        tokio::select! {
            r = start.asks.recv() => {
                let Some(r) = r else { break Ok(()) };
                let _ = r.reply.send(net.ask(r.ask));
            }
            p = heard.recv() => {
                let Some(p) = p else { break Err(anyhow!("la connexion au serveur MQTT est perdue")) };
                net.hear(p);
                // Une rafale de messages ne redessine la tuile qu'une fois.
                for _ in 0..500 {
                    let Ok(p) = heard.try_recv() else { break };
                    net.hear(p);
                }
                net.show();
            }
            _ = tick.tick() => net.tick(),
        }
    };
    net.save();
    if end.is_ok() {
        net.link.close().await;
    }
    end
}

impl Net {
    fn log(&self, device: &str, text: impl Into<String>) {
        let _ = self.news.send(News::Log { warning: false, device: device.into(), text: text.into() });
    }

    fn infos(&self) -> Vec<HaInfo> {
        let Some(s) = &self.server else {
            let tls = self.saved.server.starts_with("mqtts");
            let mut out = vec![info("Serveur", self.saved.server.clone())];
            if !self.user.is_empty() {
                out.push(info("Utilisateur", self.user.clone()));
            }
            out.push(info("Connexion", if tls { "Chiffrée" } else { "Non chiffrée" }));
            return out;
        };
        let ip = crate::discovery::local_ipv4().map_or("l'adresse de ce serveur".into(), |ip| ip.to_string());
        vec![info("Serveur", "Intégré à HomeSmart"), info("Adresse", ip), info("Port", broker::PORT.to_string()), info("Utilisateur", broker::USER), info("Connectés", s.broker.clients().to_string())]
    }

    fn save(&mut self) {
        self.save_at = None;
        match serde_json::to_vec(&self.saved) {
            Ok(b) => drop(self.news.send(News::Store(b))),
            Err(e) => tracing::warn!("mqtt : {e}"),
        }
    }

    fn save_in(&mut self, d: Duration) {
        let at = Instant::now() + d;
        self.save_at = Some(self.save_at.map_or(at, |old| old.min(at)));
    }

    fn dev(&mut self, key: &str) -> Option<&mut Dev> {
        self.saved.devices.iter_mut().find(|d| d.key == key)
    }

    /// Demande aux appareils de s'annoncer (de nouveau).
    fn search(&self) -> Result<()> {
        let p = discovery::PREFIX;
        self.link.subscribe([format!("{p}/+/+/config"), format!("{p}/+/+/+/config"), format!("{}/#", discovery::TASMOTA)])?;
        self.link.publish(&format!("{p}/status"), "online", 1, false)
    }

    // ---- Messages ------------------------------------------------------------------------------

    fn hear(&mut self, p: Publish) {
        if let Some(rest) = p.topic.strip_prefix(discovery::TASMOTA).and_then(|r| r.strip_prefix('/')) {
            if let Some((mac, what)) = rest.split_once('/') {
                self.tasmota(mac.to_string(), what, &p.payload);
            }
            return;
        }
        if discovery::place(&p.topic).is_some() {
            if p.payload.is_empty() {
                self.withdraw(&p.topic);
            } else if let Some(f) = discovery::home_assistant(&p.topic, &p.payload) {
                self.found(f);
            }
        }
        let Some(keys) = self.routes.get(&p.topic).cloned() else { return };
        for key in keys {
            let Some(d) = self.dev(&key) else { continue };
            let said = d.hear(&p.topic, &p.payload, p.retain, now());
            let id = d.id();
            if let Some(text) = said {
                self.log(&id, text);
            }
            self.stale.insert(key);
            self.save_in(SAVE_LATER);
        }
    }

    fn tasmota(&mut self, mac: String, what: &str, payload: &[u8]) {
        let v = serde_json::from_slice::<Value>(payload).ok().filter(Value::is_object);
        if payload.is_empty() && what == "config" {
            self.tasmota.remove(&mac);
            ["config", "sensors"].iter().for_each(|w| self.withdraw(&format!("{}/{mac}/{w}", discovery::TASMOTA)));
            return;
        }
        if self.tasmota.len() >= DEVICES && !self.tasmota.contains_key(&mac) {
            return;
        }
        let known = self.tasmota.entry(mac.clone()).or_default();
        match what {
            "config" => known.0 = v,
            "sensors" => known.1 = v,
            _ => return,
        }
        let found = known.0.as_ref().and_then(|c| discovery::tasmota(&mac, c, known.1.as_ref()));
        if let Some(f) = found {
            self.found(f);
        }
    }

    /// Un appareil s'annonce.
    fn found(&mut self, f: Found) {
        let key = f.key.clone();
        if self.saved.ignored.contains(&key) {
            return;
        }
        let new = self.dev(&key).is_none();
        if new {
            if self.saved.devices.len() >= DEVICES {
                return;
            }
            self.saved.devices.push(Dev::new(&f));
            if let Some((_, p)) = &mut self.pairing {
                p.found.push(PairFound { device: String::new(), name: f.name.clone(), step: "Se présente".into(), ..Default::default() });
            }
        }
        let changed = self.dev(&key).is_some_and(|d| d.announce(f));
        if changed || new {
            self.renew(&key);
            self.save_in(SAVE_SOON);
        }
    }

    /// Son annonce a changé : ses sujets sont à écouter, et sa tuile à refaire, dès qu'il a fini.
    fn renew(&mut self, key: &str) {
        let at = Instant::now();
        self.fresh.insert(key.to_string());
        self.fresh_at = Some((self.fresh_at.map_or(at, |f| f.0), at));
    }

    fn withdraw(&mut self, from: &str) {
        let keys: Vec<String> = self.saved.devices.iter_mut().filter_map(|d| d.withdraw(from).then(|| d.key.clone())).collect();
        for k in keys {
            self.renew(&k);
            self.save_in(SAVE_SOON);
        }
    }

    // ---- Suite des annonces ----------------------------------------------------------------------

    fn settle(&mut self) {
        self.fresh_at = None;
        let mut topics = BTreeSet::new();
        for key in std::mem::take(&mut self.fresh) {
            self.routes.retain(|_, keys| {
                keys.remove(&key);
                !keys.is_empty()
            });
            let Some(d) = self.dev(&key) else { continue };
            let id = d.id();
            if d.items.is_empty() {
                self.saved.devices.retain(|d| d.key != key);
                self.shown.remove(&key);
                self.log(&id, "Ne s'annonce plus : retiré");
                let _ = self.news.send(News::Gone(id));
                continue;
            }
            let (mine, polls, name) = (d.topics(), d.polls.clone(), d.label.clone());
            for t in mine.iter().filter(|t| !t.contains(['+', '#'])) {
                self.routes.entry(t.clone()).or_default().insert(key.clone());
                topics.insert(t.clone());
            }
            let _ = self.link.subscribe(std::mem::take(&mut topics));
            for (t, p) in polls {
                let _ = self.link.publish(&t, p, 0, false);
            }
            if !self.shown.contains_key(&key) {
                if let Some(f) = self.pairing.as_mut().and_then(|(_, p)| p.found.iter_mut().find(|f| f.device.is_empty() && f.name == name)) {
                    (f.device, f.step, f.done) = (id, "Ajouté".into(), true);
                    self.tell_pairing();
                }
            }
            self.stale.insert(key);
        }
    }

    /// Envoie les fiches qui ont changé.
    fn show(&mut self) {
        for key in std::mem::take(&mut self.stale) {
            if self.fresh.contains(&key) {
                continue;
            }
            let Some(card) = self.dev(&key).map(|d| d.card()) else { continue };
            if self.shown.get(&key) != Some(&card) {
                self.shown.insert(key, card.clone());
                let _ = self.news.send(News::Device(Box::new(card)));
            }
        }
    }

    fn tick(&mut self) {
        if self.fresh_at.is_some_and(|(first, last)| last.elapsed() > QUIET || first.elapsed() > QUIET_MAX) {
            self.settle();
        }
        let t = now();
        for d in &mut self.saved.devices {
            if d.expire(t) {
                self.stale.insert(d.key.clone());
            }
        }
        self.show();
        if let Some((until, p)) = &mut self.pairing {
            let left = until.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u32;
            if left != p.left {
                p.left = left;
                self.tell_pairing();
            }
            if left == 0 {
                self.pairing = None;
            }
        }
        let clients = self.server.as_ref().map_or(0, |s| s.broker.clients());
        if clients != self.clients {
            self.clients = clients;
            let _ = self.news.send(News::Info(self.infos()));
        }
        if self.save_at.is_some_and(|at| at <= Instant::now()) {
            self.save();
        }
    }

    fn tell_pairing(&self) {
        let _ = self.news.send(News::Pairing(self.pairing.as_ref().map(|(_, p)| p.clone())));
    }

    // ---- Demandes --------------------------------------------------------------------------------

    fn ask(&mut self, ask: Ask) -> Result<()> {
        match ask {
            Ask::Set { device, entity, key, value } => {
                let k = self.key(&device)?;
                let d = self.dev(&k).ok_or_else(|| anyhow!("appareil inconnu"))?;
                if !d.reachable(&entity) {
                    bail!("l'appareil est injoignable");
                }
                let out = d.plan(&entity, &key, &value, now())?;
                for o in out {
                    self.link.publish(&o.topic, o.payload, o.qos, o.retain)?;
                }
                self.stale.insert(k);
                self.save_in(SAVE_LATER);
                self.show();
                Ok(())
            }
            Ask::Refresh { device } => {
                let k = self.key(&device)?;
                self.renew(&k);
                Ok(())
            }
            Ask::Forget { device, .. } => {
                let k = self.key(&device)?;
                let Some(n) = self.saved.devices.iter().position(|d| d.key == k) else { bail!("appareil inconnu") };
                let d = self.saved.devices.remove(n);
                // Chez nous, son annonce part avec lui. Sur le serveur de la maison, d'autres logiciels
                // peuvent s'en servir : elle y reste, et HomeSmart l'ignore.
                if self.server.is_some() {
                    for from in d.items.iter().map(|i| i.from.as_str()).collect::<HashSet<_>>() {
                        self.link.publish(from, "", 1, true)?;
                    }
                }
                self.tasmota.retain(|mac, _| discovery::slug(mac) != k);
                self.routes.retain(|_, keys| {
                    keys.remove(&k);
                    !keys.is_empty()
                });
                self.shown.remove(&k);
                self.stale.remove(&k);
                self.fresh.remove(&k);
                self.saved.ignored.insert(k);
                self.save();
                Ok(())
            }
            Ask::Pair { secs: 0, .. } => {
                if let Some((until, _)) = &mut self.pairing {
                    *until = Instant::now();
                }
                Ok(())
            }
            Ask::Pair { secs, .. } => {
                self.pairing = Some((Instant::now() + Duration::from_secs(secs.into()), Pairing { left: secs, ..Default::default() }));
                self.tell_pairing();
                self.saved.ignored.clear();
                self.save_in(SAVE_SOON);
                self.house.iter().for_each(sim::House::search);
                self.search()
            }
            Ask::Free { .. } | Ask::Answer { .. } | Ask::Region { .. } | Ask::Reset => bail!("ce réseau n'en a pas besoin"),
        }
    }

    fn key(&self, id: &str) -> Result<String> {
        self.saved.devices.iter().find(|d| d.id() == id).map(|d| d.key.clone()).ok_or_else(|| anyhow!("appareil inconnu"))
    }
}

#[cfg(test)]
mod tests;
