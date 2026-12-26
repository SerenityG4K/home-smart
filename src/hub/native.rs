//! Protocoles natifs dans le hub : une tâche par protocole activé, relancée après une panne ;
//! ajout, retrait et remise à neuf (`crate::native` parle au matériel ; les appareils sont dans
//! `things`).
//!
//! Au journal, avec leur origine : protocole activé, déplacé ou retiré, ajout d'appareils ouvert ou
//! fermé, appareils ajoutés et oubliés, pannes et retours du réseau.

use super::{Event, Hub, Level, Source};
use crate::ha::HaState;
use crate::native::{self, mqtt, port, Access, Ask, NativeView, News, Pairing, Protocol, Request, Setup, Start};
use crate::{journal, protect};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Une commande peut attendre un appareil lent, essais compris.
const ANSWER: Duration = Duration::from_secs(45);
/// Attente avant de rouvrir une clé perdue : on la rebranche souvent aussitôt.
const RETRY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
const RETRY_MAX: Duration = Duration::from_secs(60);
/// Durée de l'ajout d'appareils, au plus (la limite du Zigbee).
const PAIR_MAX: u32 = 254;
/// Temps laissé aux appareils Matter pour oublier HomeSmart quand on retire leur réseau.
const LEAVING: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(super) struct NativeHub {
    links: BTreeMap<Protocol, Link>,
}

#[derive(Default)]
struct Link {
    view: Option<NativeView>,
    asks: Option<mpsc::UnboundedSender<Request>>,
    task: Option<JoinHandle<()>>,
    /// Numéro du démarrage en cours : un ancien suivi se reconnaît et se tait.
    run: u64,
    /// Dernière panne dite au journal.
    told: Option<String>,
}

impl Hub {
    // ---- Lecture -----------------------------------------------------------------------------

    /// Tous les protocoles, activés ou non.
    pub fn native(&self) -> Vec<NativeView> {
        let s = self.native.lock().unwrap();
        Protocol::ALL
            .into_iter()
            .map(|p| {
                let mut v = s.links.get(&p).and_then(|l| l.view.clone()).unwrap_or_else(|| NativeView::absent(p));
                v.devices = self.things_of(p.prefix()).len();
                v.regions = if v.region().is_some() { native::zwave::regions() } else { Vec::new() };
                v
            })
            .collect()
    }

    /// Clés branchées au serveur.
    pub async fn native_ports(&self) -> Result<Vec<port::PortInfo>> {
        Ok(tokio::task::spawn_blocking(port::list).await?)
    }

    fn native_changed(&self, p: Protocol) {
        self.emit(Event::Device(p.id().into()));
    }

    fn native_setup(&self, p: Protocol) -> Option<Setup> {
        self.config.lock().unwrap().native.links.get(&p).cloned()
    }

    // ---- Vie d'un protocole --------------------------------------------------------------------

    pub(super) fn start_native(self: &Arc<Self>) {
        let all: Vec<Protocol> = self.config.lock().unwrap().native.links.keys().copied().collect();
        all.into_iter().for_each(|p| self.start_link(p, String::new()));
    }

    /// `secret` : le mot de passe donné à l'instant ; le pilote le garde, chiffré.
    fn start_link(self: &Arc<Self>, p: Protocol, secret: String) {
        let Some(setup) = self.native_setup(p).map(|s| Setup { secret, ..s }) else { return };
        {
            let mut s = self.native.lock().unwrap();
            let l = s.links.entry(p).or_default();
            l.run += 1;
            l.told = None;
            l.view = Some(NativeView { state: HaState::Starting, port: setup.port.clone(), user: setup.user.clone(), ..NativeView::absent(p) });
            l.task = Some(tokio::spawn(journal::ACTOR.scope(journal::current_actor(), supervise(self.clone(), p, l.run, setup))));
        }
        self.native_changed(p);
    }

    async fn stop_link(&self, p: Protocol) {
        let task = {
            let mut s = self.native.lock().unwrap();
            let Some(l) = s.links.get_mut(&p) else { return };
            l.run += 1;
            // Sans demandes à venir, le pilote enregistre et rend la clé.
            l.asks = None;
            l.task.take()
        };
        if let Some(mut t) = task {
            if tokio::time::timeout(Duration::from_secs(8), &mut t).await.is_err() {
                t.abort();
            }
        }
        self.things_offline(p.prefix());
    }

