//! Freebox dans le hub : association, relevés et commandes (`crate::freebox` parle à la box).
//!
//! Un seul acteur, tant qu'une Freebox est associée. Il relit la connexion toutes les 3 s quand
//! quelqu'un regarde la page, toutes les 30 s sinon ; le reste (appareils du réseau, Wi-Fi, appels,
//! disques) moins souvent.
//!
//! Au journal, avec leur origine : l'association et le retrait, le Wi-Fi et le redémarrage demandés
//! ici (réussis, refusés ou échoués), et ce que la box fait sans HomeSmart (Internet coupé puis
//! rétabli, box injoignable, Wi-Fi changé ailleurs, nouvel appareil sur le réseau).

use super::{Event, Hub, Level, Source};
use crate::discovery::now_ms;
use crate::freebox::{self, Answer, CallKind, Client, Connection, Disk, Error, FreeboxConfig, LanDevice, PhoneCall, Rights, System, Wifi};
use crate::journal;
use crate::kinds::fmt_secs;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// Identifiant de la Freebox dans le journal et les événements.
pub const FREEBOX_ID: &str = "freebox";

/// La page est regardée tant qu'elle a été lue il y a moins de :
const WATCHED: Duration = Duration::from_secs(8);
/// Débits gardés : 10 minutes.
const RATES_FOR: Duration = Duration::from_secs(600);
/// Silence de la box avant de le dire au journal.
const SILENT_AFTER: Duration = Duration::from_secs(45);
/// Redémarrage demandé ici : silence attendu pendant ce délai.
const REBOOT_FOR: Duration = Duration::from_secs(600);
/// Délai avant que la box ne se taise vraiment.
const LEAVING_FOR: Duration = Duration::from_secs(90);
/// Temps laissé pour répondre sur l'écran de la box (elle abandonne d'elle-même avant).
const ANSWER_WITHIN: Duration = Duration::from_secs(300);

/// Débit à un instant (millisecondes Unix ; octets par seconde).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct RateSample {
    pub at: u64,
    pub down: u64,
    pub up: u64,
}

/// Où en est l'association.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Pairing {
    /// Demande en cours d'envoi.
    Asking,
    /// Question affichée sur l'écran de la Freebox.
    Waiting,
    Failed(String),
}

/// Ce que montre la page Freebox (les appareils et les appels se lisent à part).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct FreeboxView {
    pub paired: bool,
    pub online: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// Accès retiré dans Freebox OS : il faut associer de nouveau.
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub rebooting: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub pairing: Option<Pairing>,
    #[serde(default)]
    pub connection: Option<Connection>,
    #[serde(default)]
    pub system: Option<System>,
    #[serde(default)]
    pub wifi: Option<Wifi>,
    #[serde(default)]
    pub disks: Vec<Disk>,
    #[serde(default)]
    pub rights: Rights,
    pub devices_active: usize,
    pub devices_known: usize,
    /// Pourquoi la liste des appareils manque (mode bridge).
    #[serde(default)]
    pub devices_error: Option<String>,
    pub missed_calls: usize,
    #[serde(default)]
    pub rates: Vec<RateSample>,
}

enum BoxCmd {
    Wifi(bool, oneshot::Sender<Result<(), Error>>),
    Reboot(oneshot::Sender<Result<(), Error>>),
    CallsRead(oneshot::Sender<Result<(), Error>>),
    Refresh,
    Shutdown,
}

#[derive(Default)]
pub(super) struct FreeboxState {
    view: FreeboxView,
    devices: Vec<LanDevice>,
    calls: Vec<PhoneCall>,
    rates: VecDeque<RateSample>,
    tx: Option<mpsc::Sender<BoxCmd>>,
    /// Dernière lecture de la page par un client.
    watched: Option<Instant>,
    /// Association en cours : à vrai, elle s'arrête.
    cancel: Option<Arc<AtomicBool>>,
}

/// Suivi de l'acteur, pour le journal : ce qui a changé depuis le relevé précédent.
#[derive(Default)]
struct Watch {
    /// Appareils déjà vus ; vide tant que la première liste n'est pas arrivée.
    known: Option<HashSet<String>>,
    internet_lost: Option<Instant>,
    /// Box muette depuis, et si le journal l'a dit.
    silent: Option<Instant>,
    silent_told: bool,
    reboot: Option<Instant>,
    wifi: Option<bool>,
}

