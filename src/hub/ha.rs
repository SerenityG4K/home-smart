//! Intégrations Home Assistant dans le hub : installation du module, surveillance de son processus,
//! formulaires et actions (`crate::ha` parle au processus ; les appareils sont dans `things`).
//!
//! Au journal, avec leur origine : installation, ajout, réglages et retrait d'une intégration, chaque
//! commande (réussie ou non), et ce que les appareils font sans HomeSmart.

use super::{Event, Hub, Level, Source};
use crate::ha::{self, install, link::Link, link::Process, sim::Sim, HaAction, HaConfig, HaDevice, HaForm, HaIntegration, HaOpen, HaState, HaView};
use crate::{journal, protect};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

mod update;

/// Le module dans le journal et les événements.
pub const HA_ID: &str = "integrations";

/// Ajouter une intégration peut télécharger ses bibliothèques.
const SLOW: Duration = Duration::from_secs(300);
const QUICK: Duration = Duration::from_secs(40);
/// Au-delà, le module a bien tourné : un arrêt n'est plus un échec de démarrage.
const HEALTHY: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct HaHub {
    view: HaView,
    link: Option<Arc<Link>>,
    task: Option<JoinHandle<()>>,
    /// Numéro du démarrage en cours : un ancien suivi se reconnaît et s'arrête.
    run: u64,
    catalog: Option<Vec<HaIntegration>>,
    /// Enregistrements de Home Assistant (secrets compris).
    store: BTreeMap<String, String>,
    /// Pannes déjà dites : intégrations, avec leur raison.
    told: HashMap<String, String>,
    /// Formulaires ouverts : ce qu'ils font.
    flows: HashMap<String, HaOpen>,
    upd: update::Upd,
}

impl Hub {
    // ---- Lecture -----------------------------------------------------------------------------

    pub fn ha(&self) -> HaView {
        self.ha.lock().unwrap().view.clone()
    }

    fn ha_link(&self) -> Result<Arc<Link>> {
        let s = self.ha.lock().unwrap();
        s.link.clone().filter(|_| s.view.state == HaState::Ready).ok_or_else(|| {
            anyhow!(match s.view.state {
                HaState::Absent => "le module des intégrations n'est pas installé",
                HaState::Installing => "le module des intégrations est en cours d'installation",
                HaState::Starting => "le module des intégrations démarre",
                _ => "le module des intégrations est arrêté",
            })
        })
    }

    async fn ha_call(&self, cmd: &str, args: Value, within: Duration) -> Result<Value> {
        self.ha_link()?.call(cmd, args, within).await
    }

    /// Une demande courte, dont seule la réussite compte.
    pub(super) async fn ha_quick(&self, cmd: &str, args: Value) -> Result<()> {
        self.ha_call(cmd, args, QUICK).await.map(drop)
    }

    fn ha_changed(&self) {
        self.emit(Event::Device(HA_ID.into()));
    }

    // ---- Module ------------------------------------------------------------------------------

    /// Active le module : il s'installe s'il manque, puis démarre. Relancé après un échec, il réessaie.
    pub fn ha_install(self: &Arc<Self>, source: Source) -> Result<()> {
        self.ha_busy()?;
        if matches!(self.ha().state, HaState::Installing | HaState::Starting | HaState::Ready) {
            bail!("le module des intégrations est déjà installé, ou en cours d'installation");
        }
        let sim = {
            let mut cfg = self.config.lock().unwrap();
            cfg.ha.get_or_insert_with(HaConfig::default).sim
        };
        if !sim && !install::supported() {
            self.config.lock().unwrap().ha = None;
            bail!("les intégrations Home Assistant ne s'installent pas sur ce système");
        }
        self.persist();
        let there = sim || install::is_installed(&install::module_dir());
        self.log(Level::Info, source, HA_ID, if there { "Module démarré" } else { "Installation du module demandée" });
        self.start_ha();
        Ok(())
    }

    pub async fn ha_restart(self: &Arc<Self>, source: Source) -> Result<()> {
        self.ha_busy()?;
        if self.config.lock().unwrap().ha.is_none() {
            bail!("le module des intégrations n'est pas installé");
        }
        if self.ha().state == HaState::Installing {
            bail!("installation en cours : attends la fin");
        }
        self.log(Level::Info, source, HA_ID, "Module redémarré");
        self.stop_ha().await;
        self.start_ha();
        Ok(())
    }

    /// Retire le module : intégrations, appareils, mots de passe et programmes compris.
    pub async fn ha_remove_module(self: &Arc<Self>, source: Source) -> Result<()> {
        self.ha_busy()?;
        if self.ha().state == HaState::Installing {
            bail!("installation en cours : attends la fin");
        }
        let Some(cfg) = self.config.lock().unwrap().ha.clone() else { bail!("le module des intégrations n'est pas installé") };
        self.stop_ha().await;
        let n = {
            let mut s = self.ha.lock().unwrap();
            let n = s.view.entries.len();
            let run = s.run;
            *s = HaHub { run, ..Default::default() };
            n
        };
        let devices = self.things_of(ha::ID_PREFIX);
        {
            // Y compris les programmes d'un appareil déjà disparu.
            let mut c = self.config.lock().unwrap();
            c.ha = None;
            c.schedules.retain(|s| !s.device.starts_with(ha::ID_PREFIX));
            c.scenarios.retain(|s| !s.device.starts_with(ha::ID_PREFIX));
        }
        self.persist();
        let (store, before, work) = (ha::store_path(&self.config_path), ha::before_path(&self.config_path), ha::work_dir(&self.config_path));
        let cleaned = tokio::task::spawn_blocking(move || -> Result<()> {
            for p in [&store, &before] {
                if p.exists() {
                    std::fs::remove_file(p).with_context(|| format!("suppression de {}", p.display()))?;
                }
            }
            if work.exists() {
                std::fs::remove_dir_all(&work).with_context(|| format!("suppression de {}", work.display()))?;
            }
            if cfg.sim { Ok(()) } else { install::uninstall(&install::module_dir()) }
        })
        .await?;
        self.log(Level::Info, source, HA_ID, format!("Module retiré : {n} intégration(s) et {} appareil(s) oubliés, avec leurs mots de passe et leurs programmes", devices.len()));
        devices.iter().for_each(|id| self.thing_gone(id));
        self.emit(Event::Schedules);
        self.ha_changed();
        if let Err(e) = &cleaned {
            self.log(Level::Warning, Source::System, HA_ID, format!("Fichiers du module laissés sur le disque : {e:#}"));
        }
        cleaned
    }

    pub(super) fn start_ha(self: &Arc<Self>) {
        let Some(cfg) = self.config.lock().unwrap().ha.clone() else { return };
        let mut s = self.ha.lock().unwrap();
        s.run += 1;
        s.view.state = HaState::Starting;
        (s.view.error, s.view.step) = (None, None);
        let run = s.run;
        s.task = Some(tokio::spawn(journal::ACTOR.scope(journal::current_actor(), supervise(self.clone(), run, cfg.sim))));
        drop(s);
        self.ha_changed();
    }