    pub async fn stop_native(&self) {
        let all: Vec<Protocol> = self.native.lock().unwrap().links.keys().copied().collect();
        futures::future::join_all(all.into_iter().map(|p| self.stop_link(p))).await;
    }

    /// Active un protocole, ou change la clé qu'il utilise. Un réseau déjà présent sur la clé est
    /// repris tel quel.
    pub async fn native_start(self: &Arc<Self>, p: Protocol, mut setup: Setup, source: Source) -> Result<()> {
        if p.needs_stick() {
            setup.port = port::clean(&setup.port)?;
            let taken = self.config.lock().unwrap().native.links.iter().find(|(q, s)| **q != p && s.port == setup.port).map(|(q, _)| q.name());
            if let Some(other) = taken {
                bail!("cette clé sert déjà au réseau {other}");
            }
        }
        let secret = std::mem::take(&mut setup.secret);
        setup.user = setup.user.trim().to_string();
        if p == Protocol::Mqtt && !setup.port.trim().is_empty() {
            setup.port = mqtt::link::Address::parse(&setup.port)?.text();
        } else {
            setup.user.clear();
        }
        if setup.user.chars().any(char::is_control) || setup.user.len() > 200 || secret.len() > 500 {
            bail!("utilisateur ou mot de passe illisible");
        }
        let before = self.native_setup(p);
        // Seule la démo simule une clé ; un client ne peut pas le demander.
        setup.sim = before.as_ref().is_some_and(|b| b.sim);
        self.stop_link(p).await;
        self.config.lock().unwrap().native.links.insert(p, setup.clone());
        self.persist();
        let on = if setup.port.is_empty() { String::new() } else { format!(" sur {}", setup.port) };
        let text = match before {
            None => format!("Réseau activé{on}"),
            Some(b) if b != setup => format!("Réseau déplacé{on}"),
            Some(_) => "Réseau relancé".into(),
        };
        self.log(Level::Info, source, p.id(), text);
        self.start_link(p, secret);
        Ok(())
    }

    /// De quoi connecter un appareil au serveur MQTT intégré, mot de passe compris.
    pub async fn native_access(&self, p: Protocol, source: Source) -> Result<Access> {
        let setup = self.native_setup(p).filter(|s| p == Protocol::Mqtt && s.port.is_empty());
        setup.ok_or_else(|| anyhow!("le serveur MQTT de HomeSmart n'est pas en marche"))?;
        let path = native::store_path(&self.config_path, p);
        let kept = tokio::task::spawn_blocking(move || protect::read_file(&path, p.id())).await??;
        let password = kept.and_then(|(plain, _)| mqtt::own_password(&plain)).ok_or_else(|| anyhow!("le serveur MQTT démarre"))?;
        self.log(Level::Info, source, p.id(), "Mot de passe du serveur MQTT affiché");
        let host = crate::discovery::local_ipv4().map(|ip| ip.to_string()).unwrap_or_default();
        Ok(Access { host, port: mqtt::broker::PORT, user: mqtt::broker::USER.into(), password })
    }