/// Une lecture de la box, et quand la refaire.
#[derive(Clone, Copy, PartialEq)]
enum What {
    Connection,
    Wifi,
    Devices,
    System,
    Calls,
    Disks,
}

impl What {
    const ALL: [What; 6] = [What::Connection, What::Wifi, What::Devices, What::System, What::Calls, What::Disks];

    fn every(self, watched: bool) -> Duration {
        // Dans les tests, dix fois plus vite.
        Duration::from_millis(if cfg!(test) { 100 } else { 1000 }) * match (self, watched) {
            (What::Connection, true) => 3,
            (What::Connection | What::Devices, false) => 30,
            (What::Wifi | What::Devices, true) => 10,
            (What::System | What::Calls, true) => 30,
            (What::Wifi, false) => 60,
            (What::System | What::Calls, false) => 120,
            (What::Disks, _) => 600,
        }
    }
}

enum Got {
    Connection(Connection),
    Wifi(Wifi),
    Devices(Vec<LanDevice>),
    System(System),
    Calls(Vec<PhoneCall>),
    Disks(Vec<Disk>),
}

fn read(c: &Client, what: What) -> Result<Got, Error> {
    Ok(match what {
        What::Connection => Got::Connection(c.connection()?),
        What::Wifi => Got::Wifi(c.wifi()?),
        What::Devices => Got::Devices(c.devices()?),
        What::System => Got::System(c.system()?),
        What::Calls => Got::Calls(c.calls()?),
        What::Disks => Got::Disks(c.disks()?),
    })
}

/// Appel bloquant hors du moteur tokio.
async fn blocking<T: Send + 'static>(c: &Arc<Client>, f: impl FnOnce(&Client) -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    let c = c.clone();
    tokio::task::spawn_blocking(move || f(&c)).await.unwrap_or_else(|e| Err(Error::Unreachable(format!("lecture interrompue ({e})"))))
}

impl Hub {
    // ---- Lecture -----------------------------------------------------------------------------

    /// Une Freebox est-elle associée ? (Lecture légère : elle ne compte pas comme un regard.)
    pub fn freebox_paired(&self) -> bool {
        self.config.lock().unwrap().freebox.is_some()
    }

    pub fn freebox(&self) -> FreeboxView {
        let mut s = self.freebox.lock().unwrap();
        let idle = s.watched.replace(Instant::now()).is_none_or(|t| t.elapsed() >= WATCHED);
        if let Some(tx) = s.tx.as_ref().filter(|_| idle) {
            // La page vient de s'ouvrir : des chiffres frais tout de suite.
            let _ = tx.try_send(BoxCmd::Refresh);
        }
        FreeboxView { rates: s.rates.iter().copied().collect(), ..s.view.clone() }
    }

    pub fn freebox_devices(&self) -> Vec<LanDevice> {
        self.freebox.lock().unwrap().devices.clone()
    }

    pub fn freebox_calls(&self) -> Vec<PhoneCall> {
        self.freebox.lock().unwrap().calls.clone()
    }

    // ---- Association -------------------------------------------------------------------------

    /// Demande l'accès à la Freebox ; la réponse se donne sur son écran. La suite se lit dans
    /// `FreeboxView::pairing`.
    pub fn freebox_pair(self: &Arc<Self>, source: Source) -> Result<()> {
        self.freebox_pair_at(freebox::sim::demo_port(), source)
    }