    /// Arrête le processus et attend ses derniers enregistrements.
    pub async fn stop_ha(&self) {
        let (link, task) = {
            let mut s = self.ha.lock().unwrap();
            s.run += 1;
            s.view.state = HaState::Starting;
            (s.link.take(), s.task.take())
        };
        self.things_offline(ha::ID_PREFIX);
        if let Some(l) = link {
            l.stop().await;
        }
        if let Some(mut t) = task {
            if tokio::time::timeout(Duration::from_secs(5), &mut t).await.is_err() {
                t.abort();
            }
        }
    }

    /// Le démarrage `run` est-il toujours le bon ?
    fn ha_current(&self, run: u64) -> bool {
        self.ha.lock().unwrap().run == run
    }

    fn ha_state(&self, run: u64, state: HaState, step: Option<String>, error: Option<String>) {
        {
            let mut s = self.ha.lock().unwrap();
            if s.run != run {
                return;
            }
            (s.view.state, s.view.step, s.view.error) = (state, step, error);
            if state != HaState::Ready {
                s.link = None;
            }
        }
        if state != HaState::Ready {
            self.things_offline(ha::ID_PREFIX);
        }
        self.ha_changed();
    }

    /// Première ligne donnée à l'hôte.
    fn ha_init(&self) -> Result<Value> {
        let help = || format!("lecture de {} (mots de passe des intégrations) ; s'il vient d'un autre compte ou d'un autre PC, renomme-le pour repartir sans lui", ha::store_path(&self.config_path).display());
        let store: BTreeMap<String, String> = match protect::read_file(&ha::store_path(&self.config_path), ha::STORE_AS).with_context(help)? {
            Some((plain, _)) => serde_json::from_slice(&plain).with_context(help)?,
            None => BTreeMap::new(),
        };
        self.ha.lock().unwrap().store = store.clone();
        let conf = ha::work_dir(&self.config_path);
        std::fs::create_dir_all(&conf).with_context(|| format!("création de {}", conf.display()))?;
        // Quelques intégrations y rangent une clé ou un certificat : fermé aux autres comptes.
        #[cfg(unix)]
        std::fs::set_permissions(&conf, std::os::unix::fs::PermissionsExt::from_mode(0o700)).with_context(|| format!("droits de {}", conf.display()))?;
        Ok(json!({ "conf": conf, "store": store, "lang": "fr", "tz": crate::api::zone_name().unwrap_or_else(|| "UTC".into()), "discovery": true }))
    }

    async fn ha_event(self: &Arc<Self>, run: u64, mut m: Value) {
        match m["event"].as_str().unwrap_or_default() {
            "store" => {
                let Some(key) = m["key"].as_str().map(str::to_string) else { return };
                let all = {
                    let mut s = self.ha.lock().unwrap();
                    match m["data"].as_str() {
                        Some(d) => s.store.insert(key, d.to_string()),
                        None => s.store.remove(&key),
                    };
                    serde_json::to_vec(&s.store).unwrap_or_default()
                };
                let path = ha::store_path(&self.config_path);
                let r = tokio::task::spawn_blocking(move || protect::write_file(&path, ha::STORE_AS, &all).map(drop)).await;
                if let Err(e) = r.map_err(anyhow::Error::from).and_then(|r| r) {
                    self.log_keyed(Level::Warning, Source::System, HA_ID, "ha-store", format!("Données des intégrations non enregistrées : {e:#}"));
                }
            }
            "ready" if self.ha_current(run) => {
                let version = m["version"].as_str().unwrap_or_default();
                self.ha.lock().unwrap().view.version = Some(version.to_string());
                self.ha_started(version);
                self.ha_state(run, HaState::Ready, None, None);
            }
            "devices" if self.ha_current(run) => {
                let changed: Vec<HaDevice> = match serde_json::from_value(m["changed"].take()) {
                    Ok(v) => v,
                    Err(e) => return tracing::error!("appareils des intégrations illisibles : {e}"),
                };
                let gone: Vec<String> = serde_json::from_value(m["gone"].take()).unwrap_or_default();
                for mut d in changed {
                    d.id = format!("{}{}", ha::ID_PREFIX, d.id);
                    self.ha_take(d, move |hub| {
                        let s = hub.ha.lock().unwrap();
                        s.run == run && s.view.state == HaState::Ready
                    });
                }
                for id in gone {
                    self.thing_gone(&format!("{}{id}", ha::ID_PREFIX));
                }
            }
            "status" if self.ha_current(run) => {
                let entries: Vec<ha::HaEntry> = serde_json::from_value(m["entries"].take()).unwrap_or_default();
                let found = serde_json::from_value(m["found"].take()).unwrap_or_default();
                let mut say = Vec::new();
                {
                    let mut s = self.ha.lock().unwrap();
                    for e in &entries {
                        let why = if e.reauth.is_some() { "elle demande à être reconnectée (mot de passe changé, accès expiré…)".to_string() } else { e.problem.clone() };
                        if !why.is_empty() {
                            if s.told.insert(e.id.clone(), why.clone()).as_ref() != Some(&why) {
                                say.push((Level::Warning, format!("{} ({}) : {why}", e.integration, e.title)));
                            }
                        } else if e.state == "loaded" && s.told.remove(&e.id).is_some() {
                            say.push((Level::Info, format!("{} ({}) : de nouveau en marche", e.integration, e.title)));
                        }
                    }
                    (s.view.entries, s.view.found) = (entries, found);
                }
                for (level, msg) in say {
                    self.log(level, Source::System, HA_ID, msg);
                }
                self.ha_changed();
            }
            _ => {}
        }
    }

    // ---- Appareils ---------------------------------------------------------------------------

    /// Affiche ou retire un élément que l'intégration masque par défaut.
    pub async fn ha_show(&self, id: &str, entity: &str, on: bool, source: Source) -> Result<()> {
        let d = self.ha_device(id).filter(|_| id.starts_with(ha::ID_PREFIX)).ok_or_else(|| anyhow!("appareil inconnu"))?;
        let name = d.entities.iter().find(|e| e.id == entity).map(|e| e.name.clone()).ok_or_else(|| anyhow!("cet élément n'existe plus sur l'appareil"))?;
        self.thing_sent(id);
        let r = self.ha_call("show", json!({ "entity": entity, "on": on }), SLOW).await;
        self.ha_note(source, id, format!("« {name} » {}", if on { "affiché" } else { "masqué" }), &r);
        r.map(drop)
    }

