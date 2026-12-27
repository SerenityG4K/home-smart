//! Mise à jour du module des intégrations, et retour à la version d'avant.
//!
//! La nouvelle version s'installe à côté, puis s'essaie à vide (`ha::trial`) : pendant ce temps,
//! l'ancienne sert toujours. La bascule garde une copie chiffrée des données (une version plus
//! ancienne ne relit pas ce qu'une plus récente écrit), puis vérifie que chaque intégration qui
//! marchait marche encore ; sinon tout revient comme avant, données comprises.
//!
//! Rien n'est mis à jour sans demande, sauf quand HomeSmart lui-même vient d'être mis à jour et a été
//! essayé avec une version plus récente que celle installée.

use super::*;
use crate::ha::install::{Env, Installed};
use crate::ha::versions::{self, newer, Offer};
use crate::ha::{trial, Before, HaBroken, HaEntry, HaUpdate, HA_VERSION};

/// Temps laissé à la nouvelle version pour démarrer avec les intégrations.
const START: Duration = Duration::from_secs(300);
/// Une vérification par jour, un peu moins pour ne pas glisser d'heure en heure.
const DAY: Duration = Duration::from_secs(20 * 3600);
/// Version proposée par l'hôte simulé.
const SIM_NEXT: &str = "2027.1.0";

/// Ce que le hub sait des mises à jour du module.
#[derive(Default)]
pub(super) struct Upd {
    offer: Offer,
    checked: Option<String>,
    checked_at: Option<Instant>,
    /// Dernière mise à jour lancée toute seule.
    auto_at: Option<Instant>,
    /// Mise à jour ou retour en cours.
    busy: bool,
    step: Option<String>,
    error: Option<String>,
    broken: Vec<HaBroken>,
    /// Données gardées d'avant la dernière mise à jour : leur version et leur heure.
    kept: Option<(String, String)>,
    pub(super) fake: Fake,
}

/// Versions installées de l'hôte simulé, et pannes voulues par les essais.
#[derive(Default)]
pub(super) struct Fake {
    installed: Option<Installed>,
    /// Le téléchargement échoue.
    pub(super) offline: bool,
    /// La nouvelle version ne convient pas.
    pub(super) unfit: bool,
    /// Elle ne ferait plus marcher ces intégrations.
    pub(super) broken: Vec<HaBroken>,
    /// Elle passe l'essai, mais ne démarre pas avec les vraies données.
    pub(super) dead: Option<String>,
    /// Elle démarre, mais cette intégration-là tombe en panne.
    pub(super) sick: Option<(String, String)>,
}

/// Pourquoi une mise à jour n'a pas abouti.
enum Halt {
    /// Réseau, disque : à retenter.
    Later(anyhow::Error),
    /// Cette version ne convient pas ici.
    Unfit(anyhow::Error),
    /// Elle ne ferait plus marcher ces intégrations.
    Broken(Vec<HaBroken>),
}

fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Dans cet état, l'intégration ne marche pas, et réessayer n'y changera rien.
fn failed(e: &HaEntry) -> bool {
    matches!(e.state.as_str(), "setup_error" | "migration_error" | "failed_unload")
}

/// Intégrations qui marchaient et ne marchent plus. Un appareil éteint (« setup_retry ») ne compte pas.
fn newly_broken(before: &[HaEntry], after: &[HaEntry]) -> Vec<HaBroken> {
    let mut out = Vec::new();
    for b in before.iter().filter(|b| !b.disabled && !failed(b)) {
        let why = match after.iter().find(|a| a.id == b.id) {
            None => "elle a disparu".to_string(),
            Some(a) if failed(a) || (a.state == "not_loaded" && b.state == "loaded") => Some(a.problem.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| "elle ne démarre plus".into()),
            Some(_) => continue,
        };
        out.push(HaBroken { name: if b.title == b.integration { b.title.clone() } else { format!("{} ({})", b.integration, b.title) }, why });
    }
    out
}

fn listed(broken: &[HaBroken]) -> String {
    broken.iter().map(|b| format!("{} : {}", b.name, b.why)).collect::<Vec<_>>().join(" ; ")
}

impl Hub {
    // ---- État --------------------------------------------------------------------------------

    fn ha_conf(&self) -> Result<HaConfig> {
        self.config.lock().unwrap().ha.clone().ok_or_else(|| anyhow!("le module des intégrations n'est pas installé"))
    }

