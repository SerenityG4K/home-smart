//! Appareils décrits par le modèle commun (`HaDevice`) : ceux des intégrations Home Assistant et ceux
//! des protocoles natifs (Zigbee…). Lecture, commandes, réglages et journal sont les mêmes ; seul le
//! chemin de la commande change.
//!
//! Les protections sont ici, pas dans les clients : une commande qui demande confirmation (chauffage,
//! serrure, prise d'un PC…) est refusée tant que le client ne dit pas avoir posé la question.

use super::{Event, Hub, Level, Source, HA_ID};
use crate::config::Config;
use crate::ha::{self, HaDevice, HaPrefs};
use crate::native::{Ask, Protocol};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Une commande envoyée ici explique les changements qui suivent pendant :
const OWN: Duration = Duration::from_secs(20);
/// Appareil muet pendant ce temps : on le dit.
const SILENT_AFTER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 120 });

#[derive(Default)]
pub(super) struct Things {
    devices: BTreeMap<String, HaDevice>,
    /// Dernière commande envoyée d'ici à chaque appareil.
    sent: HashMap<String, Instant>,
    /// Appareils muets, déjà dits.
    silent: HashSet<String>,
}

/// Réglages HomeSmart de cet appareil.
fn prefs<'a>(cfg: &'a Config, id: &str) -> Option<&'a HaPrefs> {
    match Protocol::of(id) {
        Some(_) => cfg.native.devices.get(id),
        None => cfg.ha.as_ref()?.devices.get(id),
    }
}

impl Hub {
    // ---- Lecture -----------------------------------------------------------------------------

    pub fn ha_devices(&self) -> Vec<HaDevice> {
        let cfg = self.config.lock().unwrap();
        let mut out: Vec<HaDevice> = self.things.lock().unwrap().devices.values().map(|d| d.clone().with_prefs(prefs(&cfg, &d.id))).collect();
        out.sort_by_key(|d| (d.name.to_lowercase(), d.id.clone()));
        out
    }

    pub fn ha_device(&self, id: &str) -> Option<HaDevice> {
        let cfg = self.config.lock().unwrap();
        let d = self.things.lock().unwrap().devices.get(id).cloned()?;
        Some(d.with_prefs(prefs(&cfg, id)))
    }

    pub(super) fn ha_name(&self, id: &str) -> Option<String> {
        if id == HA_ID {
            return Some("Intégrations".into());
        }
        if let Some(p) = Protocol::ALL.into_iter().find(|p| p.id() == id) {
            return Some(p.name().into());
        }
        if !ha::is_id(id) {
            return None;
        }
        let named = prefs(&self.config.lock().unwrap(), id).and_then(|p| p.name.clone());
        named.or_else(|| self.things.lock().unwrap().devices.get(id).map(|d| d.name.clone()))
    }

    /// Un programme ou un scénario peut-il le commander ?
    pub(super) fn ha_can_power(&self, id: &str) -> bool {
        ha::is_id(id) && self.ha_device(id).is_some_and(|d| d.can_power())
    }

    // ---- Tenue à jour ------------------------------------------------------------------------

    /// Identifiants des appareils qui commencent par `prefix`.
    pub(super) fn things_of(&self, prefix: &str) -> Vec<String> {
        self.things.lock().unwrap().devices.keys().filter(|id| id.starts_with(prefix)).cloned().collect()
    }

    /// Leur source est arrêtée : on ne sait plus rien d'eux.
    pub(super) fn things_offline(&self, prefix: &str) {
        self.things.lock().unwrap().devices.values_mut().filter(|d| d.id.starts_with(prefix)).for_each(|d| d.online = false);
    }

    pub(super) fn thing_gone(&self, id: &str) {
        let known = {
            let mut s = self.things.lock().unwrap();
            s.silent.remove(id);
            s.sent.remove(id);
            s.devices.remove(id).is_some()
        };
        if known {
            self.emit(Event::Removed(id.into()));
        }
    }

    /// Oublie leurs réglages, leurs programmes et leurs scénarios.
    pub(super) fn forget_things(&self, ids: &[String]) {
        {
            let mut cfg = self.config.lock().unwrap();
            if let Some(h) = cfg.ha.as_mut() {
                h.devices.retain(|id, _| !ids.contains(id));
            }
            cfg.native.devices.retain(|id, _| !ids.contains(id));
            cfg.schedules.retain(|s| !ids.contains(&s.device));
            cfg.scenarios.retain(|s| !ids.contains(&s.device));
        }
        self.persist();
        self.emit(Event::Schedules);
    }

    /// Une commande part d'ici : ce qui change ensuite n'est pas une surprise.
    pub(super) fn thing_sent(&self, id: &str) {
        self.things.lock().unwrap().sent.insert(id.into(), Instant::now());
    }

    /// Nouvel état d'un appareil ; dit au journal ce que HomeSmart n'a pas demandé. `alive` : sa
    /// source tourne-t-elle encore ?
    pub(super) fn ha_take(self: &Arc<Self>, d: HaDevice, alive: impl Fn(&Hub) -> bool + Send + 'static) {
        let (id, on, online) = (d.id.clone(), d.on, d.online);
        let mut say = None;
        let (mut lost, mut back) = (false, false);
        {
            let mut s = self.things.lock().unwrap();
            let ours = s.sent.get(&id).is_some_and(|t| t.elapsed() < OWN);
            if let Some(old) = s.devices.get(&id) {
                if let (Some(a), Some(b), true, false) = (old.on, on, old.online && online && d.can_power(), ours) {
                    say = (a != b).then(|| d.changed_text(b));
                }
                lost = old.online && !online;
            }
            if online {
                back = s.silent.remove(&id);
            }
            s.devices.insert(id.clone(), d);
        }
        if let Some(text) = say {
            self.log(Level::Info, Source::Device, &id, text);
        }
        if back {
            self.log(Level::Info, Source::Device, &id, "De nouveau joignable");
        }
        if lost {
            // Une coupure brève (redémarrage, Wi-Fi) ne dit rien d'utile.
            let (hub, id) = (self.clone(), id.clone());
            tokio::spawn(async move {
                tokio::time::sleep(SILENT_AFTER).await;
                let gone = alive(&hub) && {
                    let mut s = hub.things.lock().unwrap();
                    s.devices.get(&id).is_some_and(|d| !d.online) && s.silent.insert(id.clone())
                };
                if gone {
                    hub.log(Level::Warning, Source::Device, &id, "Injoignable");
                }
            });
        }
        self.emit(Event::Device(id));
    }