    /// Actions propres à l'intégration de cet appareil.
    pub async fn ha_actions(&self, id: &str) -> Result<Vec<HaAction>> {
        let d = self.ha_device(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        // Un appareil natif montre déjà toutes ses commandes.
        if !id.starts_with(ha::ID_PREFIX) {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(self.ha_call("actions", json!({ "entry": d.entry }), QUICK).await?)?)
    }

    /// Lance une action propre à l'intégration ; rend la question à poser, ou sa réponse en texte.
    pub async fn ha_run(&self, id: &str, service: &str, data: Map<String, Value>, confirmed: bool, source: Source) -> Result<HaRun> {
        let d = self.ha_device(id).ok_or_else(|| anyhow!("appareil inconnu"))?;
        let name = self.ha_actions(id).await?.into_iter().find(|a| a.service == service).map(|a| a.name).ok_or_else(|| anyhow!("cette action n'existe plus"))?;
        if (d.confirm_on || d.confirm_off) && !confirmed {
            return Ok(HaRun { ask: Some(format!("Lancer « {name} » sur « {} » ?", d.name)), answer: None });
        }
        self.thing_sent(id);
        let r = self.ha_call("run", json!({ "entry": d.entry, "service": service, "data": data, "device": ha::raw(id) }), QUICK).await;
        self.ha_note(source, id, format!("Action : {name}"), &r);
        Ok(HaRun { ask: None, answer: r?.as_str().map(str::to_string) })
    }

    // ---- Intégrations ------------------------------------------------------------------------

    pub async fn ha_catalog(&self) -> Result<Vec<HaIntegration>> {
        if let Some(c) = self.ha.lock().unwrap().catalog.clone() {
            return Ok(c);
        }
        let list: Vec<HaIntegration> = serde_json::from_value(self.ha_call("catalog", json!({}), QUICK).await?)?;
        self.ha.lock().unwrap().catalog = Some(list.clone());
        Ok(list)
    }

    fn ha_entry_name(&self, entry: &str) -> String {
        let s = self.ha.lock().unwrap();
        s.view.entries.iter().find(|e| e.id == entry).map(|e| format!("{} ({})", e.integration, e.title)).unwrap_or_else(|| "intégration".into())
    }

    pub async fn ha_open(&self, what: HaOpen, source: Source) -> Result<HaForm> {
        let r: Result<HaForm> = async { Ok(serde_json::from_value(self.ha_call("flow_start", serde_json::to_value(&what)?, SLOW).await?)?) }.await;
        match &r {
            Ok(form) => self.ha_flow_note(&what, form, source),
            Err(e) => self.log(Level::Warning, source, HA_ID, format!("Échec : {} ({e:#})", self.ha_what(&what, None))),
        }
        r
    }

    /// Étape suivante d'un formulaire ; `input` vide : attendre la fin d'une étape en cours.
    pub async fn ha_next(&self, flow: &str, input: Option<Value>, source: Source) -> Result<HaForm> {
        let what = self.ha.lock().unwrap().flows.get(flow).cloned().ok_or_else(|| anyhow!("ce formulaire a expiré, recommence"))?;
        let form: HaForm = serde_json::from_value(self.ha_call("flow_next", json!({ "flow": flow, "input": input }), SLOW).await?)?;
        if form.refused {
            self.log(Level::Warning, source, HA_ID, format!("Nouvelle adresse refusée : {} (secret enregistré non retapé)", self.ha_what(&what, Some(&form))));
        }
        self.ha_flow_note(&what, &form, source);
        Ok(form)
    }

    pub async fn ha_abort(&self, flow: &str) -> Result<()> {
        self.ha.lock().unwrap().flows.remove(flow);
        self.ha_call("flow_abort", json!({ "flow": flow }), QUICK).await.map(drop)
    }

    fn ha_what(&self, what: &HaOpen, form: Option<&HaForm>) -> String {
        match what {
            HaOpen::Add { domain } => format!("ajout de l'intégration {}", form.map(|f| f.integration.clone()).unwrap_or_else(|| domain.clone())),
            HaOpen::Found { key } => {
                let seen = self.ha.lock().unwrap().view.found.iter().find(|f| f.key == *key).map(|f| f.name.clone());
                format!("ajout de l'intégration {}", form.map(|f| f.integration.clone()).or(seen).unwrap_or_default())
            }
            HaOpen::Options { entry } => format!("réglages de {}", self.ha_entry_name(entry)),
            HaOpen::Reconfigure { entry } => format!("nouvelle configuration de {}", self.ha_entry_name(entry)),
            HaOpen::Reauth { entry } => format!("reconnexion de {}", self.ha_entry_name(entry)),
            HaOpen::Subentry { entry, .. } => format!("ajout d'un élément à {}", self.ha_entry_name(entry)),
        }
    }

    /// Suit un formulaire : gardé tant qu'il est ouvert, noté au journal quand il se termine.
    fn ha_flow_note(&self, what: &HaOpen, form: &HaForm, source: Source) {
        if !form.over() {
            self.ha.lock().unwrap().flows.insert(form.flow.clone(), what.clone());
            return;
        }
        self.ha.lock().unwrap().flows.remove(&form.flow);
        let text = self.ha_what(what, Some(form));
        if form.kind == "abort" {
            self.log(Level::Warning, source, HA_ID, format!("Abandon : {text} ({})", form.text));
            return;
        }
        let msg = match what {
            HaOpen::Add { .. } | HaOpen::Found { .. } => format!("Intégration ajoutée : {} ({})", form.integration, form.title),
            HaOpen::Options { entry } => format!("Réglages changés : {}", self.ha_entry_name(entry)),
            HaOpen::Reconfigure { entry } => format!("Configuration changée : {}", self.ha_entry_name(entry)),
            HaOpen::Reauth { entry } => format!("Reconnectée : {}", self.ha_entry_name(entry)),
            HaOpen::Subentry { entry, .. } => format!("Élément ajouté à {}", self.ha_entry_name(entry)),
        };
        self.log(Level::Info, source, HA_ID, msg);
    }

    /// Retire une intégration, ses appareils, leurs réglages et leurs programmes.
    pub async fn ha_remove_entry(&self, entry: &str, source: Source) -> Result<()> {
        let name = self.ha_entry_name(entry);
        let ids: Vec<String> = self.ha_devices().into_iter().filter(|d| d.entry == entry && d.id.starts_with(ha::ID_PREFIX)).map(|d| d.id).collect();
        let r = self.ha_call("remove", json!({ "entry": entry }), SLOW).await;
        self.ha_note(source, HA_ID, format!("Intégration retirée : {name}, avec {} appareil(s)", ids.len()), &r);
        r?;
        self.ha.lock().unwrap().told.remove(entry);
        self.forget_things(&ids);
        self.ha_forget_before(entry).await;
        self.ha_forget_broken();
        Ok(())
    }

    pub async fn ha_reload_entry(&self, entry: &str, source: Source) -> Result<()> {
        let r = self.ha_call("reload", json!({ "entry": entry }), SLOW).await;
        self.ha_note(source, HA_ID, format!("Intégration relancée : {}", self.ha_entry_name(entry)), &r);
        r.map(drop)
    }

    /// L'hôte simulé, avec les pannes que veulent les essais.
    fn ha_sim_start(&self, version: &str) -> Result<(Arc<Sim>, mpsc::UnboundedReceiver<Value>)> {
        let (dead, sick) = {
            let s = self.ha.lock().unwrap();
            (s.upd.fake.dead.clone(), s.upd.fake.sick.clone())
        };
        anyhow::ensure!(dead.as_deref() != Some(version), "l'hôte simulé ne démarre pas");
        let (sim, heard) = Sim::start(version);
        if let Some((_, entry)) = sick.filter(|(v, _)| v == version) {
            sim.break_entry(&entry);
        }
        Ok((sim, heard))
    }

    #[cfg(test)]
    fn ha_sim(&self) -> Arc<Sim> {
        match self.ha.lock().unwrap().link.as_deref() {
            Some(Link::Sim(s)) => s.clone(),
            _ => panic!("hôte simulé absent"),
        }
    }
}

/// Résultat d'une action propre à une intégration.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaRun {
    /// Question à poser d'abord : rien n'est parti.
    #[serde(default)]
    pub ask: Option<String>,
    /// Ce que l'action a répondu.
    #[serde(default)]
    pub answer: Option<String>,
}