    /// Retire un protocole : ses appareils, leurs réglages et leurs programmes. Le réseau, lui, reste
    /// sur la clé : la rebrancher ailleurs, ou la remettre, le retrouve.
    pub async fn native_remove(self: &Arc<Self>, p: Protocol, source: Source) -> Result<()> {
        if self.native_setup(p).is_none() {
            bail!("ce réseau n'est pas activé");
        }
        if p.needs_code() {
            // Le réseau n'existe que par ses clés, ici : ceux qui répondent l'oublient aussi.
            let _ = tokio::time::timeout(LEAVING, self.native_ask(p, Ask::Reset)).await;
        }
        self.stop_link(p).await;
        self.native.lock().unwrap().links.remove(&p);
        let devices = self.things_of(p.prefix());
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.native.links.remove(&p);
            cfg.native.devices.retain(|id, _| Protocol::of(id) != Some(p));
            cfg.schedules.retain(|s| Protocol::of(&s.device) != Some(p));
            cfg.scenarios.retain(|s| Protocol::of(&s.device) != Some(p));
        }
        self.persist();
        devices.iter().for_each(|id| self.thing_gone(id));
        self.emit(Event::Schedules);
        self.log(Level::Info, source, p.id(), format!("Réseau retiré : {} appareil(s) oubliés, avec leurs programmes", devices.len()));
        self.native_changed(p);
        let path = native::store_path(&self.config_path, p);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("suppression de {}", path.display())),
            _ => Ok(()),
        }
    }

    // ---- Demandes ------------------------------------------------------------------------------

    pub(super) async fn native_ask(&self, p: Protocol, ask: Ask) -> Result<()> {
        let tx = {
            let s = self.native.lock().unwrap();
            let l = s.links.get(&p).ok_or_else(|| anyhow!("le réseau {} n'est pas activé", p.name()))?;
            match (&l.asks, l.view.as_ref().map(|v| v.state)) {
                (Some(tx), Some(HaState::Ready)) => tx.clone(),
                (_, Some(HaState::Starting)) => bail!("le réseau {} démarre", p.name()),
                _ => bail!("le réseau {} ne marche pas", p.name()),
            }
        };
        native::ask(&tx, ask, ANSWER).await
    }

    /// Ouvre le réseau aux nouveaux appareils pendant `secs` secondes ; 0 : le referme. `code` : celui
    /// de l'appareil, quand le protocole en demande un.
    pub async fn native_pair(&self, p: Protocol, secs: u32, code: String, source: Source) -> Result<()> {
        let secs = secs.min(PAIR_MAX);
        let r = self.native_ask(p, Ask::Pair { secs, code }).await;
        let what = if secs == 0 { "Ajout d'appareils arrêté".to_string() } else if p.needs_code() { "Ajout d'un appareil lancé avec son code de partage".to_string() } else { format!("Ajout d'appareils ouvert pour {}", crate::kinds::fmt_secs(secs.into())) };
        self.ha_note(source, p.id(), what, &r);
        r
    }

    /// Libère un appareil resté lié à un autre réseau, pour pouvoir l'ajouter ; il part dès qu'on
    /// appuie sur son bouton.
    pub async fn native_free(&self, p: Protocol, secs: u32, source: Source) -> Result<()> {
        let secs = secs.clamp(10, PAIR_MAX);
        let r = self.native_ask(p, Ask::Free { secs }).await;
        self.ha_note(source, p.id(), format!("Retrait d'un appareil d'un autre réseau, ouvert pour {}", crate::kinds::fmt_secs(secs.into())), &r);
        r
    }

    /// Réponse à une question de l'ajout ; elle peut contenir un code : le journal ne la répète pas.
    pub async fn native_answer(&self, p: Protocol, text: String, source: Source) -> Result<()> {
        let r = self.native_ask(p, Ask::Answer { text }).await;
        self.ha_note(source, p.id(), "Réponse donnée pour l'ajout d'un appareil".into(), &r);
        r
    }

    /// Oublie un appareil ; `force` : même s'il ne répond pas.
    pub async fn native_forget(&self, id: &str, force: bool, source: Source) -> Result<()> {
        let p = Protocol::of(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        let name = self.ha_name(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        // Les appareils d'un pont partent avec lui.
        let mut gone = self.things_of(p.prefix());
        gone.retain(|g| g == id || Protocol::bridge_of(g) == Some(id));
        let r = self.native_ask(p, Ask::Forget { device: id.into(), force }).await;
        let what = match gone.len() {
            0 | 1 => format!("« {name} » retiré du réseau"),
            n => format!("« {name} » retiré du réseau, avec ses {} appareil(s)", n - 1),
        };
        self.ha_note(source, p.id(), what, &r);
        r?;
        gone.iter().for_each(|g| self.thing_gone(g));
        self.forget_things(&gone);
        Ok(())
    }

    /// Change la région radio de la clé ; le réseau reprend tout seul, avec ses appareils.
    pub async fn native_region(&self, p: Protocol, region: String, source: Source) -> Result<()> {
        let r = self.native_ask(p, Ask::Region { region: region.clone() }).await;
        self.ha_note(source, p.id(), format!("Région radio de la clé réglée sur « {region} »"), &r);
        r
    }

    /// Repart d'un réseau neuf : tous les appareils sont à ajouter de nouveau.
    pub async fn native_reset(&self, p: Protocol, source: Source) -> Result<()> {
        let ids = self.things_of(p.prefix());
        let r = self.native_ask(p, Ask::Reset).await;
        self.ha_note(source, p.id(), format!("Nouveau réseau créé, {} appareil(s) oubliés", ids.len()), &r);
        r?;
        ids.iter().for_each(|id| self.thing_gone(id));
        self.forget_things(&ids);
        Ok(())
    }

    // ---- Nouvelles du pilote -------------------------------------------------------------------

    /// Change l'état affiché, si ce démarrage est toujours le bon.
    fn native_view(&self, p: Protocol, run: u64, f: impl FnOnce(&mut Link, &mut NativeView)) -> bool {
        {
            let mut s = self.native.lock().unwrap();
            let Some(l) = s.links.get_mut(&p).filter(|l| l.run == run) else { return false };
            let mut v = l.view.take().unwrap_or_else(|| NativeView::absent(p));
            f(l, &mut v);
            l.view = Some(v);
        }
        self.native_changed(p);
        true
    }

    fn native_current(&self, p: Protocol, run: u64) -> bool {
        self.native.lock().unwrap().links.get(&p).is_some_and(|l| l.run == run)
    }

    async fn native_news(self: &Arc<Self>, p: Protocol, run: u64, n: News) {
        match n {
            // Enregistré même pendant l'arrêt : c'est là que part la dernière copie.
            News::Store(data) => {
                let path = native::store_path(&self.config_path, p);
                let r = tokio::task::spawn_blocking(move || protect::write_file(&path, p.id(), &data).map(drop)).await;
                if let Err(e) = r.map_err(anyhow::Error::from).and_then(|r| r) {
                    self.log_keyed(Level::Warning, Source::System, p.id(), &format!("{}-store", p.id()), format!("Données du réseau non enregistrées : {e:#}"));
                }
            }
            _ if !self.native_current(p, run) => {}
            News::Ready(info) => {
                let mut back = false;
                self.native_view(p, run, |l, v| {
                    back = l.told.take().is_some();
                    (v.state, v.error, v.info) = (HaState::Ready, None, info);
                });
                if back {
                    self.log(Level::Info, Source::System, p.id(), "Réseau de nouveau en marche");
                }
            }
            News::Info(info) => drop(self.native_view(p, run, |_, v| v.info = info)),
            News::Pairing(x) => drop(self.native_view(p, run, |_, v| v.pairing = x)),
            News::Device(d) => self.ha_take(*d, move |hub| hub.native.lock().unwrap().links.get(&p).is_some_and(|l| l.run == run && l.view.as_ref().is_some_and(|v| v.state == HaState::Ready))),
            News::Gone(id) => self.thing_gone(&id),
            News::Log { warning, device, text } => {
                let (source, id) = if device.is_empty() { (Source::System, p.id().to_string()) } else { (Source::Device, device) };
                self.log(if warning { Level::Warning } else { Level::Info }, source, &id, text);
            }
        }
    }
}

/// Fait tourner un protocole, et le relance après une panne (clé débranchée, pont redémarré).
async fn supervise(hub: Arc<Hub>, p: Protocol, run: u64, setup: Setup) {
    let mut wait = RETRY;
    loop {
        let started = Instant::now();
        let (asks_tx, asks) = mpsc::unbounded_channel();
        let (news, mut heard) = mpsc::unbounded_channel();
        let path = native::store_path(&hub.config_path, p);
        let help = || format!("lecture de {} ; s'il vient d'un autre compte ou d'un autre PC, renomme-le pour repartir sans lui", path.display());
        let kept = protect::read_file(&path, p.id()).with_context(help).map(|k| k.map(|(plain, _)| plain));
        let end = match kept {
            Err(e) => Err(e),
            Ok(store) => {
                if !hub.native_view(p, run, |l, _| l.asks = Some(asks_tx)) {
                    return;
                }
                let driver = tokio::spawn(native::run(p, Start { setup: setup.clone(), store, news, asks }));
                while let Some(n) = heard.recv().await {
                    hub.native_news(p, run, n).await;
                }
                driver.await.unwrap_or_else(|e| Err(anyhow!("arrêt imprévu ({e})")))
            }
        };
        if !hub.native_current(p, run) {
            return;
        }
        let why = end.err().map(|e| format!("{e:#}")).unwrap_or_else(|| "arrêt sans explication".into());
        let mut new = false;
        hub.native_view(p, run, |l, v| {
            new = l.told.as_ref() != Some(&why);
            l.told = Some(why.clone());
            l.asks = None;
            (v.state, v.error, v.pairing) = (HaState::Failed, Some(why.clone()), None::<Pairing>);
        });
        hub.things_offline(p.prefix());
        // La même panne ne se répète pas au journal à chaque nouvel essai.
        if new {
            hub.log(Level::Warning, Source::System, p.id(), format!("Réseau arrêté : {why}"));
        }
        if started.elapsed() > Duration::from_secs(600) {
            wait = RETRY;
        }
        tokio::time::sleep(wait).await;
        if !hub.native_current(p, run) {
            return;
        }
        wait = (wait * 2).min(RETRY_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::ha::HaPrefs;
    use serde_json::json;

    const LAMP: &str = "zb-00a4c13800001a01";
    const VALVE: &str = "zb-00a4c13800001a05";
    const PLUG: &str = "zb-00a4c13800001a07";

    fn start(name: &str, native: native::NativeConfig) -> Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("homesmart-hub-native-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("homesmart.json");
        Config { native, ..Default::default() }.save(&path).unwrap();
        let hub = Hub::new(path).unwrap();
        hub.start_native();
        hub
    }

    fn view(hub: &Hub, p: Protocol) -> NativeView {
        hub.native().into_iter().find(|v| v.protocol == p).unwrap()
    }

    fn lines(hub: &Hub) -> Vec<String> {
        hub.alerts(200).iter().map(|a| format!("[{:?}] {} : {}", a.source, a.device_name, a.message)).collect()
    }

    async fn until(hub: &Hub, what: &str, pred: impl Fn(&Hub) -> bool) {
        let t0 = Instant::now();
        while !pred(hub) {
            assert!(t0.elapsed() < Duration::from_secs(12), "{what} : délai dépassé ; {:?} ; journal : {:#?}", hub.native(), lines(hub));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn a_zigbee_house_is_driven_and_logged() {
        let demo = native::demo_config();
        let zigbee = native::NativeConfig { links: demo.links.into_iter().filter(|(p, _)| *p == Protocol::Zigbee).collect(), devices: demo.devices.into_iter().filter(|(id, _)| Protocol::of(id) == Some(Protocol::Zigbee)).collect() };
        let hub = start("maison", zigbee);
        let p = Protocol::Zigbee;
        until(&hub, "réseau prêt", |h| view(h, p).state == HaState::Ready && h.ha_device(LAMP).is_some_and(|d| d.on == Some(true)) && h.ha_device(VALVE).is_some_and(|d| d.on.is_some())).await;
        let lamp = hub.ha_device(LAMP).unwrap();
        assert_eq!((lamp.name.as_str(), lamp.room.as_deref(), lamp.integration.as_str()), ("Lampe de lecture", Some("Salon"), "Zigbee"));

        // Commandes : parties, et au journal avec leur origine.
        assert_eq!(hub.ha_set(LAMP, "light.1", "brightness", json!(30), false, Source::User).await.unwrap(), None);
        hub.power(LAMP, false, None, Source::Schedule).await.unwrap();
        until(&hub, "éteinte", |h| h.ha_device(LAMP).unwrap().on == Some(false)).await;
        for t in ["[User] Lampe de lecture : Luminosité : 30 %", "[Schedule] Lampe de lecture : Éteint"] {
            assert!(lines(&hub).iter().any(|l| l == t), "{t} : {:#?}", lines(&hub));
        }
        // Le chauffage demande confirmation, comme partout.
        assert_eq!(hub.ha_power(VALVE, false, false, Source::User).await.unwrap(), None);
        until(&hub, "radiateur éteint", |h| h.ha_device(VALVE).unwrap().on == Some(false)).await;
        assert_eq!(hub.ha_power(VALVE, true, false, Source::User).await.unwrap().as_deref(), Some("Allumer « Radiateur du bureau » ?"));

        // Une prise s'ajoute pendant que le réseau est ouvert.
        hub.native_pair(p, 9999, String::new(), Source::User).await.unwrap();
        until(&hub, "prise ajoutée", |h| view(h, p).pairing.is_some_and(|x| x.found.iter().any(|f| f.done && f.device == PLUG))).await;
        assert!(view(&hub, p).pairing.unwrap().left <= PAIR_MAX);
        hub.ha_prefs(PLUG, HaPrefs { name: Some("Prise du PC".into()), confirm_off: Some(true), ..Default::default() }, Source::User).unwrap();
        assert_eq!(hub.ha_power(PLUG, false, false, Source::User).await.unwrap().as_deref(), Some("Éteindre « Prise du PC » ?"));
        hub.native_pair(p, 0, String::new(), Source::User).await.unwrap();
        until(&hub, "refermé", |h| view(h, p).pairing.is_none_or(|x| x.left == 0)).await;

        // Retirée : elle quitte le réseau, avec ses réglages.
        hub.native_forget(PLUG, false, Source::User).await.unwrap();
        assert!(hub.ha_device(PLUG).is_none() && !hub.config.lock().unwrap().native.devices.contains_key(PLUG));
        for t in ["Ajout d'appareils ouvert pour", "Ajouté au réseau Zigbee", "Ajout d'appareils arrêté", "« Prise du PC » retiré du réseau"] {
            assert!(lines(&hub).iter().any(|l| l.contains(t)), "{t} : {:#?}", lines(&hub));
        }

        // Arrêt propre, puis relance : tout est encore là, sans attendre que les appareils parlent.
        hub.stop_native().await;
        assert!(!hub.ha_device(LAMP).unwrap().online);
        assert!(protect::read_file(&native::store_path(&hub.config_path, p), p.id()).unwrap().is_some());
        hub.native_start(p, Setup::default(), Source::User).await.unwrap_err();
        hub.native_remove(p, Source::User).await.unwrap();
        assert!(hub.ha_devices().is_empty() && hub.config.lock().unwrap().native.is_empty());
        assert!(!native::store_path(&hub.config_path, p).exists());
        assert_eq!(view(&hub, p).state, HaState::Absent);
    }

    #[tokio::test]
    async fn matter_devices_join_with_a_code_and_leave_with_their_bridge() {
        let demo = native::demo_config();
        let p = Protocol::Matter;
        let matter = native::NativeConfig { links: demo.links.into_iter().filter(|(k, _)| *k == p).collect(), devices: demo.devices.into_iter().filter(|(id, _)| Protocol::of(id) == Some(p)).collect() };
        let hub = start("matter", matter);
        until(&hub, "réseau prêt", |h| view(h, p).devices == 6 && h.ha_devices().iter().all(|d| d.online)).await;
        let bridge = hub.ha_devices().into_iter().find(|d| d.name == "Pont du salon").unwrap().id;
        let children: Vec<String> = hub.ha_devices().into_iter().map(|d| d.id).filter(|id| Protocol::bridge_of(id) == Some(&bridge)).collect();
        assert_eq!(children.len(), 3);
        // Un appareil du pont ne part pas seul ; le pont part avec eux, et leurs réglages aussi.
        let e = hub.native_forget(&children[0], false, Source::User).await.unwrap_err();
        assert!(format!("{e:#}").contains("Pont"), "{e:#}");
        assert!(hub.ha_device(&children[0]).is_some());
        hub.native_forget(&bridge, false, Source::User).await.unwrap();
        assert_eq!(hub.ha_devices().len(), 2);
        assert!(hub.config.lock().unwrap().native.devices.keys().all(|id| *id != bridge && !children.contains(id)));

        // Le code n'est écrit nulle part ; un code faux se dit tout de suite.
        assert!(hub.native_pair(p, 60, "123".into(), Source::User).await.is_err());
        hub.native_pair(p, 60, native::DEMO_CODE.into(), Source::User).await.unwrap();
        until(&hub, "ajouté", |h| view(h, p).pairing.is_some_and(|x| x.found.iter().any(|f| f.done)) && h.ha_devices().len() == 3).await;
        for t in ["« Pont du salon » retiré du réseau, avec ses 3 appareil(s)", "lancé avec son code de partage", "Ajouté au réseau Matter"] {
            assert!(lines(&hub).iter().any(|l| l.contains(t)), "{t} : {:#?}", lines(&hub));
        }
        assert!(!format!("{:?} {:?}", lines(&hub), hub.native()).contains(native::DEMO_CODE));

        // Retirer le réseau : les appareils l'oublient, ses clés sont effacées.
        hub.native_remove(p, Source::User).await.unwrap();
        assert!(hub.ha_devices().is_empty() && !native::store_path(&hub.config_path, p).exists());
    }

    #[tokio::test]
    async fn a_missing_stick_is_said_once_and_retried() {
        let hub = start("absente", Default::default());
        let p = Protocol::Zigbee;
        assert_eq!(view(&hub, p).state, HaState::Absent);
        assert!(hub.native_pair(p, 60, String::new(), Source::User).await.is_err());
        // Ni un fichier du serveur, ni une clé simulée : un client ne choisit qu'un port ou une adresse.
        assert!(hub.native_start(p, Setup { port: "/etc/passwd".into(), ..Default::default() }, Source::User).await.is_err());
        assert!(hub.native_start(p, Setup { sim: true, ..Default::default() }, Source::User).await.is_err());
        // Un pont réseau qui refuse.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        hub.native_start(p, Setup { port: format!("tcp://127.0.0.1:{free}"), sim: true, ..Default::default() }, Source::User).await.unwrap();
        assert!(!hub.native_setup(p).unwrap().sim);
        until(&hub, "panne dite", |h| view(h, p).state == HaState::Failed).await;
        assert!(view(&hub, p).error.unwrap().contains("pont réseau"));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(lines(&hub).iter().filter(|l| l.contains("Réseau arrêté")).count(), 1, "{:#?}", lines(&hub));
        hub.stop_native().await;
    }

    #[tokio::test]
    async fn mqtt_passwords_stay_out_of_the_configuration() {
        let p = Protocol::Mqtt;
        let hub = start("mqtt", native::NativeConfig { links: BTreeMap::from([(p, Setup { sim: true, ..Default::default() })]), ..Default::default() });
        until(&hub, "prise trouvée", |h| h.ha_device("mq-dc4f22000002").is_some_and(|d| d.on == Some(true))).await;
        // Le mot de passe du serveur intégré se demande, et cela se note.
        assert!(!serde_json::to_string(&hub.native()).unwrap().contains("password"));
        let a = hub.native_access(p, Source::User).await.unwrap();
        assert_eq!((a.port, a.user.as_str(), a.password.len()), (1883, "homesmart", 23));
        assert!(lines(&hub).iter().any(|l| l == "[User] MQTT : Mot de passe du serveur MQTT affiché"), "{:#?}", lines(&hub));
        assert!(hub.native_access(Protocol::Zigbee, Source::User).await.is_err());

        // Un autre serveur : son mot de passe va dans le fichier chiffré, pas dans la configuration.
        for port in ["http://nas", "mqtt://moi:sesame@nas"] {
            assert!(hub.native_start(p, Setup { port: port.into(), ..Default::default() }, Source::User).await.is_err());
        }
        hub.stop_native().await;
        hub.config.lock().unwrap().native.links.get_mut(&p).unwrap().sim = false;
        hub.native_start(p, Setup { port: "127.0.0.1:1".into(), user: " moi ".into(), secret: "sesame-ouvre-toi".into(), ..Default::default() }, Source::User).await.unwrap();
        until(&hub, "panne dite", |h| view(h, p).state == HaState::Failed).await;
        let v = view(&hub, p);
        assert_eq!((v.port.as_str(), v.user.as_str()), ("mqtt://127.0.0.1:1", "moi"));
        assert!(!std::fs::read_to_string(&hub.config_path).unwrap().contains("sesame"));
        let secrets = native::stored_secrets(&hub.config_path).unwrap();
        assert!(secrets.contains(&("sesame-ouvre-toi".into(), "MQTT".into())), "{} secrets", secrets.len());
        assert!(!lines(&hub).iter().any(|l| l.contains("sesame")));
        hub.stop_native().await;
    }
}