    fn freebox_pair_at(self: &Arc<Self>, sim_port: Option<u16>, source: Source) -> Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut s = self.freebox.lock().unwrap();
            if s.cancel.is_some() {
                bail!("une association est déjà en cours : réponds sur l'écran de la Freebox");
            }
            if self.freebox_paired() && !s.view.revoked {
                bail!("la Freebox est déjà associée");
            }
            s.view.pairing = Some(Pairing::Asking);
            s.cancel = Some(stop.clone());
        }
        self.log(Level::Info, source, FREEBOX_ID, "Association demandée : à accepter sur l'écran de la Freebox");
        self.emit(Event::Device(FREEBOX_ID.into()));
        let hub = self.clone();
        tokio::spawn(journal::ACTOR.scope(journal::current_actor(), async move {
            let mut paired = false;
            let failed = match hub.ask_access(sim_port, &stop).await {
                Ok(Some(cfg)) if !stop.load(Ordering::Relaxed) => {
                    paired = true;
                    let model = cfg.model.clone().unwrap_or_else(|| "Freebox".into());
                    hub.config.lock().unwrap().freebox = Some(cfg);
                    hub.persist();
                    hub.log(Level::Info, source, FREEBOX_ID, format!("Freebox associée ({model})"));
                    None
                }
                // Abandon demandé par la personne : `freebox_pair_cancel` l'a noté.
                Ok(_) => None,
                Err(e) => {
                    hub.log(Level::Warning, source, FREEBOX_ID, format!("Échec : association ({e})"));
                    Some(Pairing::Failed(e.to_string()))
                }
            };
            {
                let mut s = hub.freebox.lock().unwrap();
                s.view.pairing = failed;
                s.cancel = None;
            }
            if paired {
                hub.start_freebox();
            }
            hub.emit(Event::Device(FREEBOX_ID.into()));
        }));
        Ok(())
    }

    /// Demande, puis attente de la réponse. `None` : abandonnée d'ici.
    async fn ask_access(&self, sim_port: Option<u16>, stop: &AtomicBool) -> Result<Option<FreeboxConfig>, Error> {
        let ask = Arc::new(Client::new(sim_port, ""));
        let (token, track) = blocking(&ask, |c| c.authorize(&freebox::machine_name())).await?;
        self.freebox.lock().unwrap().view.pairing = Some(Pairing::Waiting);
        self.emit(Event::Device(FREEBOX_ID.into()));
        let refused = |why: &str| Err(Error::Refused { code: "pairing".into(), msg: why.into() });
        let (t0, mut misses) = (Instant::now(), 0);
        loop {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            match blocking(&ask, move |c| c.answer(track)).await {
                Ok(Answer::Granted) => break,
                Ok(Answer::Pending) => misses = 0,
                Ok(Answer::Denied) => return refused("demande refusée sur l'écran de la Freebox"),
                Ok(Answer::Timeout | Answer::Unknown) => return refused("personne n'a répondu à temps sur l'écran de la Freebox"),
                // Une réponse perdue n'annule pas tout.
                Err(e) if misses >= 5 || !matches!(e, Error::Unreachable(_)) => return Err(e),
                Err(_) => misses += 1,
            }
            if t0.elapsed() > ANSWER_WITHIN {
                return refused("personne n'a répondu à temps sur l'écran de la Freebox");
            }
        }
        // Le jeton doit marcher avant d'être gardé.
        let c = Arc::new(Client::new(sim_port, &token));
        let model = blocking(&c, |c| {
            let s = c.system();
            c.close();
            s
        })
        .await?
        .model;
        Ok(Some(FreeboxConfig { model: Some(model), sim_port, token }))
    }

    pub fn freebox_pair_cancel(&self, source: Source) {
        let mut s = self.freebox.lock().unwrap();
        s.view.pairing = None;
        let running = s.cancel.as_ref().is_some_and(|c| !c.swap(true, Ordering::Relaxed));
        drop(s);
        if running {
            self.log(Level::Info, source, FREEBOX_ID, "Association abandonnée");
        }
        self.emit(Event::Device(FREEBOX_ID.into()));
    }

    /// Oublie la Freebox et son jeton.
    pub fn freebox_remove(&self, source: Source) -> Result<()> {
        if self.config.lock().unwrap().freebox.take().is_none() {
            bail!("aucune Freebox associée");
        }
        let old = std::mem::take(&mut *self.freebox.lock().unwrap());
        if let Some(tx) = old.tx {
            let _ = tx.try_send(BoxCmd::Shutdown);
        }
        if let Some(c) = old.cancel {
            c.store(true, Ordering::Relaxed);
        }
        self.persist();
        self.log(Level::Info, source, FREEBOX_ID, "Freebox retirée de HomeSmart, jeton effacé");
        self.emit(Event::Removed(FREEBOX_ID.into()));
        Ok(())
    }

    // ---- Commandes ---------------------------------------------------------------------------

    pub async fn freebox_wifi(&self, on: bool, source: Source) -> Result<()> {
        self.freebox_do(if on { "Wi-Fi allumé" } else { "Wi-Fi coupé" }, source, |tx| BoxCmd::Wifi(on, tx)).await
    }

    pub async fn freebox_reboot(&self, source: Source) -> Result<()> {
        self.freebox_do("Redémarrage", source, BoxCmd::Reboot).await
    }

    pub async fn freebox_calls_read(&self, source: Source) -> Result<()> {
        self.freebox_do("Appels marqués comme lus", source, BoxCmd::CallsRead).await
    }

    /// Commande de la box, inscrite au journal : réussie, refusée ou échouée.
    async fn freebox_do(&self, what: &str, source: Source, cmd: impl FnOnce(oneshot::Sender<Result<(), Error>>) -> BoxCmd) -> Result<()> {
        let tx = self.freebox.lock().unwrap().tx.clone().ok_or_else(|| anyhow!("aucune Freebox associée"))?;
        let r = async {
            let (reply, rx) = oneshot::channel();
            let gone = || Error::Unreachable("la liaison avec la Freebox est arrêtée".into());
            tx.send(cmd(reply)).await.map_err(|_| gone())?;
            tokio::time::timeout(Duration::from_secs(40), rx).await.map_err(|_| Error::Unreachable("délai dépassé".into()))?.map_err(|_| gone())?
        }
        .await;
        match &r {
            Ok(()) => self.log(Level::Info, source, FREEBOX_ID, what),
            Err(e) if e.code() == "insufficient_rights" => self.log(Level::Warning, source, FREEBOX_ID, format!("Refusé : {what} ({e})")),
            Err(e) => self.log(Level::Warning, source, FREEBOX_ID, format!("Échec : {what} ({e})")),
        }
        self.emit(Event::Device(FREEBOX_ID.into()));
        Ok(r?)
    }

    // ---- Acteur ------------------------------------------------------------------------------

    pub(super) fn start_freebox(self: &Arc<Self>) {
        let Some(cfg) = self.config.lock().unwrap().freebox.clone() else { return };
        let (tx, rx) = mpsc::channel(16);
        let mut s = self.freebox.lock().unwrap();
        s.view = FreeboxView { paired: true, model: cfg.model.clone(), ..Default::default() };
        if cfg.token.is_empty() {
            // Fichier des secrets absent, ou venu d'une autre machine.
            (s.view.revoked, s.view.error) = (true, Some("jeton introuvable dans les secrets : associe de nouveau la Freebox".into()));
            drop(s);
            self.log(Level::Warning, Source::System, FREEBOX_ID, "Jeton introuvable (fichier des secrets absent ou venu d'un autre PC) : associe de nouveau la Freebox");
            return;
        }
        if let Some(old) = s.tx.replace(tx) {
            let _ = old.try_send(BoxCmd::Shutdown);
        }
        drop(s);
        tokio::spawn(run(self.clone(), Arc::new(Client::new(cfg.sim_port, &cfg.token)), rx));
    }

    fn freebox_take(&self, got: Got, w: &mut Watch) {
        let log = |level, msg: String| self.log(level, Source::Device, FREEBOX_ID, msg);
        let mut s = self.freebox.lock().unwrap();
        // Box retirée pendant cette lecture : rien ne doit la faire réapparaître.
        if s.tx.is_none() {
            return;
        }
        match got {
            Got::Connection(c) => {
                let now = now_ms();
                s.rates.push_back(RateSample { at: now, down: c.rate_down, up: c.rate_up });
                while s.rates.front().is_some_and(|r| now.saturating_sub(r.at) > RATES_FOR.as_millis() as u64) {
                    s.rates.pop_front();
                }
                let up = c.up;
                s.view.connection = Some(c);
                drop(s);
                match (up, w.internet_lost) {
                    (false, None) => {
                        w.internet_lost = Some(Instant::now());
                        log(Level::Warning, "Connexion Internet coupée (la Freebox répond, mais n'a plus de réseau)".into());
                    }
                    (true, Some(t)) => {
                        w.internet_lost = None;
                        log(Level::Info, format!("Connexion Internet rétablie, après {}", fmt_secs(t.elapsed().as_secs())));
                    }
                    _ => {}
                }
            }
            Got::Wifi(x) => {
                let on = x.enabled;
                s.view.wifi = Some(x);
                drop(s);
                if w.wifi.replace(on).is_some_and(|before| before != on) {
                    log(Level::Info, format!("Wi-Fi {} hors de HomeSmart", if on { "allumé" } else { "coupé" }));
                }
            }
            Got::Devices(list) => {
                (s.view.devices_active, s.view.devices_known) = (list.iter().filter(|d| d.active).count(), list.len());
                s.view.devices_error = None;
                s.devices = list.clone();
                drop(s);
                if let Some(known) = &mut w.known {
                    for d in list.iter().filter(|d| !known.contains(&d.id)) {
                        let mut about: Vec<&str> = [d.vendor.as_str(), d.ip.as_deref().unwrap_or("")].into_iter().filter(|x| !x.is_empty() && !d.name.contains(x)).collect();
                        about.push(&d.mac);
                        log(Level::Info, format!("Nouvel appareil sur le réseau : {} ({})", d.name, about.join(", ")));
                    }
                }
                // Un appareil oublié par la box puis revenu n'est pas nouveau.
                w.known.get_or_insert_with(HashSet::new).extend(list.into_iter().map(|d| d.id));
            }
            Got::System(x) => {
                let model = x.model.clone();
                s.view.model = Some(model.clone());
                s.view.system = Some(x);
                drop(s);
                let renamed = {
                    let mut cfg = self.config.lock().unwrap();
                    cfg.freebox.as_mut().filter(|f| f.model.as_ref() != Some(&model)).map(|f| f.model = Some(model)).is_some()
                };
                if renamed {
                    self.persist();
                }
            }
            Got::Calls(list) => {
                s.view.missed_calls = list.iter().filter(|c| c.new && c.kind == CallKind::Missed).count();
                s.calls = list;
            }
            Got::Disks(list) => s.view.disks = list,
        }
    }

    /// La box a répondu : fin d'un silence, s'il y en avait un.
    fn freebox_heard(&self, w: &mut Watch, rights: Rights) {
        {
            let mut s = self.freebox.lock().unwrap();
            if s.tx.is_none() {
                return;
            }
            // Elle répond encore quelques secondes après avoir accepté de redémarrer.
            let leaving = w.silent.is_none() && w.reboot.is_some_and(|t| t.elapsed() < LEAVING_FOR);
            (s.view.online, s.view.error, s.view.revoked, s.view.rebooting, s.view.rights) = (true, None, false, leaving, rights);
        }
        let Some(t) = w.silent.take() else { return };
        let away = fmt_secs(t.elapsed().as_secs());
        // Une demande restée sans effet ne doit pas expliquer une panne survenue bien plus tard.
        if w.reboot.take().is_some_and(|t| t.elapsed() < REBOOT_FOR) {
            self.log(Level::Info, Source::Device, FREEBOX_ID, format!("Freebox redémarrée, de retour après {away}"));
        } else if w.silent_told {
            self.log(Level::Info, Source::Device, FREEBOX_ID, format!("Freebox de nouveau joignable, après {away}"));
        }
        w.silent_told = false;
    }

    /// La box ne répond pas, ou refuse tout l'accès.
    fn freebox_silent(&self, w: &mut Watch, e: &Error) {
        let first = {
            let mut s = self.freebox.lock().unwrap();
            if s.tx.is_none() {
                return;
            }
            let first = s.view.error.as_deref() != Some(&e.to_string());
            s.view.online = false;
            s.view.error = Some(e.to_string());
            s.view.revoked = e.revoked();
            s.view.rebooting = w.reboot.is_some_and(|t| t.elapsed() < REBOOT_FOR);
            first
        };
        if !matches!(e, Error::Unreachable(_)) {
            // Un refus est définitif tant que personne n'y touche : dit une fois.
            if first {
                self.log(Level::Warning, Source::Device, FREEBOX_ID, format!("Accès à la Freebox refusé : {e}"));
            }
            return;
        }
        let since = *w.silent.get_or_insert_with(Instant::now);
        let expected = w.reboot.is_some_and(|t| t.elapsed() < REBOOT_FOR);
        if !w.silent_told && !expected && since.elapsed() >= SILENT_AFTER {
            w.silent_told = true;
            self.log(Level::Warning, Source::Device, FREEBOX_ID, format!("Freebox injoignable : {e}"));
        }
    }
}