    // ---- Commandes ---------------------------------------------------------------------------

    /// Envoie une commande. `Some(question)` : rien n'est parti, il faut la poser puis rappeler avec
    /// `confirmed`.
    pub async fn ha_set(&self, id: &str, entity: &str, key: &str, value: Value, confirmed: bool, source: Source) -> Result<Option<String>> {
        let d = self.ha_device(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        let e = d.entities.iter().find(|e| e.id == entity).ok_or_else(|| anyhow!("cet élément n'existe plus sur l'appareil"))?;
        let c = e.control(key).ok_or_else(|| anyhow!("cette commande n'existe plus sur l'appareil"))?;
        if let Some(q) = d.question(e, c, &value).filter(|_| !confirmed) {
            return Ok(Some(q));
        }
        let what = d.action_text(e, c, &value);
        self.thing_sent(id);
        let sent = match Protocol::of(id) {
            Some(p) => self.native_ask(p, Ask::Set { device: id.into(), entity: entity.into(), key: key.into(), value }).await,
            None => self.ha_quick("set", json!({ "entity": entity, "key": key, "value": value })).await,
        };
        match sent {
            // Un curseur que l'on fait glisser ne fait qu'une entrée.
            Ok(_) if matches!(c.kind.as_str(), "range" | "color") => self.log_keyed(Level::Info, source, id, &format!("{id}:{entity}:{key}"), what),
            Ok(_) => self.log(Level::Info, source, id, what),
            Err(err) => {
                self.log(Level::Warning, source, id, format!("Échec : {what} ({err:#})"));
                return Err(err);
            }
        }
        Ok(None)
    }

    /// Allume ou éteint (ouvre ou ferme, lance ou renvoie à la base) l'appareil.
    pub async fn ha_power(&self, id: &str, on: bool, confirmed: bool, source: Source) -> Result<Option<String>> {
        let d = self.ha_device(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        let (e, c, v) = d.power_control(on).ok_or_else(|| anyhow!("cet appareil ne s'allume pas et ne s'éteint pas"))?;
        self.ha_set(id, &e.id, &c.key, v, confirmed, source).await
    }

    /// Pour `Hub::power` : un programme ou un scénario a été réglé exprès, le reste doit confirmer.
    pub(super) async fn ha_power_or_refuse(&self, id: &str, on: bool, source: Source) -> Result<()> {
        let explicit = matches!(source, Source::Schedule | Source::Scenario | Source::Guard);
        match self.ha_power(id, on, explicit, source).await? {
            None => Ok(()),
            Some(q) => bail!("confirmation nécessaire : {q}"),
        }
    }

    pub async fn ha_refresh(&self, id: &str) -> Result<()> {
        match Protocol::of(id) {
            Some(p) => self.native_ask(p, Ask::Refresh { device: id.into() }).await,
            None => self.ha_quick("refresh", json!({ "device": ha::raw(id) })).await,
        }
    }

    pub(super) fn ha_note<T>(&self, source: Source, id: &str, what: String, r: &Result<T>) {
        match r {
            Ok(_) => self.log(Level::Info, source, id, what),
            Err(e) => self.log(Level::Warning, source, id, format!("Échec : {what} ({e:#})")),
        }
    }

    /// Nom, pièce, présence sur l'accueil et protections d'un appareil.
    pub fn ha_prefs(&self, id: &str, p: HaPrefs, source: Source) -> Result<HaDevice> {
        let before = self.ha_device(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        {
            let mut cfg = self.config.lock().unwrap();
            let all = match Protocol::of(id) {
                Some(_) => &mut cfg.native.devices,
                None => &mut cfg.ha.as_mut().ok_or_else(|| anyhow!("le module des intégrations n'est pas installé"))?.devices,
            };
            let kept = all.entry(id.to_string()).or_default();
            kept.apply(&p);
            if *kept == HaPrefs::default() {
                all.remove(id);
            }
        }
        let after = self.ha_device(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        let mut changes = Vec::new();
        if before.name != after.name {
            changes.push(format!("renommé « {} » → « {} »", before.name, after.name));
        }
        if before.room != after.room {
            changes.push(format!("pièce : {}", after.room.clone().unwrap_or_else(|| "aucune".into())));
        }
        if before.hidden != after.hidden {
            changes.push(if after.hidden { "retiré de l'accueil" } else { "affiché sur l'accueil" }.into());
        }
        let yes = |b: bool| if b { "oui" } else { "non" };
        if before.confirm_on != after.confirm_on {
            changes.push(format!("confirmation avant d'allumer : {}", yes(after.confirm_on)));
        }
        if before.confirm_off != after.confirm_off {
            changes.push(format!("confirmation avant d'éteindre : {}", yes(after.confirm_off)));
        }
        if !changes.is_empty() {
            self.persist();
            self.log(Level::Info, source, id, format!("Réglages : {}", changes.join(", ")));
            self.emit(Event::Device(id.into()));
        }
        Ok(after)
    }
}