    pub(super) fn ha_installed(&self, sim: bool) -> Option<Installed> {
        if sim {
            let i = self.ha.lock().unwrap().upd.fake.installed.clone();
            return Some(i.unwrap_or_else(|| Installed::new(Env::new(HA_VERSION, "venv"))));
        }
        install::installed(&install::module_dir())
    }

    /// Change ce qui est installé : quelle version sert, laquelle est gardée.
    fn ha_install_as(&self, sim: bool, change: impl FnOnce(&mut Installed) -> Result<()>) -> Result<()> {
        let mut i = self.ha_installed(sim).ok_or_else(|| anyhow!("le module a disparu du disque"))?;
        change(&mut i)?;
        if sim {
            self.ha.lock().unwrap().upd.fake.installed = Some(i);
            return Ok(());
        }
        install::save(&install::module_dir(), &i)
    }

    /// Version à installer : celle essayée avec ce HomeSmart, ou plus récente si les données en viennent.
    pub(super) fn ha_wanted(&self) -> String {
        let last = self.config.lock().unwrap().ha.as_ref().and_then(|c| c.version.clone());
        last.filter(|v| newer(v, HA_VERSION)).unwrap_or_else(|| HA_VERSION.into())
    }

    pub(super) fn ha_busy(&self) -> Result<()> {
        if self.ha.lock().unwrap().upd.busy {
            bail!("mise à jour des intégrations en cours : attends la fin");
        }
        Ok(())
    }

    /// Relit ce qui est gardé sur le disque, au démarrage du module.
    pub(super) fn ha_recall(&self, sim: bool) {
        let kept = ha::read_before(&self.config_path).unwrap_or_else(|e| {
            tracing::warn!("intégrations : données d'avant la mise à jour illisibles : {e:#}");
            None
        });
        {
            let mut s = self.ha.lock().unwrap();
            s.upd.kept = kept.map(|b| (b.version, b.at));
            if sim && s.upd.offer == Offer::default() {
                s.upd.offer.version = Some(SIM_NEXT.into());
                s.upd.checked = Some(now());
            }
        }
        self.ha_show_update();
    }

    /// La version `v` vient de démarrer.
    pub(super) fn ha_started(&self, v: &str) {
        self.ha.lock().unwrap().catalog = None;
        let changed = {
            let mut c = self.config.lock().unwrap();
            c.ha.as_mut().filter(|c| versions::is_stable(v) && c.version.as_deref() != Some(v)).map(|c| c.version = Some(v.into())).is_some()
        };
        if changed {
            self.persist();
        }
    }

    /// Remet à jour ce que voient les clients.
    fn ha_show_update(&self) {
        let Ok(cfg) = self.ha_conf() else { return };
        let Some(i) = self.ha_installed(cfg.sim) else { return };
        {
            let mut s = self.ha.lock().unwrap();
            let u = &s.upd;
            let version = u.offer.version.clone().filter(|v| newer(v, &i.current.homeassistant));
            // Revenir demande les deux : la version d'avant, et les données qu'elle sait lire.
            let back = i.previous.as_ref().zip(u.kept.as_ref()).filter(|(p, (v, _))| p.homeassistant == *v);
            s.view.update = HaUpdate {
                page: version.as_deref().map(ha::page_of),
                refused: version.is_some() && version == cfg.refused,
                version,
                later: u.offer.later.clone().filter(|v| newer(v, &i.current.homeassistant)),
                step: u.step.clone(),
                error: u.error.clone(),
                broken: u.broken.clone(),
                previous: back.map(|(p, _)| p.homeassistant.clone()),
                since: back.map(|(_, (_, at))| at.clone()),
                checked: u.checked.clone(),
            };
        }
        self.ha_changed();
    }

    fn ha_step(&self, step: String) {
        {
            let mut s = self.ha.lock().unwrap();
            s.upd.step = Some(step.clone());
            s.view.update.step = Some(step);
        }
        self.ha_changed();
    }

    /// Réserve le module pour une mise à jour ou un retour.
    fn ha_begin(&self, step: &str) -> Result<()> {
        {
            let mut s = self.ha.lock().unwrap();
            if s.upd.busy {
                bail!("mise à jour des intégrations déjà en cours");
            }
            if !matches!(s.view.state, HaState::Ready | HaState::Failed) {
                bail!("le module des intégrations démarre : réessaie dans un instant");
            }
            s.upd.busy = true;
            (s.upd.error, s.upd.broken) = (None, Vec::new());
            (s.view.update.error, s.view.update.broken) = (None, Vec::new());
        }
        self.ha_step(step.into());
        Ok(())
    }