async fn run(hub: Arc<Hub>, client: Arc<Client>, mut rx: mpsc::Receiver<BoxCmd>) {
    let mut w = Watch::default();
    // Prochaine lecture de chaque chose : tout de suite, puis à son rythme.
    let mut done: [Option<Instant>; What::ALL.len()] = Default::default();
    let mut rights_at = Instant::now();
    let mut retry_at: Option<Instant> = None;
    let mut backoff = Duration::from_secs(3);
    loop {
        let watched = hub.freebox.lock().unwrap().watched.is_some_and(|t| t.elapsed() < WATCHED);
        let mut changed = false;
        if retry_at.is_none_or(|t| Instant::now() >= t) {
            retry_at = None;
            for (i, what) in What::ALL.into_iter().enumerate() {
                if done[i].is_some_and(|t| t.elapsed() < what.every(watched)) {
                    continue;
                }
                done[i] = Some(Instant::now());
                match blocking(&client, move |c| read(c, what)).await {
                    Ok(got) => {
                        hub.freebox_heard(&mut w, client.rights());
                        hub.freebox_take(got, &mut w);
                        backoff = Duration::from_secs(3);
                    }
                    Err(e) if e.whole_access() => {
                        hub.freebox_silent(&mut w, &e);
                        // Refus répétés : la box finit par bloquer l'adresse, on espace.
                        let wait = if matches!(e, Error::Unreachable(_)) { backoff } else { Duration::from_secs(300) };
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                        retry_at = Some(Instant::now() + wait);
                        done = Default::default();
                        changed = true;
                        break;
                    }
                    // Le reste de la page vit très bien sans cette partie-là.
                    Err(e) => {
                        hub.freebox_heard(&mut w, client.rights());
                        if what == What::Devices {
                            let mut s = hub.freebox.lock().unwrap();
                            s.view.devices_error = Some(e.to_string());
                            s.devices.clear();
                            (s.view.devices_active, s.view.devices_known) = (0, 0);
                        }
                        tracing::debug!("Freebox : {e}");
                    }
                }
                changed = true;
            }
            // Permission manquante : elle se donne dans Freebox OS, on la relit tant que la page est ouverte.
            if retry_at.is_none() && watched && !client.rights().settings && rights_at.elapsed() > Duration::from_secs(20) {
                rights_at = Instant::now();
                let _ = blocking(&client, |c| c.reopen()).await;
            }
        }
        if changed {
            hub.emit(Event::Device(FREEBOX_ID.into()));
        }
        let due = |i: usize, what: What| done[i].map_or(Duration::ZERO, |t: Instant| what.every(watched).saturating_sub(t.elapsed()));
        let wait = match retry_at {
            Some(t) => t.saturating_duration_since(Instant::now()),
            None => What::ALL.into_iter().enumerate().map(|(i, x)| due(i, x)).min().unwrap_or_default(),
        };
        tokio::select! {
            _ = tokio::time::sleep(wait.max(Duration::from_millis(50))) => {}
            c = rx.recv() => match c {
                None | Some(BoxCmd::Shutdown) => {
                    let _ = blocking(&client, |c| { c.close(); Ok(()) }).await;
                    return;
                }
                Some(BoxCmd::Refresh) => {
                    // Un accès refusé ne se réessaie pas à chaque ouverture de la page.
                    if !hub.freebox.lock().unwrap().view.revoked {
                        retry_at = None;
                    }
                    done[0] = None;
                }
                Some(BoxCmd::Wifi(on, reply)) => {
                    let r = blocking(&client, move |c| c.set_wifi(on)).await;
                    if r.is_ok() {
                        w.wifi = Some(on);
                        if let Some(x) = &mut hub.freebox.lock().unwrap().view.wifi {
                            x.enabled = on;
                        }
                    }
                    let _ = reply.send(r);
                }
                Some(BoxCmd::Reboot(reply)) => {
                    let r = blocking(&client, |c| c.reboot()).await;
                    if r.is_ok() {
                        w.reboot = Some(Instant::now());
                        hub.freebox.lock().unwrap().view.rebooting = true;
                    }
                    let _ = reply.send(r);
                }
                Some(BoxCmd::CallsRead(reply)) => {
                    let _ = reply.send(blocking(&client, |c| c.mark_calls_read()).await);
                    done[What::ALL.iter().position(|x| *x == What::Calls).unwrap_or(0)] = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{secrets_path, Config};
    use crate::freebox::sim;

    async fn until(hub: &Hub, secs: u64, what: &str, pred: impl Fn(&Hub) -> bool) {
        let t0 = Instant::now();
        while !pred(hub) {
            let log: Vec<String> = hub.alerts(30).iter().map(|a| format!("{} [{:?}] {}", a.device_name, a.source, a.message)).collect();
            assert!(t0.elapsed() < Duration::from_secs(secs), "{what} : délai dépassé ; {:?} ; journal : {log:#?}", hub.freebox());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn count(hub: &Hub, source: Source, text: &str) -> usize {
        hub.alerts(300).iter().filter(|a| a.source == source && a.device_name == "Freebox" && a.message.contains(text)).count()
    }

    fn logged(hub: &Hub, source: Source, text: &str) -> bool {
        count(hub, source, text) > 0
    }

    /// De la demande au retrait : association, relevés, commandes refusées puis permises, ce qui
    /// arrive sans HomeSmart, accès retiré. Chaque étape au journal, et le jeton jamais en clair.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn freebox_end_to_end() {
        let dir = std::env::temp_dir().join(format!("homesmart-freebox-{}", rand::random::<u32>()));
        let path = dir.join("homesmart.json");
        let hub = Hub::new(path.clone()).unwrap();
        hub.start(false);
        let s = sim::start(sim::Options { grant_after: None, ..Default::default() }).await.unwrap();
        assert!(!hub.freebox_paired() && !hub.freebox().paired);
        assert!(hub.freebox_wifi(false, Source::User).await.is_err());

        // Refusée sur la box, puis abandonnée d'ici, puis acceptée.
        hub.freebox_pair_at(Some(s.port), Source::User).unwrap();
        assert!(hub.freebox_pair_at(Some(s.port), Source::User).is_err(), "deux associations à la fois");
        until(&hub, 5, "question affichée", |h| h.freebox().pairing == Some(Pairing::Waiting)).await;
        s.press(false);
        until(&hub, 5, "refus", |h| matches!(h.freebox().pairing, Some(Pairing::Failed(ref m)) if m.contains("refusée"))).await;
        until(&hub, 5, "inscrit au journal", |h| logged(h, Source::User, "Échec : association")).await;
        hub.freebox_pair_at(Some(s.port), Source::User).unwrap();
        until(&hub, 5, "question affichée", |h| h.freebox().pairing == Some(Pairing::Waiting)).await;
        hub.freebox_pair_cancel(Source::User);
        s.press(true);
        until(&hub, 5, "abandon", |h| h.freebox.lock().unwrap().cancel.is_none()).await;
        until(&hub, 5, "inscrit au journal", |h| !h.freebox_paired() && logged(h, Source::User, "Association abandonnée")).await;
        hub.freebox_pair_at(Some(s.port), Source::User).unwrap();
        until(&hub, 5, "question affichée", |h| h.freebox().pairing == Some(Pairing::Waiting)).await;
        s.press(true);
        until(&hub, 5, "relevés complets", |h| {
            let v = h.freebox();
            v.paired && v.online && v.pairing.is_none() && v.connection.is_some() && v.system.is_some() && v.wifi.is_some() && !v.disks.is_empty() && v.missed_calls == 1
        })
        .await;
        until(&hub, 5, "inscrit au journal", |h| logged(h, Source::User, "Freebox associée (Freebox v9 (r1))")).await;
        let v = hub.freebox();
        assert_eq!((v.devices_active, v.devices_known), (9, 14));
        assert_eq!((hub.freebox_devices().len(), hub.freebox_calls().len()), (14, 4));

        // Le jeton : dans les secrets, jamais dans la configuration lisible.
        let token = hub.config.lock().unwrap().freebox.clone().unwrap().token;
        assert!(token.len() >= 32 && !std::fs::read_to_string(&path).unwrap().contains(&token));
        if cfg!(windows) {
            assert!(!std::fs::read_to_string(secrets_path(&path)).unwrap().contains(&token));
        }
        assert_eq!(Config::load(&path).unwrap().freebox.unwrap().token, token);

        // Permission manquante : refusé, dit au journal. Donnée ensuite : la page le voit d'elle-même.
        let e = hub.freebox_wifi(false, Source::User).await.unwrap_err();
        assert!(e.to_string().contains("Gestion des accès"), "{e}");
        assert!(logged(&hub, Source::User, "Refusé : Wi-Fi coupé") && s.state().wifi);
        s.state().settings_right = true;
        hub.freebox_wifi(false, Source::Cli).await.unwrap();
        assert!(!s.state().wifi && logged(&hub, Source::Cli, "Wi-Fi coupé"));
        assert_eq!(hub.freebox().wifi.map(|w| w.enabled), Some(false));

        // Rallumé depuis Freebox OS : vu, et pas confondu avec la commande d'ici.
        assert!(!logged(&hub, Source::Device, "hors de HomeSmart"));
        s.state().wifi = true;
        until(&hub, 5, "Wi-Fi rallumé ailleurs", |h| logged(h, Source::Device, "Wi-Fi allumé hors de HomeSmart")).await;

        // Un téléphone jamais vu arrive : une seule entrée.
        assert!(!logged(&hub, Source::Device, "Nouvel appareil"), "les appareils déjà là ne sont pas nouveaux");
        s.state().newcomers.push((String::new(), "Pixel".into()));
        until(&hub, 5, "nouvel appareil", |h| logged(h, Source::Device, "Nouvel appareil sur le réseau : Pixel (Google, 192.0.2.")).await;

        // Internet coupé, puis rétabli.
        s.state().internet = false;
        until(&hub, 5, "coupure", |h| logged(h, Source::Device, "Connexion Internet coupée")).await;
        s.state().internet = true;
        until(&hub, 5, "retour", |h| logged(h, Source::Device, "Connexion Internet rétablie")).await;

        hub.freebox_calls_read(Source::User).await.unwrap();
        until(&hub, 5, "appels lus", |h| h.freebox().missed_calls == 0).await;

        // Redémarrage demandé : la box se tait, puis revient (sessions perdues) sans fausse alerte.
        hub.freebox_reboot(Source::User).await.unwrap();
        assert!(hub.freebox().rebooting && s.state().reboots == 1);
        s.state().down = true;
        until(&hub, 5, "silence", |h| !h.freebox().online).await;
        assert!(hub.freebox().rebooting);
        {
            let mut st = s.state();
            st.sessions.clear();
            st.down = false;
        }
        until(&hub, 10, "de retour", |h| h.freebox().online && logged(h, Source::Device, "Freebox redémarrée, de retour après")).await;
        assert!(!hub.freebox().rebooting && !logged(&hub, Source::Device, "injoignable"));
        assert_eq!((count(&hub, Source::Device, "Nouvel appareil"), count(&hub, Source::Device, "hors de HomeSmart")), (1, 1));

        // Accès retiré dans Freebox OS : dit une fois, puis nouvelle association.
        s.revoke();
        until(&hub, 5, "retiré", |h| h.freebox().revoked).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(count(&hub, Source::Device, "Accès à la Freebox refusé"), 1);
        hub.freebox_pair_at(Some(s.port), Source::User).unwrap();
        until(&hub, 5, "question affichée", |h| h.freebox().pairing == Some(Pairing::Waiting)).await;
        s.press(true);
        until(&hub, 5, "associée de nouveau", |h| h.freebox().online && !h.freebox().revoked).await;

        // Retrait : plus de jeton nulle part, session fermée.
        hub.freebox_remove(Source::User).unwrap();
        assert!(!hub.freebox_paired() && !hub.freebox().paired && hub.freebox_devices().is_empty());
        assert!(Config::load(&path).unwrap().freebox.is_none() && logged(&hub, Source::User, "Freebox retirée"));
        until(&hub, 5, "session fermée", |_| s.state().sessions.is_empty()).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Relevés perdus avec le jeton (secrets venus d'une autre machine) : dit clairement, sans boucler.
    #[tokio::test]
    async fn missing_token_asks_for_a_new_pairing() {
        let dir = std::env::temp_dir().join(format!("homesmart-freebox-{}", rand::random::<u32>()));
        let path = dir.join("homesmart.json");
        Config { freebox: Some(FreeboxConfig { model: Some("Freebox v9 (r1)".into()), ..Default::default() }), ..Default::default() }.save(&path).unwrap();
        let hub = Hub::new(path).unwrap();
        hub.start(false);
        let v = hub.freebox();
        assert!(v.paired && v.revoked && !v.online && v.model.is_some(), "{v:?}");
        assert!(logged(&hub, Source::System, "Jeton introuvable"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