/// Installe le module s'il manque, lance l'hôte, et le relance s'il s'arrête.
async fn supervise(hub: Arc<Hub>, run: u64, sim: bool) {
    let dir = install::module_dir();
    let mut wait = Duration::from_secs(5);
    loop {
        if !sim && !install::is_installed(&dir) {
            hub.ha_state(run, HaState::Installing, Some("Préparation".into()), None);
            let (h, d, v, t0) = (hub.clone(), dir.clone(), hub.ha_wanted(), Instant::now());
            let version = v.clone();
            let r = tokio::task::spawn_blocking(move || install::install(&d, &v, &|step| h.ha_state(run, HaState::Installing, Some(step), None))).await;
            match r.map_err(anyhow::Error::from).and_then(|r| r) {
                Ok(()) => hub.log(Level::Info, Source::System, HA_ID, format!("Module installé (Home Assistant {version}), en {}", crate::kinds::fmt_secs(t0.elapsed().as_secs()))),
                Err(e) => {
                    hub.log(Level::Warning, Source::System, HA_ID, format!("Échec : installation du module ({e:#})"));
                    // Pas de nouvel essai tout seul : il retéléchargerait sans fin.
                    return hub.ha_state(run, HaState::Failed, None, Some(format!("{e:#}")));
                }
            }
        }
        hub.ha_state(run, HaState::Starting, None, None);
        hub.ha_recall(sim);
        let started = Instant::now();
        let opened: Result<(Link, mpsc::UnboundedReceiver<Value>)> = hub.ha_init().and_then(|init| {
            let env = hub.ha_installed(sim).ok_or_else(|| anyhow!("le module a disparu du disque"))?.current;
            if sim {
                return hub.ha_sim_start(&env.homeassistant).map(|(s, heard)| (Link::Sim(s), heard));
            }
            Process::start(&dir, &env.program(&dir), &init).map(|(p, heard)| (Link::Process(p), heard))
        });
        let (link, mut heard) = match opened {
            Ok((l, h)) => (Arc::new(l), h),
            Err(e) => {
                hub.log(Level::Warning, Source::System, HA_ID, format!("Module non démarré : {e:#}"));
                return hub.ha_state(run, HaState::Failed, None, Some(format!("{e:#}")));
            }
        };
        let stale = {
            let mut s = hub.ha.lock().unwrap();
            let stale = s.run != run;
            if !stale {
                s.link = Some(link.clone());
            }
            stale
        };
        if stale {
            link.stop().await;
        }
        while let Some(m) = heard.recv().await {
            hub.ha_event(run, m).await;
        }
        if !hub.ha_current(run) {
            return;
        }
        let why = link.last_error().unwrap_or_else(|| "sans explication".into());
        if started.elapsed() > HEALTHY {
            wait = Duration::from_secs(5);
        }
        hub.log(Level::Warning, Source::System, HA_ID, format!("Module arrêté tout seul, relancé dans {}", crate::kinds::fmt_secs(wait.as_secs())));
        tracing::warn!("intégrations : {why}");
        hub.ha_state(run, HaState::Failed, None, Some("Il s'est arrêté tout seul ; HomeSmart le relance.".into()));
        tokio::time::sleep(wait).await;
        if !hub.ha_current(run) {
            return;
        }
        wait = (wait * 3).min(Duration::from_secs(900));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ha::HaPrefs;
    use crate::automation::{Action, Schedule};
    use crate::config::Config;
    #[cfg(feature = "server")]
    use std::sync::Mutex;

    const LAMP: &str = "ha-wled-1";
    const HEAT: &str = "ha-tado-1";
    const SPEAKER: &str = "ha-sonos-1";

    async fn hub(name: &str) -> (Arc<Hub>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("homesmart-hub-ha-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("homesmart.json");
        Config { ha: Some(HaConfig { sim: true, ..Default::default() }), ..Default::default() }.save(&path).unwrap();
        let hub = Hub::new(path.clone()).unwrap();
        hub.start_ha();
        until(&hub, "module prêt", |h| h.ha().state == HaState::Ready && h.ha_devices().len() == 3 && h.ha().entries.len() == 3).await;
        (hub, path)
    }

    async fn until(hub: &Hub, what: &str, pred: impl Fn(&Hub) -> bool) {
        let t0 = Instant::now();
        while !pred(hub) {
            assert!(t0.elapsed() < Duration::from_secs(8), "{what} : délai dépassé ; {:?} ; journal : {:#?}", hub.ha(), lines(hub));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn lines(hub: &Hub) -> Vec<String> {
        hub.alerts(200).iter().map(|a| format!("[{:?}] {} : {}", a.source, a.device_name, a.message)).collect()
    }

    fn logged(hub: &Hub, text: &str) -> bool {
        lines(hub).iter().any(|l| l.contains(text))
    }

    #[tokio::test]
    async fn devices_are_controlled_and_logged() {
        let (hub, path) = hub("control").await;
        let lamp = hub.ha_device(LAMP).unwrap();
        assert_eq!((lamp.room.as_deref(), lamp.on, lamp.summary.as_str()), (Some("Salon"), Some(true), "60 %"));
        // Curseur, réglage d'une autre entité, bouton : tout part et tout est noté.
        assert_eq!(hub.ha_set(LAMP, "light.ruban_led", "brightness", json!(35), false, Source::User).await.unwrap(), None);
        until(&hub, "luminosité", |h| h.ha_device(LAMP).unwrap().summary == "35 %").await;
        hub.ha_set(LAMP, "number.ruban_led_speed", "value", json!(40), false, Source::User).await.unwrap();
        hub.ha_set(LAMP, "button.ruban_led_restart", "press", Value::Null, false, Source::User).await.unwrap();
        for t in ["[User] Ruban LED : Luminosité : 35 %", "[User] Ruban LED : Vitesse de l'effet : 40", "[User] Ruban LED : Redémarrer"] {
            until(&hub, t, |h| logged(h, t)).await;
        }
        // Refusée par l'appareil : dit aussi.
        assert!(hub.ha_set(LAMP, "light.ruban_led", "brightness", json!(400), false, Source::User).await.is_err());
        assert!(logged(&hub, "Échec : Luminosité : 400 %"));
        assert!(hub.ha_set(LAMP, "light.ruban_led", "jamais_vu", json!(1), true, Source::User).await.is_err());
        // Arrêt propre, puis les données des intégrations : chiffrées, ou à défaut signalées en clair.
        hub.stop_ha().await;
        let raw = std::fs::read_to_string(ha::store_path(&path)).unwrap();
        let (plain, stored) = protect::read_file(&ha::store_path(&path), ha::STORE_AS).unwrap().unwrap();
        assert!(String::from_utf8_lossy(&plain).contains("mot-de-passe-de-demo"));
        if matches!(stored, protect::Stored::Sealed(_)) {
            assert!(!raw.contains("mot-de-passe-de-demo"), "secret en clair sur le disque");
        }
        assert!(!std::fs::read_to_string(&path).unwrap().contains("mot-de-passe-de-demo"));
    }

    #[tokio::test]
    async fn the_server_itself_refuses_an_unconfirmed_heater() {
        let (hub, _) = hub("heater").await;
        assert!(hub.ha_device(HEAT).unwrap().confirm_on, "un chauffage demande par défaut");
        for (key, v) in [("mode", json!("heat")), ("target", json!(21)), ("preset", json!("boost"))] {
            let ask = hub.ha_set(HEAT, "climate.chambre", key, v, false, Source::User).await.unwrap();
            assert_eq!(ask.as_deref(), Some("Allumer « Radiateur de la chambre » ?"), "{key}");
        }
        assert!(hub.power(HEAT, true, None, Source::User).await.is_err(), "la commande générale non plus");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(hub.ha_device(HEAT).unwrap().on, Some(false), "rien n'est parti");
        // Confirmé : il s'allume. L'éteindre ne demande jamais rien.
        assert_eq!(hub.ha_power(HEAT, true, true, Source::User).await.unwrap(), None);
        until(&hub, "allumé", |h| h.ha_device(HEAT).unwrap().on == Some(true)).await;
        assert_eq!(hub.ha_power(HEAT, false, false, Source::User).await.unwrap(), None);
        until(&hub, "éteint", |h| h.ha_device(HEAT).unwrap().on == Some(false)).await;
        // Un programme a été réglé exprès : il passe.
        hub.run_action(HEAT, Action::On, Source::Schedule).await.unwrap();
        until(&hub, "allumé par programme", |h| h.ha_device(HEAT).unwrap().on == Some(true)).await;
        until(&hub, "inscrit au journal", |h| logged(h, "[Schedule] Radiateur de la chambre : Mode : Chauffer")).await;
        // « Demander avant d'éteindre » vaut aussi pour les actions propres à l'intégration.
        hub.ha_prefs(LAMP, HaPrefs { confirm_off: Some(true), ..Default::default() }, Source::User).unwrap();
        assert!(hub.ha_power(LAMP, false, false, Source::User).await.unwrap().is_some());
        assert!(hub.ha_run(LAMP, "effect", Map::new(), false, Source::User).await.unwrap().ask.is_some());
    }

    #[tokio::test]
    async fn an_integration_is_added_and_removed() {
        let (hub, _) = hub("flow").await;
        assert!(hub.ha_catalog().await.unwrap().len() > 10);
        // Trouvée sur le réseau, adresse déjà remplie, bouton à presser, puis ajoutée.
        let key = hub.ha().found.iter().find(|f| f.domain == "hue").unwrap().key.clone();
        let form = hub.ha_open(HaOpen::Found { key }, Source::User).await.unwrap();
        let answers = ha::initial_answers(&form.fields);
        assert_eq!(answers["host"], "192.168.1.23");
        let form = hub.ha_next(&form.flow, Some(json!(answers)), Source::User).await.unwrap();
        assert_eq!(form.kind, "progress");
        let form = hub.ha_next(&form.flow, None, Source::User).await.unwrap();
        assert_eq!(form.kind, "done");
        until(&hub, "nouvel appareil", |h| h.ha_devices().len() == 4 && h.ha().entries.len() == 4).await;
        until(&hub, "inscrit au journal", |h| logged(h, "[User] Intégrations : Intégration ajoutée : Philips Hue")).await;
        // Adresse muette, puis champ vide : l'erreur est sur le formulaire, rien n'est ajouté.
        let form = hub.ha_open(HaOpen::Add { domain: "elgato".into() }, Source::User).await.unwrap();
        let bad = hub.ha_next(&form.flow, Some(json!({ "host": "192.168.1.0" })), Source::User).await.unwrap();
        assert_eq!(bad.errors["base"], "Échec de la connexion");
        assert!(hub.ha_next(&form.flow, Some(json!({}))  , Source::User).await.unwrap().errors.contains_key("host"));
        hub.ha_abort(&form.flow).await.unwrap();
        assert!(hub.ha_next(&form.flow, None, Source::User).await.is_err(), "formulaire fermé");
        // Une autre adresse, sans retaper le secret enregistré : refusée, et notée au journal.
        let form = hub.ha_open(HaOpen::Reconfigure { entry: "entry-wled".into() }, Source::User).await.unwrap();
        let bad = hub.ha_next(&form.flow, Some(json!({ "host": "192.168.1.66" })), Source::User).await.unwrap();
        assert!(bad.refused && bad.errors.contains_key("base") && !bad.over());
        assert!(logged(&hub, "[User] Intégrations : Nouvelle adresse refusée : nouvelle configuration de WLED (Ruban LED) (secret enregistré non retapé)"));
        assert_eq!(hub.ha_next(&form.flow, Some(json!({ "host": "192.168.1.40" })), Source::User).await.unwrap().kind, "done");
        // Retrait : l'appareil, ses réglages et ses programmes partent avec.
        hub.ha_prefs(LAMP, HaPrefs { name: Some("Ruban".into()), ..Default::default() }, Source::User).unwrap();
        let s = Schedule { id: 0, device: LAMP.into(), enabled: true, days: [true; 7], start: "20:00".into(), end: None, action: Action::On };
        hub.save_schedule(s).unwrap();
        hub.ha_remove_entry("entry-wled", Source::User).await.unwrap();
        until(&hub, "retiré", |h| h.ha_device(LAMP).is_none()).await;
        assert!(hub.schedules().is_empty() && hub.config.lock().unwrap().ha.as_ref().unwrap().devices.is_empty());
        until(&hub, "inscrit au journal", |h| logged(h, "Intégration retirée : WLED (Ruban LED), avec 1 appareil(s)")).await;
    }

    #[tokio::test]
    async fn outside_changes_and_failures_are_told_once() {
        let (hub, _) = hub("watch").await;
        let sim = hub.ha_sim();
        sim.touch("light.ruban_led", "on", json!(false)).unwrap();
        until(&hub, "bouton", |h| logged(h, "[Device] Ruban LED : Éteint hors de HomeSmart")).await;
        // La nôtre n'est pas prise pour un changement extérieur.
        hub.ha_power(LAMP, true, false, Source::User).await.unwrap();
        until(&hub, "allumé", |h| h.ha_device(LAMP).unwrap().on == Some(true)).await;
        assert!(!logged(&hub, "Allumé hors de HomeSmart"));
        sim.set_problem("entry-sonos", "Injoignable");
        sim.set_problem("entry-sonos", "Injoignable");
        until(&hub, "panne", |h| logged(h, "[Device] Enceinte de la cuisine : Injoignable")).await;
        assert_eq!(lines(&hub).iter().filter(|l| l.contains("Sonos (Sonos) : Injoignable")).count(), 1);
        sim.set_problem("entry-sonos", "");
        until(&hub, "rétabli", |h| logged(h, "de nouveau en marche") && logged(h, "Enceinte de la cuisine : De nouveau joignable")).await;
        assert!(hub.ha_device(SPEAKER).unwrap().online);
    }

    /// Fausse lampe Elgato sur ce PC (HTTP, port 9123) ; renvoie ce qu'elle a reçu.
    #[cfg(feature = "server")]
    async fn fake_lamp() -> Arc<Mutex<Vec<String>>> {
        use axum::routing::{get, post};
        use axum::Json;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let light = Arc::new(Mutex::new(json!({ "on": 0, "brightness": 21, "temperature": 297 })));
        let lights = |l: &Value| Json(json!({ "numberOfLights": 1, "lights": [l] }));
        let (l1, l2, h1, h2) = (light.clone(), light, heard.clone(), heard.clone());
        let app = axum::Router::new()
            .route(
                "/elgato/accessory-info",
                get(|| async {
                    Json(json!({ "productName": "Elgato Key Light", "hardwareBoardType": 53, "hardwareRevision": "1.0", "macAddress": "AA:BB:CC:DD:EE:FF", "firmwareBuildNumber": 218,
                        "firmwareVersion": "1.0.3", "serialNumber": "ESSAI0001", "displayName": "Lampe d'essai", "features": ["lights"] }))
                }),
            )
            .route(
                "/elgato/lights/settings",
                get(|| async {
                    Json(json!({ "powerOnBehavior": 1, "powerOnBrightness": 20, "powerOnTemperature": 213, "switchOnDurationMs": 100, "switchOffDurationMs": 300, "colorChangeDurationMs": 100 }))
                }),
            )
            .route(
                "/elgato/lights",
                get(move || async move { lights(&l1.lock().unwrap()) }).put(move |Json(v): Json<Value>| async move {
                    h1.lock().unwrap().push(v.to_string());
                    let mut l = l2.lock().unwrap();
                    for (k, x) in v["lights"][0].as_object().unwrap() {
                        l[k] = x.clone();
                    }
                    lights(&l)
                }),
            )
            .route("/elgato/identify", post(move || async move { h2.lock().unwrap().push("identify".into()) }));
        let port = tokio::net::TcpListener::bind("127.0.0.1:9123").await.expect("port 9123 libre");
        tokio::spawn(async move { axum::serve(port, app).await });
        heard
    }

    /// Le vrai module, de l'ajout au retrait, avec une fausse lampe : `cargo test --lib real_ --
    /// --ignored --test-threads 1` l'installe d'abord (`real_install`) dans `HOMESMART_INTEGRATIONS`.
    #[cfg(feature = "server")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "demande le module installé"]
    async fn real_module_drives_a_device() {
        assert!(install::is_installed(&install::module_dir()), "module absent");
        let heard = fake_lamp().await;
        let dir = std::env::temp_dir().join(format!("homesmart-hub-ha-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("homesmart.json");
        Config { ha: Some(HaConfig::default()), ..Default::default() }.save(&path).unwrap();
        async fn wait(hub: &Hub, what: &str, pred: impl Fn(&Hub) -> bool) {
            let t0 = Instant::now();
            while !pred(hub) {
                assert!(t0.elapsed() < Duration::from_secs(40), "{what} : délai dépassé ; {:?} ; {:#?}", hub.ha(), lines(hub));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            println!("{what} : {:.1} s", t0.elapsed().as_secs_f64());
        }
        let hub = Hub::new(path.clone()).unwrap();
        hub.start_ha();
        wait(&hub, "prêt", |h| h.ha().state == HaState::Ready).await;
        println!("catalogue : {}", hub.ha_catalog().await.unwrap().len());
        let form = hub.ha_open(HaOpen::Add { domain: "elgato".into() }, Source::User).await.unwrap();
        println!("{} : {:?}", form.title, form.fields.iter().map(|f| f.label.as_str()).collect::<Vec<_>>());
        let form = hub.ha_next(&form.flow, Some(json!({ "host": "127.0.0.1" })), Source::User).await.unwrap();
        assert_eq!(form.kind, "done", "{form:?}");
        // Ses éléments arrivent en plusieurs fois : la lumière peut suivre l'appareil.
        wait(&hub, "appareil", |h| h.ha_devices().len() == 1 && h.ha_device(&h.ha_devices()[0].id).is_some_and(|d| d.entities.iter().any(|e| e.id.starts_with("light.")))).await;
        let id = hub.ha_devices()[0].id.clone();
        for e in &hub.ha_device(&id).unwrap().entities {
            println!("  {} ({}) : {} {:?}", e.id, e.name, e.state, e.controls.iter().map(|c| c.key.as_str()).collect::<Vec<_>>());
        }
        let light = hub.ha_device(&id).unwrap().entities.iter().find(|e| e.id.starts_with("light.")).unwrap().id.clone();
        assert_eq!(hub.ha_power(&id, true, false, Source::User).await.unwrap(), None);
        wait(&hub, "allumée", |h| h.ha_device(&id).unwrap().on == Some(true)).await;
        hub.ha_set(&id, &light, "brightness", json!(42), false, Source::User).await.unwrap();
        wait(&hub, "luminosité", |h| h.ha_device(&id).unwrap().summary.contains("42")).await;
        let actions = hub.ha_actions(&id).await.unwrap();
        println!("actions : {:?}", actions.iter().map(|a| a.service.as_str()).collect::<Vec<_>>());
        hub.ha_run(&id, "identify", Map::new(), false, Source::User).await.unwrap();
        {
            let got = heard.lock().unwrap();
            assert!(got.iter().any(|r| r == "identify") && got.iter().any(|r| r.contains(r#""brightness":42"#)), "la lampe a reçu : {got:?}");
        }
        // Élément masqué d'origine, montré puis de nouveau masqué.
        let shown = |h: &Hub, e: &str| h.ha_device(&id).is_some_and(|d| d.entities.iter().any(|x| x.id == e && !x.disabled));
        hub.ha_show(&id, &light, false, Source::User).await.unwrap();
        wait(&hub, "élément masqué", |h| !shown(h, &light)).await;
        hub.ha_show(&id, &light, true, Source::User).await.unwrap();
        wait(&hub, "élément affiché", |h| shown(h, &light) && h.ha_device(&id).unwrap().online).await;
        // Arrêt et redémarrage : tout revient, sans rien ressaisir.
        hub.stop_ha().await;
        assert!(ha::store_path(&path).exists());
        // `.storage` existe (quelques intégrations y écrivent leurs propres fichiers), mais vide ici.
        let left: Vec<_> = std::fs::read_dir(ha::work_dir(&path).join(".storage")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "données des intégrations en clair sur le disque : {left:?}");
        hub.start_ha();
        wait(&hub, "revenu après redémarrage", |h| h.ha_device(&id).is_some_and(|d| d.online && d.on == Some(true))).await;
        let entry = hub.ha().entries[0].id.clone();
        hub.ha_remove_entry(&entry, Source::User).await.unwrap();
        wait(&hub, "retiré", |h| h.ha_devices().is_empty()).await;
        hub.stop_ha().await;
        println!("{:#?}", lines(&hub));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lance une mise à jour et attend sa fin.
    async fn updated(hub: &Arc<Hub>, force: bool) -> ha::HaUpdate {
        hub.ha_update("2027.1.0", force, Source::User).unwrap();
        until(hub, "mise à jour finie", |h| h.ha().update.step.is_none() && h.ha().state == HaState::Ready && h.ha().entries.len() == 3 && h.ha_devices().iter().all(|d| d.online)).await;
        hub.ha().update
    }

    fn version(hub: &Hub) -> String {
        hub.ha().version.unwrap()
    }

    async fn store(hub: &Arc<Hub>, key: &str, data: &str) {
        let run = hub.ha.lock().unwrap().run;
        hub.ha_event(run, json!({ "event": "store", "key": key, "data": data })).await;
    }

    fn stored(path: &std::path::Path, key: &str) -> Option<String> {
        let (plain, _) = protect::read_file(&ha::store_path(path), ha::STORE_AS).unwrap()?;
        serde_json::from_slice::<BTreeMap<String, String>>(&plain).unwrap().get(key).cloned()
    }

    #[tokio::test]
    async fn an_update_keeps_everything_and_can_be_undone() {
        let (hub, path) = hub("update").await;
        store(&hub, "temoin", "avant").await;
        let u = hub.ha().update;
        assert_eq!((u.version.as_deref(), u.previous, u.refused), (Some("2027.1.0"), None, false));
        assert!(u.page.unwrap().ends_with("/2027.1.0"));
        assert!(hub.ha_update("2099.1.0", false, Source::User).is_err(), "seulement la version proposée");
        assert!(hub.ha_rollback(Source::User).is_err(), "rien avant");
        // Pendant qu'elle se prépare, l'ancienne sert toujours, et rien d'autre ne touche au module.
        hub.ha_update("2027.1.0", false, Source::User).unwrap();
        assert_eq!(hub.ha().state, HaState::Ready);
        assert!(hub.ha_update("2027.1.0", false, Source::User).is_err() && hub.ha_restart(Source::User).await.is_err() && hub.ha_remove_module(Source::User).await.is_err());
        until(&hub, "à jour", |h| h.ha().update.step.is_none() && h.ha_devices().iter().all(|d| d.online)).await;
        let u = hub.ha().update;
        assert_eq!((version(&hub).as_str(), u.version, u.error, u.previous.as_deref()), ("2027.1.0 (simulé)", None, None, Some("2026.12.3")));
        assert!(logged(&hub, "Mise à jour des intégrations lancée : Home Assistant 2027.1.0 (installée : 2026.12.3)"));
        assert!(logged(&hub, "Intégrations mises à jour : Home Assistant 2027.1.0, en "));
        // Les données gardées sont chiffrées comme les autres, et comptées parmi les secrets.
        let raw = std::fs::read_to_string(ha::before_path(&path)).unwrap();
        if matches!(protect::read_file(&ha::before_path(&path), ha::STORE_AS).unwrap().unwrap().1, protect::Stored::Sealed(_)) {
            assert!(!raw.contains("mot-de-passe-de-demo"));
        }
        // Une intégration retirée part aussi des données gardées.
        assert!(ha::read_before(&path).unwrap().unwrap().store["core.config_entries"].contains("mot-de-passe-de-demo-sonos"));
        hub.ha_remove_entry("entry-sonos", Source::User).await.unwrap();
        until(&hub, "données écrites", |_| !stored(&path, "core.config_entries").unwrap().contains("sonos")).await;
        assert!(!ha::stored_secrets(&path).unwrap().iter().any(|(s, _)| s.contains("sonos")) && hub.ha().update.previous.is_some());
        store(&hub, "temoin", "après").await;
        // Retour : la version d'avant, et ses données.
        hub.ha_rollback(Source::User).unwrap();
        until(&hub, "revenu", |h| h.ha().update.step.is_none() && h.ha().state == HaState::Ready).await;
        let u = hub.ha().update;
        assert_eq!((version(&hub).as_str(), u.previous, u.version.as_deref(), u.refused), ("2026.12.3 (simulé)", None, Some("2027.1.0"), true));
        assert_eq!(stored(&path, "temoin").as_deref(), Some("avant"));
        assert!(!ha::before_path(&path).exists() && logged(&hub, "Home Assistant 2026.12.3 remis en service"));
        // Refusée, mais elle peut être redemandée.
        assert_eq!(updated(&hub, false).await.previous.as_deref(), Some("2026.12.3"));
        assert_eq!(Config::load(&path).unwrap().ha.unwrap().refused, None);
    }

    #[tokio::test]
    async fn a_bad_update_changes_nothing() {
        let (hub, path) = hub("bad-update").await;
        store(&hub, "temoin", "avant").await;
        let lost = || vec![ha::HaBroken { name: "Sonos".into(), why: "Home Assistant ne la propose plus".into() }];
        type Fault = fn(&mut update::Fake);
        let faults: [(&str, bool, Fault); 4] = [
            ("Internet ne répond pas", false, |f| f.offline = true),
            ("en clair sur le disque", true, |f| f.unfit = true),
            ("elle ne démarre pas avec tes intégrations", true, |f| f.dead = Some("2027.1.0".into())),
            ("ferait perdre des intégrations", true, |f| f.sick = Some(("2027.1.0".into(), "entry-tado".into()))),
        ];
        for (why, refused, fault) in faults {
            {
                let mut s = hub.ha.lock().unwrap();
                (s.upd.fake.offline, s.upd.fake.unfit, s.upd.fake.dead, s.upd.fake.sick) = (false, false, None, None);
                fault(&mut s.upd.fake);
            }
            let u = updated(&hub, false).await;
            assert!(u.error.as_deref().is_some_and(|e| e.contains(why)), "{why} : {u:?}");
            assert_eq!((version(&hub).as_str(), u.refused, u.previous), ("2026.12.3 (simulé)", refused, None), "{why}");
            assert_eq!(stored(&path, "temoin").as_deref(), Some("avant"), "{why}");
            assert!(logged(&hub, "annulée, la version 2026.12.3 reste en service"));
        }
        // Une intégration tombe avec la nouvelle version : elle est nommée, et on peut l'accepter.
        let u = hub.ha().update;
        assert_eq!((u.broken.len(), u.broken[0].why.as_str()), (1, "Version non prise en charge"));
        assert_eq!(Config::load(&path).unwrap().ha.unwrap().refused.as_deref(), Some("2027.1.0"));
        let u = updated(&hub, true).await;
        assert_eq!((version(&hub).as_str(), u.error, u.broken.len(), u.previous.as_deref()), ("2027.1.0 (simulé)", None, 1, Some("2026.12.3")));
        // L'essai à part le voit d'avance : rien n'a été arrêté.
        hub.ha_rollback(Source::User).unwrap();
        until(&hub, "revenu", |h| h.ha().update.step.is_none() && h.ha().state == HaState::Ready && h.ha().entries.len() == 3).await;
        {
            let mut s = hub.ha.lock().unwrap();
            (s.upd.fake.sick, s.upd.fake.broken) = (None, lost());
        }
        let run = hub.ha.lock().unwrap().run;
        let u = updated(&hub, false).await;
        assert_eq!((u.broken, hub.ha.lock().unwrap().run), (lost(), run));
        assert_eq!(updated(&hub, true).await.error, None);
    }

    /// Vraie mise à jour : d'une version plus ancienne à la dernière publiée, avec la fausse lampe déjà
    /// ajoutée, puis retour. `HOMESMART_INTEGRATIONS` vers un dossier à part (environ 1,5 Go) :
    /// `cargo test --lib real_update -- --ignored --nocapture`.
    #[cfg(feature = "server")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "télécharge deux versions de Home Assistant"]
    async fn real_update_and_back() {
        const OLD: &str = "2026.11.3";
        assert!(std::env::var_os("HOMESMART_INTEGRATIONS").is_some(), "indique un dossier d'essai");
        let module = install::module_dir();
        let t0 = Instant::now();
        let say = move |what: &str| println!("[{:5.1} s] {what}", t0.elapsed().as_secs_f64());
        if install::installed(&module).is_none_or(|i| i.current.homeassistant != OLD) {
            let d = module.clone();
            tokio::task::spawn_blocking(move || install::uninstall(&d).and_then(|()| install::install(&d, OLD, &|_| {}))).await.unwrap().unwrap();
            say("version ancienne installée");
        }
        let heard = fake_lamp().await;
        let dir = std::env::temp_dir().join(format!("homesmart-hub-ha-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("homesmart.json");
        Config { ha: Some(HaConfig::default()), ..Default::default() }.save(&path).unwrap();
        async fn wait(hub: &Hub, what: &str, within: u64, pred: impl Fn(&Hub) -> bool) {
            let (t0, mut step) = (Instant::now(), None);
            while !pred(hub) {
                let now = hub.ha().update.step;
                if now != step {
                    println!("    {:5.1} s : {}", t0.elapsed().as_secs_f64(), now.as_deref().unwrap_or("-"));
                    step = now;
                }
                assert!(t0.elapsed() < Duration::from_secs(within), "{what} : délai dépassé ; {:?} ; {:#?}", hub.ha(), lines(hub));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let light = |h: &Hub| h.ha_devices().first().and_then(|d| h.ha_device(&d.id)).filter(|d| d.online).and_then(|d| Some((d.id.clone(), d.entities.iter().find(|e| e.id.starts_with("light."))?.id.clone())));
        // La lampe obéit, et reçoit bien la valeur.
        async fn obeys(hub: &Hub, heard: &Mutex<Vec<String>>, light: (String, String), level: i64) {
            hub.ha_set(&light.0, &light.1, "brightness", json!(level), false, Source::User).await.unwrap();
            wait(hub, "luminosité", 30, |_| heard.lock().unwrap().iter().any(|r| r.contains(&format!(r#""brightness":{level}"#)))).await;
        }
        let hub = Hub::new(path.clone()).unwrap();
        hub.start_ha();
        wait(&hub, "prêt", 90, |h| h.ha().state == HaState::Ready).await;
        assert_eq!(hub.ha().version.as_deref(), Some(OLD));
        let form = hub.ha_open(HaOpen::Add { domain: "elgato".into() }, Source::User).await.unwrap();
        assert_eq!(hub.ha_next(&form.flow, Some(json!({ "host": "127.0.0.1" })), Source::User).await.unwrap().kind, "done");
        wait(&hub, "lampe", 30, |h| light(h).is_some()).await;
        let first = light(&hub).unwrap();
        obeys(&hub, &heard, first.clone(), 41).await;
        say("lampe ajoutée avec l'ancienne version");

        hub.ha_check_update(Source::User).await.unwrap();
        let to = hub.ha().update.version.expect("une version plus récente est publiée");
        hub.ha_update(&to, false, Source::User).unwrap();
        // L'ancienne version sert pendant le téléchargement.
        obeys(&hub, &heard, first.clone(), 42).await;
        assert!(hub.ha().update.step.is_some(), "la mise à jour est encore en cours");
        wait(&hub, "mise à jour", 900, |h| h.ha().update.step.is_none()).await;
        let u = hub.ha().update;
        assert_eq!((u.error, u.broken, hub.ha().version, u.previous.as_deref()), (None, Vec::new(), Some(to.clone()), Some(OLD)), "{:#?}", lines(&hub));
        wait(&hub, "lampe revenue", 30, |h| light(h).is_some()).await;
        assert_eq!(light(&hub).unwrap(), first, "même appareil, mêmes identifiants");
        obeys(&hub, &heard, first.clone(), 43).await;
        say("à jour, la lampe obéit");

        hub.ha_rollback(Source::User).unwrap();
        wait(&hub, "retour", 300, |h| h.ha().update.step.is_none()).await;
        assert_eq!((hub.ha().version.as_deref(), hub.ha().update.error), (Some(OLD), None), "{:#?}", lines(&hub));
        wait(&hub, "lampe revenue", 30, |h| light(h).is_some()).await;
        obeys(&hub, &heard, light(&hub).unwrap(), 44).await;
        say("revenu, la lampe obéit");
        hub.stop_ha().await;
        assert!(!module.join(ha::install::TRIAL).exists() && ["venv", "venv2", "venv3"].iter().filter(|s| module.join(s).exists()).count() == 1);
        println!("{:#?}", lines(&hub));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn removing_the_module_forgets_everything() {
        let (hub, path) = hub("remove").await;
        until(&hub, "données écrites", |_| ha::store_path(&path).exists()).await;
        updated(&hub, false).await;
        assert!(ha::before_path(&path).exists());
        hub.ha_remove_module(Source::User).await.unwrap();
        assert!(!ha::before_path(&path).exists());
        assert_eq!(hub.ha().state, HaState::Absent);
        assert!(hub.ha_devices().is_empty() && !ha::store_path(&path).exists() && !ha::work_dir(&path).exists());
        assert!(Config::load(&path).unwrap().ha.is_none());
        assert!(hub.ha_power(LAMP, true, true, Source::User).await.is_err());
        assert!(logged(&hub, "Module retiré : 3 intégration(s) et 3 appareil(s) oubliés"));
    }
}