    fn ha_end(&self, error: Option<String>, broken: Vec<HaBroken>) {
        {
            let mut s = self.ha.lock().unwrap();
            (s.upd.busy, s.upd.step, s.upd.error, s.upd.broken) = (false, None, error, broken);
        }
        self.ha_show_update();
    }

    fn ha_refuse(&self, version: Option<&str>) {
        if let Some(c) = self.config.lock().unwrap().ha.as_mut() {
            c.refused = version.map(str::to_string);
        }
        self.persist();
    }

    // ---- Vérification ------------------------------------------------------------------------

    /// Cherche une version plus récente, sans rien installer.
    pub async fn ha_check_update(&self, source: Source) -> Result<()> {
        let cfg = self.ha_conf()?;
        let i = self.ha_installed(cfg.sim).ok_or_else(|| anyhow!("le module des intégrations n'est pas installé"))?;
        // Pas plus d'une demande par minute à PyPI.
        if self.ha.lock().unwrap().upd.checked_at.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return Ok(());
        }
        let current = i.current.homeassistant;
        let offer = if cfg.sim {
            Offer { version: Some(SIM_NEXT.to_string()).filter(|v| newer(v, &current)), later: None }
        } else {
            let from = current.clone();
            tokio::task::spawn_blocking(move || versions::fetch(&from)).await??
        };
        let new = offer.version.clone();
        {
            let mut s = self.ha.lock().unwrap();
            (s.upd.offer, s.upd.checked, s.upd.checked_at) = (offer, Some(now()), Some(Instant::now()));
        }
        let said = match &new {
            Some(v) => format!("Mise à jour des intégrations disponible : Home Assistant {v} (installée : {current})"),
            None => format!("Intégrations à jour : Home Assistant {current}"),
        };
        if new.is_some() && cfg.announced != new {
            if let Some(c) = self.config.lock().unwrap().ha.as_mut() {
                c.announced = new.clone();
            }
            self.persist();
            self.log(Level::Info, source, HA_ID, said);
        } else if source == Source::User {
            self.log(Level::Info, source, HA_ID, said);
        }
        self.ha_show_update();
        Ok(())
    }

    /// Une fois par heure : ce qui doit se faire tout seul.
    pub(in crate::hub) fn watch_ha(self: &Arc<Self>) {
        let hub = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(90)).await;
            // Reste d'une mise à jour coupée. Réservé : jamais pendant qu'une autre se prépare.
            if hub.ha_conf().is_ok_and(|c| !c.sim) && install::untidy(&install::module_dir()) && !std::mem::replace(&mut hub.ha.lock().unwrap().upd.busy, true) {
                hub.ha_tidy(false, false).await;
                hub.ha.lock().unwrap().upd.busy = false;
            }
            loop {
                hub.ha_daily().await;
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
    }

    async fn ha_daily(self: &Arc<Self>) {
        let Ok(cfg) = self.ha_conf() else { return };
        if cfg.sim || self.ha_busy().is_err() || !matches!(self.ha().state, HaState::Ready | HaState::Failed) {
            return;
        }
        let Some(i) = self.ha_installed(false) else { return };
        // HomeSmart a été mis à jour, et compte sur une version plus récente.
        let to = self.ha_wanted();
        let due = newer(&to, &i.current.homeassistant) || !i.current.python_is_current();
        let recent = |t: Option<Instant>| t.is_some_and(|t| t.elapsed() < DAY);
        let (auto_at, checked_at) = {
            let s = self.ha.lock().unwrap();
            (s.upd.auto_at, s.upd.checked_at)
        };
        if due && cfg.refused.as_deref() != Some(to.as_str()) && !recent(auto_at) {
            self.ha.lock().unwrap().upd.auto_at = Some(Instant::now());
            // Jamais un retour en arrière : seul Python peut être en cause.
            let to = if newer(&i.current.homeassistant, &to) { i.current.homeassistant } else { to };
            if let Err(e) = self.ha_update_to(&to, false, Source::System) {
                tracing::warn!("intégrations : mise à jour non lancée : {e:#}");
            }
            return;
        }
        if !recent(checked_at) {
            if let Err(e) = self.ha_check_update(Source::System).await {
                tracing::warn!("intégrations : vérification des mises à jour : {e:#}");
            }
        }
    }

    // ---- Mise à jour -------------------------------------------------------------------------

    /// Installe la version proposée. `force` : même si des intégrations ne marchent plus avec elle.
    pub fn ha_update(self: &Arc<Self>, version: &str, force: bool, source: Source) -> Result<()> {
        if self.ha().update.version.as_deref() != Some(version) {
            bail!("cette version n'est plus proposée : vérifie de nouveau les mises à jour");
        }
        self.ha_update_to(version, force, source)
    }

    fn ha_update_to(self: &Arc<Self>, to: &str, force: bool, source: Source) -> Result<()> {
        let sim = self.ha_conf()?.sim;
        let from = self.ha_installed(sim).ok_or_else(|| anyhow!("le module des intégrations n'est pas installé"))?.current.homeassistant;
        self.ha_begin("Préparation")?;
        let forced = if force { ", même si des intégrations ne marchent plus" } else { "" };
        self.log(Level::Info, source, HA_ID, format!("Mise à jour des intégrations lancée : Home Assistant {to} (installée : {from}){forced}"));
        let (hub, to) = (self.clone(), to.to_string());
        tokio::spawn(journal::ACTOR.scope(journal::current_actor(), async move {
            let t0 = Instant::now();
            let r = hub.ha_upgrade(sim, &from, &to, force).await;
            hub.ha_tidy(sim, r.is_ok()).await;
            let (error, broken) = match r {
                Ok(broken) => {
                    hub.ha_refuse(None);
                    let left = if broken.is_empty() { String::new() } else { format!(" ; ne marche plus : {}", listed(&broken)) };
                    hub.log(Level::Info, Source::System, HA_ID, format!("Intégrations mises à jour : Home Assistant {to}, en {}{left}", crate::kinds::fmt_secs(t0.elapsed().as_secs())));
                    return hub.ha_end(None, broken);
                }
                Err(Halt::Later(e)) => (format!("{e:#}"), Vec::new()),
                Err(Halt::Unfit(e)) => {
                    hub.ha_refuse(Some(&to));
                    (format!("La version {to} ne convient pas : {e:#}"), Vec::new())
                }
                Err(Halt::Broken(b)) => {
                    hub.ha_refuse(Some(&to));
                    (format!("La version {to} ferait perdre des intégrations"), b)
                }
            };
            let detail = if broken.is_empty() { String::new() } else { format!(" ({})", listed(&broken)) };
            hub.log(Level::Warning, Source::System, HA_ID, format!("Mise à jour des intégrations annulée, la version {from} reste en service. {error}{detail}"));
            hub.ha_end(Some(error), broken);
        }));
        Ok(())
    }

    /// Rend les intégrations qui ne marchent plus (seulement avec `force`).
    async fn ha_upgrade(self: &Arc<Self>, sim: bool, from: &str, to: &str, force: bool) -> Result<Vec<HaBroken>, Halt> {
        let env = self.ha_prepare(sim, to).await.map_err(Halt::Later)?;
        self.ha_step("Essai à part, sans tes appareils".into());
        let broken = self.ha_trial(sim, &env, &self.ha_tried(&self.ha().entries)).await.map_err(Halt::Unfit)?;
        if !force && !broken.is_empty() {
            return Err(Halt::Broken(broken));
        }

        self.ha_step(format!("Passage à la version {to}"));
        // Relues maintenant : tu as pu en retirer une pendant l'essai.
        let before: Vec<HaEntry> = self.ha().entries;
        self.stop_ha().await;
        let kept = self.ha_keep(from).await.and_then(|()| self.ha_install_as(sim, |i| {
            i.adopt(env);
            Ok(())
        }));
        self.start_ha();
        kept.map_err(Halt::Later)?;
        let broken = async {
            self.ha_up().await?;
            let now: ha::HaView = serde_json::from_value(json!({ "state": "ready", "entries": self.ha_call("status", json!({}), QUICK).await?["entries"] }))?;
            Ok::<_, anyhow::Error>(newly_broken(&before, &now.entries))
        }
        .await;
        let halt = match broken {
            Ok(b) if b.is_empty() || force => return Ok(b),
            Ok(b) => Halt::Broken(b),
            Err(e) => Halt::Unfit(e),
        };
        self.ha_step(format!("Retour à la version {from}"));
        match self.ha_come_back(sim).await {
            Ok(()) => Err(halt),
            Err(e) => Err(Halt::Unfit(e.context(format!("le retour à la version {from} a échoué aussi")))),
        }
    }

    async fn ha_prepare(self: &Arc<Self>, sim: bool, to: &str) -> Result<Env> {
        if sim {
            for what in ["Python", "le cœur de Home Assistant"] {
                self.ha_step(format!("Téléchargement : {what}"));
                tokio::time::sleep(Duration::from_millis(if cfg!(test) { 30 } else { 2500 })).await;
            }
            if self.ha.lock().unwrap().upd.fake.offline {
                bail!("Internet ne répond pas (pypi.org et github.com sont nécessaires)");
            }
            let slot = self.ha_installed(true).map_or("venv", |i| i.free());
            return Ok(Env::new(to, slot));
        }
        let (h, to) = (self.clone(), to.to_string());
        tokio::task::spawn_blocking(move || install::prepare(&install::module_dir(), &to, &|_, what| h.ha_step(format!("Téléchargement : {what}")))).await?
    }

    /// Intégrations à essayer : domaine et nom. Celles qui sont déjà en panne ne retiennent rien.
    fn ha_tried(&self, entries: &[HaEntry]) -> Vec<(String, String)> {
        let mut out: BTreeMap<String, String> = entries.iter().filter(|e| !e.disabled && !failed(e)).map(|e| (e.domain.clone(), e.integration.clone())).collect();
        if entries.is_empty() {
            // Le module ne démarre plus : d'après ses données.
            out = ha::domains_in(&self.ha.lock().unwrap().store).into_iter().map(|d| (d.clone(), d)).collect();
        }
        out.into_iter().collect()
    }

    async fn ha_trial(&self, sim: bool, env: &Env, tried: &[(String, String)]) -> Result<Vec<HaBroken>> {
        let step = |n: usize| self.ha_step(format!("Essai à part : {} ({n} sur {})", tried[n - 1].1, tried.len()));
        if sim {
            for n in 1..=tried.len() {
                step(n);
                tokio::time::sleep(Duration::from_millis(if cfg!(test) { 10 } else { 900 })).await;
            }
            let s = self.ha.lock().unwrap();
            anyhow::ensure!(!s.upd.fake.unfit, "elle écrit des mots de passe en clair sur le disque");
            return Ok(s.upd.fake.broken.clone());
        }
        trial::run(&install::module_dir(), env, tried, step).await
    }

    /// Garde une copie chiffrée des données, telles que la version `from` les laisse.
    async fn ha_keep(&self, from: &str) -> Result<()> {
        let (path, from, at) = (self.config_path.clone(), from.to_string(), now());
        let kept = (from.clone(), at.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            let store = match protect::read_file(&ha::store_path(&path), ha::STORE_AS)? {
                Some((plain, _)) => serde_json::from_slice(&plain)?,
                None => BTreeMap::new(),
            };
            ha::write_before(&path, &Before { version: from, at, store })
        })
        .await?
        .context("copie des données des intégrations")?;
        self.ha.lock().unwrap().upd.kept = Some(kept);
        Ok(())
    }

    /// Attend que le module soit prêt.
    async fn ha_up(&self) -> Result<()> {
        let t0 = Instant::now();
        loop {
            match self.ha().state {
                HaState::Ready => return Ok(()),
                HaState::Failed => bail!("elle ne démarre pas avec tes intégrations"),
                _ if t0.elapsed() > START => bail!("elle ne finit pas de démarrer"),
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    /// Remet la version d'avant et ses données, et attend qu'elle ait démarré.
    async fn ha_come_back(self: &Arc<Self>, sim: bool) -> Result<()> {
        self.stop_ha().await;
        let path = self.config_path.clone();
        // Les données d'abord : coupée ici, la nouvelle version sait encore les lire, l'inverse non.
        let r = tokio::task::spawn_blocking(move || -> Result<()> {
            let b = ha::read_before(&path)?.ok_or_else(|| anyhow!("ses données ne sont plus là"))?;
            protect::write_file(&ha::store_path(&path), ha::STORE_AS, &serde_json::to_vec(&b.store)?).map(drop)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r)
        .and_then(|()| self.ha_install_as(sim, Installed::back));
        if r.is_ok() {
            self.ha_drop_before();
        }
        self.start_ha();
        r?;
        self.ha_up().await
    }

    fn ha_drop_before(&self) {
        let _ = std::fs::remove_file(ha::before_path(&self.config_path));
        self.ha.lock().unwrap().upd.kept = None;
    }

    /// Une intégration retirée l'est aussi des données gardées : ses mots de passe ne restent nulle part.
    pub(super) async fn ha_forget_before(&self, entry: &str) {
        let (path, entry) = (self.config_path.clone(), entry.to_string());
        let r = tokio::task::spawn_blocking(move || -> Result<()> {
            let Some(mut b) = ha::read_before(&path)? else { return Ok(()) };
            const KEY: &str = "core.config_entries";
            let Some(text) = b.store.get(KEY) else { return Ok(()) };
            let mut v: Value = serde_json::from_str(text)?;
            v["data"]["entries"].as_array_mut().ok_or_else(|| anyhow!("liste des intégrations absente"))?.retain(|e| e["entry_id"] != entry.as_str());
            b.store.insert(KEY.into(), v.to_string());
            ha::write_before(&path, &b)
        })
        .await;
        if let Err(e) = r.map_err(anyhow::Error::from).and_then(|r| r) {
            tracing::warn!("intégrations : données d'avant la mise à jour effacées ({e:#})");
            self.ha_drop_before();
            self.ha_show_update();
        }
    }

    /// Mise à jour faite malgré une panne, puis une intégration retirée : l'avertissement a servi. Ce qui
    /// reste en panne le dit sur sa propre ligne.
    pub(super) fn ha_forget_broken(&self) {
        {
            let mut s = self.ha.lock().unwrap();
            if s.upd.busy || s.upd.error.is_some() || s.upd.broken.is_empty() {
                return;
            }
            s.upd.broken.clear();
        }
        self.ha_show_update();
    }

    async fn ha_tidy(&self, sim: bool, updated: bool) {
        if sim {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            let dir = install::module_dir();
            install::tidy(&dir);
            if updated {
                install::forget_downloads(&dir);
            }
        })
        .await;
    }

    /// Revient à la version d'avant la dernière mise à jour, avec les intégrations d'alors.
    pub fn ha_rollback(self: &Arc<Self>, source: Source) -> Result<()> {
        let sim = self.ha_conf()?.sim;
        let u = self.ha().update;
        let (Some(to), Some(at)) = (u.previous, u.since) else { bail!("aucune version d'avant à remettre") };
        let from = self.ha_installed(sim).ok_or_else(|| anyhow!("le module des intégrations n'est pas installé"))?.current.homeassistant;
        self.ha_begin(&format!("Retour à la version {to}"))?;
        self.log(Level::Warning, source, HA_ID, format!("Retour demandé à Home Assistant {to} (installée : {from}), avec les intégrations telles qu'elles étaient le {}", ha::when(&at)));
        let hub = self.clone();
        tokio::spawn(journal::ACTOR.scope(journal::current_actor(), async move {
            let r = hub.ha_come_back(sim).await;
            hub.ha_tidy(sim, false).await;
            match r {
                Ok(()) => {
                    // Toi seul peux la relancer, une fois refusée.
                    hub.ha_refuse(Some(&from));
                    hub.log(Level::Info, Source::System, HA_ID, format!("Home Assistant {to} remis en service"));
                    hub.ha_end(None, Vec::new());
                }
                Err(e) => {
                    let e = format!("Le retour à la version {to} a échoué : {e:#}");
                    hub.log(Level::Warning, Source::System, HA_ID, e.clone());
                    hub.ha_end(Some(e), Vec::new());
                }
            }
        }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_worked_and_no_longer_does_counts() {
        let e = |id: &str, state: &str, problem: &str| HaEntry { id: id.into(), domain: "hue".into(), title: id.into(), integration: "Hue".into(), state: state.into(), problem: problem.into(), ..Default::default() };
        let before = [e("a", "loaded", ""), e("b", "loaded", ""), e("c", "setup_error", "déjà en panne"), e("d", "loaded", ""), e("e", "setup_retry", "Injoignable"), e("f", "loaded", "")];
        let after = [e("a", "loaded", ""), e("b", "migration_error", "Trop ancienne"), e("c", "setup_error", "déjà en panne"), e("d", "setup_retry", "Injoignable"), e("e", "not_loaded", "")];
        let broken = newly_broken(&before, &after);
        assert_eq!(listed(&broken), "Hue (b) : Trop ancienne ; Hue (f) : elle a disparu");
        let off = HaEntry { disabled: true, ..e("a", "not_loaded", "") };
        assert!(newly_broken(&[off], &[]).is_empty());
    }
}
