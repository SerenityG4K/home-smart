//! Enregistrement vidéo des caméras sur le disque de HomeSmart : une tâche par caméra enregistrée,
//! avec sa propre connexion, à côté du direct. Elle reprend seule après une coupure, et signale ce qui
//! l'empêche d'enregistrer. La place réservée est partagée par toutes les caméras (`camera::footage`).

use super::{camera, playback, stream, CameraHandle, DayFootage, Event, Hub, Level, Source, LOCKOUT_WAIT, MAX_BACKOFF};
use crate::camera::footage::{self, folder_of, RecordConfig, RecordMode, RecordingSettings, KEEP_FREE, LIMIT_GB};
use crate::camera::playback::Tape;
use crate::camera::record::{capture, Gate, Muxer, Note, QUEUE};
use crate::camera::Frame;
use crate::kinds::{fmt_bytes, fmt_secs};
use crate::problems::{self, ProblemKind};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{spawn_blocking, JoinHandle};
use tokio::time::sleep;

/// Dossier absent, disque plein : nouvel essai après ce délai.
const STORAGE_RETRY: Duration = Duration::from_secs(60);
/// N'enregistre plus depuis ce délai : problème signalé.
const STOPPED_AFTER: Duration = Duration::from_secs(60);
/// Les effacements automatiques sont résumés au journal une fois par jour.
const PURGE_LOG_EVERY: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordState {
    #[default]
    Off,
    Connecting,
    /// Sur événement : rien à enregistrer pour l'instant.
    Watching,
    Recording,
    /// N'enregistre pas, à cause de `RecordView::error`.
    Failing,
}

/// Enregistrement d'une caméra, pour l'affichage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordView {
    pub config: RecordConfig,
    pub state: RecordState,
    pub error: Option<String>,
    /// Début de la séquence en cours.
    pub since: Option<DateTime<Utc>>,
    pub kbps: f32,
}

/// Place prise par une caméra, ou par une caméra supprimée (`camera` vide).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordUsage {
    pub folder: String,
    pub camera: Option<String>,
    pub name: String,
    pub bytes: u64,
    /// Durée totale de vidéo gardée.
    pub secs: i64,
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
}

/// Enregistrements de toutes les caméras : réglages et place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingView {
    pub settings: RecordingSettings,
    /// Dossier utilisé.
    pub folder: PathBuf,
    pub used: u64,
    /// Disque qui porte ce dossier.
    pub free: u64,
    pub total: u64,
    pub cameras: Vec<RecordUsage>,
    /// Jours gardés au rythme actuel, une fois la place réservée pleine.
    pub days: Option<f64>,
    pub error: Option<String>,
}

/// Enregistrement d'une caméra (dans `CameraHandle`).
#[derive(Default)]
pub(super) struct Recorder {
    pub gate: Arc<Gate>,
    status: Mutex<Status>,
    task: Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>,
}

#[derive(Default)]
struct Status {
    state: RecordState,
    error: Option<String>,
    since: Option<DateTime<Utc>>,
    kbps: f32,
    failing_since: Option<Instant>,
}

impl Recorder {
    pub fn view(&self, config: RecordConfig) -> RecordView {
        let s = self.status.lock().unwrap();
        RecordView { config, state: s.state, error: s.error.clone(), since: s.since, kbps: s.kbps }
    }

    /// Demande l'arrêt ; rend la tâche, qui finit d'écrire son fichier.
    fn stop(&self) -> Option<JoinHandle<()>> {
        let (stop, task) = self.task.lock().unwrap().take()?;
        let _ = stop.send(());
        Some(task)
    }
}

/// Rangement des enregistrements (dans `Hub`).
#[derive(Default)]
pub(in crate::hub) struct Footage {
    store: Arc<footage::Store>,
    /// Ouverture ou changement de dossier en cours.
    lock: tokio::sync::Mutex<()>,
    error: Mutex<Option<String>>,
    purge_logged: Mutex<Option<Instant>>,
}

impl Hub {
    /// Ménage régulier : enregistrements trop vieux, résumé des effacements.
    pub(in crate::hub) fn start_footage(self: &Arc<Self>) {
        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(60)).await;
                hub.tidy_footage().await;
            }
        });
    }

    async fn tidy_footage(self: &Arc<Self>) {
        let store = self.footage.store.clone();
        if !store.is_open() {
            return;
        }
        let max_days = self.config.lock().unwrap().recording.max_days;
        let _ = spawn_blocking(move || store.tidy(max_days)).await;
        if self.footage.purge_logged.lock().unwrap().is_none_or(|t| t.elapsed() >= PURGE_LOG_EVERY) {
            self.log_purge();
        }
    }

    fn log_purge(&self) {
        let purged = self.footage.store.take_purged();
        if purged.is_empty() {
            return;
        }
        *self.footage.purge_logged.lock().unwrap() = Some(Instant::now());
        for (folder, (n, bytes)) in purged {
            let (id, name) = self.camera_of(&folder);
            let who = if id.is_some() { String::new() } else { format!(" de « {name} »") };
            self.log(Level::Info, Source::System, id.as_deref().unwrap_or(""), format!("Anciens enregistrements{who} effacés pour faire de la place : {}", amount(n, bytes)));
        }
    }

    /// Caméra d'un dossier : (identifiant, nom), ou le nom du dossier si elle a été supprimée.
    fn camera_of(&self, folder: &str) -> (Option<String>, String) {
        let cams = self.cameras.read().unwrap();
        match cams.iter().find(|(id, _)| folder_of(id) == folder) {
            Some((id, h)) => (Some(id.clone()), h.name()),
            None => (None, folder.to_string()),
        }
    }

    /// Ouvre le dossier des enregistrements s'il ne l'est pas encore. `create` : le créer s'il manque
    /// (jamais un dossier choisi : son disque est sans doute débranché).
    async fn footage_ready(&self, create: bool) -> Result<()> {
        if self.footage.store.is_open() {
            return Ok(());
        }
        let _one = self.footage.lock.lock().await;
        if self.footage.store.is_open() {
            return Ok(());
        }
        let set = self.config.lock().unwrap().recording.clone();
        let store = self.footage.store.clone();
        let (dir, limit, create) = (set.dir(), limit_bytes(&set), create && set.folder.is_none());
        let r = spawn_blocking(move || store.open(&dir, limit, create)).await?;
        *self.footage.error.lock().unwrap() = r.as_ref().err().map(|e| format!("{e:#}"));
        r
    }

    // ---- Une caméra ------------------------------------------------------------------------------

    /// (Re)lance l'enregistrement d'une caméra selon ses réglages.
    pub(super) fn restart_record(self: &Arc<Self>, h: &Arc<CameraHandle>) {
        let old = h.rec.stop();
        let c = h.cfg.read().unwrap().record;
        h.rec.gate.set(c.mode == RecordMode::Continuous, Duration::from_secs(c.before_s as u64), Duration::from_secs(c.after_s as u64));
        *h.rec.status.lock().unwrap() = Status { state: if c.mode == RecordMode::Off { RecordState::Off } else { RecordState::Connecting }, ..Status::default() };
        if c.mode == RecordMode::Off {
            return;
        }
        let (tx, stop) = oneshot::channel();
        let (hub, h2) = (self.clone(), h.clone());
        let task = tokio::spawn(async move {
            // Le fichier précédent d'abord : un seul à la fois par caméra.
            if let Some(old) = old {
                let _ = old.await;
            }
            recorder(hub.clone(), h2.clone(), c, stop).await;
            // Arrêté entre-temps : ses derniers mots (« connexion », « en panne ») ne valent plus.
            if h2.cfg.read().unwrap().record.mode == RecordMode::Off {
                *h2.rec.status.lock().unwrap() = Status::default();
                hub.emit(Event::Cameras);
            }
        });
        *h.rec.task.lock().unwrap() = Some((tx, task));
    }

    pub(super) fn stop_record(&self, h: &CameraHandle) {
        drop(h.rec.stop());
    }

    /// Arrête tous les enregistrements, et attend que leurs fichiers soient finis.
    pub(in crate::hub) async fn stop_recording(&self) {
        let tasks: Vec<JoinHandle<()>> = self.cameras.read().unwrap().values().filter_map(|h| h.rec.stop()).collect();
        let _ = tokio::time::timeout(Duration::from_secs(10), futures::future::join_all(tasks)).await;
        self.log_purge();
    }

    /// Quelque chose vient de se passer devant cette caméra (IA, écoute, sabotage).
    pub(in crate::hub) fn record_event(&self, id: &str) {
        if let Some(h) = self.cameras.read().unwrap().get(id) {
            h.rec.gate.event();
        }
    }

    /// Toutes les 5 s : enregistrement en panne depuis trop longtemps (la caméra injoignable est déjà
    /// signalée à part).
    pub(super) fn record_problem_tick(&self, h: &CameraHandle, id: &str, offline: bool, after: Duration) {
        let (since, error) = {
            let s = h.rec.status.lock().unwrap();
            (s.failing_since, s.error.clone())
        };
        match since.map(|t| t.elapsed()).filter(|d| *d >= after.max(STOPPED_AFTER)) {
            Some(d) if !offline => {
                let (level, text) = problems::record_stopped(error.as_deref().unwrap_or("erreur inconnue"), d);
                self.raise(ProblemKind::RecordStopped, id, level, text);
            }
            None if since.is_none() => self.settle(ProblemKind::RecordStopped, id, "la caméra est de nouveau enregistrée, ou ne doit plus l'être"),
            _ => {}
        }
    }

    pub fn set_camera_record(self: &Arc<Self>, id: &str, c: RecordConfig, source: Source) -> Result<()> {
        let h = self.camera_handle(id)?;
        let c = c.bounded();
        let before = h.cfg.read().unwrap().record;
        if before == c {
            return Ok(());
        }
        h.cfg.write().unwrap().record = c;
        let mut parts = Vec::new();
        if c.mode != before.mode {
            parts.push(c.mode.label().to_string());
        }
        if c.quality != before.quality {
            parts.push(format!("flux {}", c.quality.label()));
        }
        if c.audio != before.audio {
            parts.push(if c.audio { "avec le son".into() } else { "sans le son".into() });
        }
        if (c.before_s, c.after_s) != (before.before_s, before.after_s) {
            parts.push(format!("de {} s avant à {} s après l'événement", c.before_s, c.after_s));
        }
        self.log(Level::Info, source, id, format!("Enregistrement vidéo : {}", parts.join(", ")));
        self.persist_cameras();
        self.restart_motion(&h);
        self.restart_record(&h);
        self.emit(Event::Cameras);
        Ok(())
    }

    // ---- Réglages communs et place ---------------------------------------------------------------

    pub async fn recording(&self) -> RecordingView {
        let _ = self.footage_ready(false).await;
        let settings = self.config.lock().unwrap().recording.clone();
        let folder = settings.dir();
        let (free, total) = { let f = folder.clone(); spawn_blocking(move || footage::disk_space(&f)).await }.ok().and_then(Result::ok).unwrap_or_default();
        let store = &self.footage.store;
        let (used, usage) = (store.used(), store.usage());
        // Rythme : mesuré sur les dernières heures, sinon d'après le débit du moment.
        let mut per_day = 0.0;
        for h in self.cameras.read().unwrap().values() {
            let c = h.cfg.read().unwrap();
            let kbps = h.rec.status.lock().unwrap().kbps as f64;
            let measured = usage.get(&folder_of(&c.id)).and_then(|u| u.per_day);
            per_day += match c.record.mode {
                RecordMode::Off => 0.0,
                RecordMode::Continuous if kbps > 0.0 => kbps * 1000.0 / 8.0 * 86_400.0,
                _ => measured.unwrap_or(0.0),
            };
        }
        let room = limit_bytes(&settings).min(used + free.saturating_sub(KEEP_FREE));
        let cameras = usage
            .into_iter()
            .map(|(folder, u)| {
                let (camera, name) = self.camera_of(&folder);
                RecordUsage { folder, camera, name, bytes: u.bytes, secs: u.secs, first: u.first, last: u.last }
            })
            .collect();
        // Un dossier par défaut pas encore créé n'est pas une erreur : rien n'a été enregistré.
        let error = self.footage.error.lock().unwrap().clone().filter(|_| settings.folder.is_some());
        RecordingView { used, free, total, cameras, days: (per_day > 0.0).then(|| room as f64 / per_day), error, folder, settings }
    }

    pub async fn set_recording(self: &Arc<Self>, mut new: RecordingSettings, source: Source) -> Result<RecordingView> {
        if !LIMIT_GB.contains(&new.limit_gb) {
            bail!("place réservée : de {} à {} Go", LIMIT_GB.start(), LIMIT_GB.end());
        }
        new.max_days = new.max_days.filter(|d| *d > 0).map(|d| d.min(3650));
        new.folder = new.folder.filter(|p| !p.as_os_str().is_empty());
        let before = self.config.lock().unwrap().recording.clone();
        if new == before {
            return Ok(self.recording().await);
        }
        let _ = self.footage_ready(false).await;
        let (dir, moved) = (new.dir(), new.dir() != before.dir());
        if moved {
            check_folder(&dir)?;
        }
        if moved || new.limit_gb > before.limit_gb {
            let used = if moved { 0 } else { self.footage.store.used() };
            let d = dir.clone();
            let (free, _) = spawn_blocking(move || footage::disk_space(&d)).await??;
            let most = (used + free).saturating_sub(KEEP_FREE) / footage::GB;
            if most == 0 {
                bail!("disque presque plein : {} libres, et HomeSmart en garde toujours {}", fmt_bytes(free), fmt_bytes(KEEP_FREE));
            }
            if new.limit_gb as u64 > most {
                bail!("place réservée trop grande : {most} Go au plus sur ce disque, qui garde toujours {} Go libres", KEEP_FREE / footage::GB);
            }
        }
        if moved {
            // Essayé avant d'arrêter quoi que ce soit.
            let d = dir.clone();
            spawn_blocking(move || try_folder(&d)).await??;
            self.stop_recording().await;
            let _one = self.footage.lock.lock().await;
            let (store, limit) = (self.footage.store.clone(), limit_bytes(&new));
            let opened = spawn_blocking(move || store.open(&dir, limit, true)).await?;
            *self.footage.error.lock().unwrap() = None;
            if let Err(e) = opened {
                drop(_one);
                self.restart_all_records();
                return Err(e);
            }
        } else {
            let (store, limit) = (self.footage.store.clone(), limit_bytes(&new));
            spawn_blocking(move || store.set_limit(limit)).await?;
        }
        self.config.lock().unwrap().recording = new.clone();
        self.persist();
        let mut parts = Vec::new();
        if new.limit_gb != before.limit_gb {
            parts.push(format!("{} Go réservés (avant : {} Go)", new.limit_gb, before.limit_gb));
        }
        if new.max_days != before.max_days {
            parts.push(new.max_days.map_or("gardés jusqu'à ce que la place manque".into(), |d| format!("gardés {d} jour(s) au plus")));
        }
        if moved {
            parts.push(format!("dossier {} (les anciens restent dans {})", new.dir().display(), before.dir().display()));
        }
        self.log(Level::Info, source, "", format!("Enregistrements vidéo : {}", parts.join(", ")));
        self.log_purge();
        if moved {
            self.restart_all_records();
        }
        self.emit(Event::Cameras);
        Ok(self.recording().await)
    }

    fn restart_all_records(self: &Arc<Self>) {
        let cams: Vec<_> = self.cameras.read().unwrap().values().cloned().collect();
        cams.iter().for_each(|h| self.restart_record(h));
    }

    /// Efface les enregistrements d'une caméra (`folder` : `RecordUsage::folder`), un jour ou tous.
    pub async fn delete_footage(&self, folder: &str, day: Option<NaiveDate>, source: Source) -> Result<(u32, u64)> {
        self.footage_ready(false).await?;
        let (a, b) = match day {
            Some(d) => playback::day_window(d).ok_or_else(|| anyhow!("date invalide"))?,
            None => (DateTime::UNIX_EPOCH, Utc::now() + chrono::Duration::days(1)),
        };
        let (store, f) = (self.footage.store.clone(), folder.to_string());
        let (n, bytes) = spawn_blocking(move || store.delete(&f, a, b)).await?;
        if n > 0 {
            let (id, name) = self.camera_of(folder);
            let when = day.map_or("tous".into(), |d| d.format("%d/%m/%Y").to_string());
            self.log(Level::Info, source, id.as_deref().unwrap_or(""), format!("Enregistrements de « {name} » effacés ({when}) : {}", amount(n, bytes)));
            self.emit(Event::Cameras);
        }
        Ok((n, bytes))
    }

    // ---- Relecture ---------------------------------------------------------------------------------

    fn local_tape(&self, id: &str) -> Tape {
        Tape::Local(self.footage.store.clone(), id.to_string())
    }

    /// Enregistrements d'une journée. Consultation : non journalisée.
    pub async fn footage_day(&self, id: &str, date: NaiveDate) -> Result<DayFootage> {
        self.camera_handle(id)?;
        let _ = self.footage_ready(false).await;
        Ok(self.footage.store.day(id, date))
    }

    /// Jours qui ont des enregistrements.
    pub async fn footage_days(&self, id: &str, dates: Vec<NaiveDate>) -> Result<Vec<(NaiveDate, Option<bool>)>> {
        if dates.len() > 62 {
            bail!("trop de jours demandés ({}) : 62 au plus", dates.len());
        }
        self.camera_handle(id)?;
        let _ = self.footage_ready(false).await;
        let any = |d: NaiveDate| playback::day_window(d).is_some_and(|(a, b)| !self.footage.store.between(id, a, b).is_empty());
        Ok(dates.into_iter().map(|d| (d, Some(any(d)))).collect())
    }

    pub async fn footage_thumbnail(&self, id: &str, at: DateTime<Utc>, width: u32, height: u32) -> Result<Frame> {
        playback::check_thumbnail_size(width, height)?;
        self.camera_handle(id)?;
        self.footage_ready(false).await?;
        let tape = self.local_tape(id);
        spawn_blocking(move || playback::thumbnail_blocking(&tape, at, width, height)).await?
    }

    /// Relit une période enregistrée par HomeSmart, à la place d'une relecture en cours.
    pub async fn play_footage(self: &Arc<Self>, id: &str, start: DateTime<Local>, end: DateTime<Local>, source: Source) -> Result<()> {
        if end <= start {
            bail!("période invalide");
        }
        self.footage_ready(false).await?;
        let list = self.footage.store.between(id, start.with_timezone(&Utc), end.with_timezone(&Utc));
        let first = list.first().ok_or_else(|| anyhow!("aucun enregistrement sur cette période"))?;
        let origin = first.start.with_timezone(&Local).max(start);
        self.play_tape(id, self.local_tape(id), start, end, origin, source)
    }

    pub async fn export_footage(self: &Arc<Self>, id: &str, start: DateTime<Local>, end: DateTime<Local>, source: Source) -> Result<PathBuf> {
        self.footage_ready(false).await?;
        self.export_tape(id, self.local_tape(id), start, end, source)
    }
}

fn limit_bytes(s: &RecordingSettings) -> u64 {
    s.limit_gb as u64 * footage::GB
}

fn amount(n: u32, bytes: u64) -> String {
    format!("{n} fichier{} ({})", if n > 1 { "s" } else { "" }, fmt_bytes(bytes))
}

/// Un dossier choisi à distance : chemin complet, et sur un disque de cette machine.
fn check_folder(dir: &Path) -> Result<()> {
    use std::path::{Component, Prefix};
    // Ouvrir un partage réseau désigné par un client lui enverrait les identifiants de ce compte.
    // Windows prend « / » pour « \ », même mélangés ; et rien d'autre qu'une lettre de lecteur n'y
    // est un disque d'ici (« \\?\ », « \\.\ »…).
    let double = dir.to_string_lossy().chars().take(2).filter(|c| matches!(c, '/' | '\\')).count() == 2;
    let elsewhere = matches!(dir.components().next(), Some(Component::Prefix(p)) if !matches!(p.kind(), Prefix::Disk(_)));
    if double || elsewhere {
        bail!("dossier réseau : associe-lui d'abord une lettre de lecteur (ou un point de montage)");
    }
    if dir.to_string_lossy().contains(char::is_control) {
        bail!("nom de dossier refusé : il contient un caractère invisible");
    }
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) {
        bail!("donne le chemin complet du dossier");
    }
    Ok(())
}

/// Peut-on y créer un fichier ?
fn try_folder(dir: &Path) -> Result<()> {
    let test = dir.join(format!(".homesmart-essai-{}", std::process::id()));
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::OpenOptions::new().write(true).create_new(true).open(&test))
        .with_context(|| format!("impossible d'écrire dans {}", dir.display()))?;
    let _ = std::fs::remove_file(&test);
    Ok(())
}

/// Tâche d'enregistrement d'une caméra, jusqu'à `stop`.
async fn recorder(hub: Arc<Hub>, h: Arc<CameraHandle>, c: RecordConfig, mut stop: oneshot::Receiver<()>) {
    let id = h.id();
    let key = format!("cam:{id}:rec");
    let mut backoff = Duration::from_secs(2);
    let mut last_error: Option<String> = None;
    loop {
        let started = Instant::now();
        let failure = tokio::select! {
            r = hub.footage_ready(true) => r.err().map(|e| (e, Some(STORAGE_RETRY))),
            _ = &mut stop => return,
        };
        let failure = match failure {
            Some(f) => f,
            None => match session(&hub, &h, &c, &key, &mut stop).await {
                Some(f) => f,
                None => return,
            },
        };
        if h.rec.status.lock().unwrap().state != RecordState::Connecting && started.elapsed() > Duration::from_secs(10) {
            (backoff, last_error) = (Duration::from_secs(2), None);
        }
        let (e, pause) = failure;
        let msg = stream::describe_error(&e);
        {
            let mut s = h.rec.status.lock().unwrap();
            (s.state, s.error, s.since, s.kbps) = (RecordState::Failing, Some(msg.clone()), None, 0.0);
            s.failing_since.get_or_insert_with(Instant::now);
        }
        if last_error.as_ref() != Some(&msg) {
            hub.log_keyed(Level::Info, Source::System, &id, &key, format!("Enregistrement interrompu : {msg}"));
            last_error = Some(msg);
        }
        hub.emit(Event::Cameras);
        // Identifiants refusés : chaque essai raté prolonge le verrouillage de la caméra. On attend
        // « Réessayer » ou un changement de réglages (comme pour le direct).
        let pause = match stream::auth_refusal(&e) {
            Some(stream::AuthRefusal::BadPassword) => None,
            Some(stream::AuthRefusal::Locked) => Some(LOCKOUT_WAIT),
            None => Some(pause.unwrap_or(backoff)),
        };
        backoff = (backoff * 2).min(MAX_BACKOFF);
        tokio::select! {
            _ = async { match pause { Some(p) => sleep(p).await, None => std::future::pending().await } } => {}
            _ = &mut stop => return,
        }
    }
}

/// Une connexion à la caméra, jusqu'à une erreur (avec le délai avant de réessayer, s'il est imposé), ou
/// `None` : arrêt demandé.
async fn session(hub: &Arc<Hub>, h: &Arc<CameraHandle>, c: &RecordConfig, key: &str, stop: &mut oneshot::Receiver<()>) -> Option<(anyhow::Error, Option<Duration>)> {
    let cfg: camera::CameraConfig = h.cfg.read().unwrap().clone();
    if cfg.password.is_empty() {
        return Some((anyhow!("code de sécurité manquant : renseigne-le dans les réglages de la caméra"), Some(STORAGE_RETRY)));
    }
    let id = cfg.id.clone();
    let event = c.mode == RecordMode::Event;
    let note = {
        let (hub, h, id, key) = (hub.clone(), h.clone(), id.clone(), key.to_string());
        Box::new(move |n: Note| {
            let idle = if event { RecordState::Watching } else { RecordState::Connecting };
            match n {
                Note::Started(fresh) => {
                    let mut s = h.rec.status.lock().unwrap();
                    (s.state, s.error, s.failing_since) = (RecordState::Recording, None, None);
                    if fresh {
                        s.since = Some(Utc::now());
                        drop(s);
                        if !event {
                            hub.log_keyed(Level::Info, Source::System, &id, &key, "Enregistrement démarré");
                        }
                    }
                }
                Note::Ended(a, b, bytes) => {
                    {
                        let mut s = h.rec.status.lock().unwrap();
                        (s.state, s.since) = (idle, None);
                    }
                    let what = format!("{}, {}", fmt_secs((b - a).num_seconds().max(1) as u64), fmt_bytes(bytes));
                    hub.log_keyed(Level::Info, Source::System, &id, &key, if event { format!("Séquence enregistrée ({what})") } else { format!("Enregistrement arrêté ({what})") });
                }
            }
            hub.emit(Event::Cameras);
        })
    };
    let (tx, mut rx) = mpsc::channel(QUEUE);
    let mut muxer = Muxer::new(hub.footage.store.clone(), &id, h.rec.gate.clone(), note);
    let writer = spawn_blocking(move || -> Result<()> {
        while let Some(p) = rx.blocking_recv() {
            muxer.push(p)?;
        }
        muxer.finish()
    });
    let on_stats = {
        let (hub, h) = (hub.clone(), h.clone());
        move |st: camera::StreamStats| {
            let mut s = h.rec.status.lock().unwrap();
            s.kbps = st.kbps;
            if event && s.state != RecordState::Recording && s.state != RecordState::Watching {
                (s.state, s.error, s.failing_since) = (RecordState::Watching, None, None);
                drop(s);
                hub.emit(Event::Cameras);
            }
        }
    };
    let url = cfg.rtsp_url(c.quality);
    let captured = tokio::select! {
        r = capture(&url, &cfg.username, &cfg.password, c.audio, tx, on_stats) => Some(r.err()),
        _ = &mut *stop => None,
    };
    // Le fichier en cours est fini avant toute autre chose.
    let written = writer.await.map_err(|e| anyhow!("{e}")).and_then(|r| r);
    let captured = captured?;
    match written {
        Err(e) => Some((e, Some(STORAGE_RETRY))),
        Ok(()) => Some((captured.unwrap_or_else(|| anyhow!("la caméra a fermé le flux")), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::CameraConfig;

    #[test]
    fn a_network_share_is_refused_however_it_is_written() {
        for p in [r"\\serveur\partage", "//serveur/partage", r"\/serveur\partage", r"/\serveur\partage", r"\\?\UNC\serveur\partage", r"//?/UNC/serveur/partage", r"\\.\UNC\serveur\partage", r"\\?\C:\Videos"] {
            let e = check_folder(Path::new(p)).expect_err(p).to_string();
            assert!(e.contains("dossier réseau"), "{p} : {e}");
        }
        let (good, bad) = if cfg!(windows) { ([r"D:\Videos", "D:/Videos"], [r"\??\UNC\serveur\partage", r"D:Videos", r"D:\Videos\..\x", "Videos"]) } else { (["/mnt/videos", "/srv/videos"], ["videos", "./videos", "/mnt/../etc", "../x"]) };
        assert!(good.iter().all(|p| check_folder(Path::new(p)).is_ok()));
        assert!(bad.iter().all(|p| check_folder(Path::new(p)).is_err()));
        // Un retour à la ligne ajouterait une directive à la liste donnée à FFmpeg.
        for c in ['\n', '\r', '\0'] {
            assert!(check_folder(Path::new(&format!("{}{c}file x", good[0]))).is_err(), "{c:?}");
        }
    }

    async fn until(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
        let t0 = Instant::now();
        while !ok() {
            assert!(t0.elapsed() < Duration::from_secs(secs), "{what} : trop long");
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn house(name: &str) -> (PathBuf, camera::sim::SimCamera, Arc<Hub>, String) {
        let dir = std::env::temp_dir().join(format!("homesmart-rectest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sim = camera::sim::start("CODE1234", 0).await.unwrap();
        let hub = Hub::new(dir.join("homesmart.json")).unwrap();
        hub.start(false);
        let mut cfg = CameraConfig::new("127.0.0.1");
        (cfg.rtsp_port, cfg.onvif_port, cfg.password, cfg.name) = (sim.rtsp_port, sim.onvif_port, "CODE1234".into(), "Salon".into());
        let id = hub.add_camera(cfg, Source::User).unwrap().id;
        let set = RecordingSettings { limit_gb: 1, max_days: None, folder: Some(dir.join("videos")) };
        hub.set_recording(set, Source::User).await.unwrap();
        (dir, sim, hub, id)
    }

    fn log(hub: &Hub) -> String {
        hub.alerts(200).iter().map(|a| a.message.clone()).collect::<Vec<_>>().join("\n")
    }

    /// Du flux au fichier, puis du fichier à l'image et au son : enregistrement continu, relecture,
    /// vignette, export, redémarrage, effacement.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn a_camera_is_recorded_and_played_back() {
        let (dir, _sim, hub, id) = house("continu").await;
        let state = |h: &Hub| h.camera(&id).unwrap().rec.state;
        assert_eq!(state(&hub), RecordState::Off);
        hub.set_camera_record(&id, RecordConfig { mode: RecordMode::Continuous, ..Default::default() }, Source::User).unwrap();
        until("démarrage", 15, || state(&hub) == RecordState::Recording).await;
        // Le direct n'est pas ouvert pour autant.
        assert_eq!(hub.camera(&id).unwrap().streaming, None);
        let today = Local::now().date_naive();
        let length = |d: &DayFootage| d.clips.iter().map(|c| (c.end - c.start).num_milliseconds()).sum::<i64>();
        let t0 = Instant::now();
        let day = loop {
            let d = hub.footage_day(&id, today).await.unwrap();
            if length(&d) >= 6000 {
                break d;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "rien à relire");
            sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(hub.footage_days(&id, vec![today, today.pred_opt().unwrap()]).await.unwrap(), [(today, Some(true)), (today.pred_opt().unwrap(), Some(false))]);
        let v = hub.recording().await;
        assert!(v.used > 10_000 && v.used < footage::GB && v.free > 0 && v.error.is_none(), "{v:?}");
        assert_eq!((v.cameras.len(), v.cameras[0].name.as_str(), v.cameras[0].camera.as_deref()), (1, "Salon", Some(id.as_str())));
        assert!(v.days.is_some());

        // Le fichier en cours se relit déjà : à la bonne heure, à vitesse normale, avec le son.
        let start = day.clips[0].start;
        let replay = crate::camera::ffmpeg::find().is_some();
        if replay {
            let thumb = hub.footage_thumbnail(&id, start, 320, 180).await.unwrap();
            assert!(thumb.rgba.chunks(4).any(|p| p[0] > 60), "vignette noire");
            let (a, b) = (start.with_timezone(&Local) + chrono::Duration::seconds(1), start.with_timezone(&Local) + chrono::Duration::seconds(5));
            for (a, b) in [(b, a), (a, a)] {
                assert!(hub.play_footage(&id, a, b, Source::User).await.is_err() && hub.export_footage(&id, a, b, Source::User).await.is_err());
            }
            for at in [DateTime::<Utc>::MAX_UTC, DateTime::<Utc>::MIN_UTC] {
                assert!(hub.footage_thumbnail(&id, at, 320, 180).await.is_err());
            }
            let heard = Arc::new(Mutex::new(0usize));
            let h2 = heard.clone();
            hub.set_playback_audio(&id, Some(Arc::new(move |s: &[f32], _| *h2.lock().unwrap() += s.len())), Source::User).unwrap();
            hub.play_footage(&id, a, b, Source::User).await.unwrap();
            until("première image", 10, || hub.camera_playback(&id).unwrap().playing).await;
            let t0 = Instant::now();
            until("fin de la relecture", 10, || !hub.camera_playback(&id).unwrap().active).await;
            let (p, took) = (hub.camera_playback(&id).unwrap(), t0.elapsed().as_secs_f64());
            assert!(p.ended && p.local && p.error.is_none(), "{p:?}");
            let at = (p.position.unwrap() - a).num_milliseconds();
            assert!((3500..4200).contains(&at), "position {at} ms");
            assert!((3.0..6.0).contains(&took), "4 s relues en {took:.1} s");
            assert_eq!(p.sound, Some(true));
            let secs = *heard.lock().unwrap() as f64 / playback::AUDIO_RATE as f64;
            assert!((3.0..4.6).contains(&secs), "{secs:.1} s de son");

            hub.export_footage(&id, a, b, Source::User).await.unwrap();
            until("export", 15, || !hub.camera_playback(&id).unwrap().exporting).await;
            let p = hub.camera_playback(&id).unwrap();
            let out = p.export_done.unwrap_or_else(|| panic!("{:?}", p.export_error));
            assert!(std::fs::metadata(&out).unwrap().len() > 5000);
            let _ = std::fs::remove_file(&out);
        }

        // Arrêt propre, puis un nouveau démarrage reprend l'historique et l'enregistrement.
        hub.shutdown_all().await;
        let files = |d: &Path| -> Vec<String> { walk(d) };
        let kept = files(&dir.join("videos"));
        assert!(kept.iter().all(|f| f.ends_with("s.mp4") && !f.contains(".part")), "{kept:?}");
        let hub2 = Hub::new(dir.join("homesmart.json")).unwrap();
        assert_eq!(hub2.camera_config(&id).map(|c| c.record.mode), None, "pas encore démarré");
        hub2.start(false);
        let t0 = Instant::now();
        while state(&hub2) != RecordState::Recording {
            // L'état et le journal disent pourquoi, si ça ne reprend pas.
            assert!(t0.elapsed() < Duration::from_secs(15), "pas de reprise : {:?}\n{}", hub2.camera(&id).map(|c| c.rec), log(&hub2));
            sleep(Duration::from_millis(100)).await;
        }
        assert!(length(&hub2.footage_day(&id, today).await.unwrap()) >= 6000);

        // Arrêté, effacé.
        hub2.set_camera_record(&id, RecordConfig::default(), Source::User).unwrap();
        // (Le journal contient déjà l'arrêt du premier démarrage : c'est le fichier qui fait foi.)
        until("arrêt", 5, || state(&hub2) == RecordState::Off && files(&dir.join("videos")).iter().all(|f| !f.contains(".part"))).await;
        let folder = folder_of(&id);
        let (n, bytes) = hub2.delete_footage(&folder, Some(today), Source::User).await.unwrap();
        assert!(n >= 1 && bytes > 0);
        assert_eq!((hub2.recording().await.used, files(&dir.join("videos")).len()), (0, 0));
        let all = log(&hub2);
        assert_eq!(all.contains("Relecture ouverte (enregistrements de HomeSmart"), replay, "{all}");
        for s in ["Enregistrement vidéo : en continu", "Enregistrement démarré", "Enregistrement vidéo : arrêté", "Enregistrements de « Salon » effacés", "Enregistrements vidéo : 1 Go réservés"] {
            assert!(all.contains(s), "absent du journal : {s}\n{all}");
        }
        hub2.shutdown_all().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn walk(d: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                out.extend(walk(&e.path()));
            } else {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        out
    }

    /// Sur événement, avec un mot de passe refusé d'abord ; et les réglages impossibles.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn events_refusals_and_bad_settings() {
        let (dir, sim, hub, id) = house("evenement").await;
        let rec = || hub.camera(&id).unwrap().rec;
        hub.update_camera(&id, super::super::CameraPatch { password: Some("mauvais".into()), ..Default::default() }, Source::User).unwrap();
        let c = RecordConfig { mode: RecordMode::Event, before_s: 200, after_s: 1, quality: crate::camera::Quality::Sub, audio: false };
        hub.set_camera_record(&id, c, Source::User).unwrap();
        assert_eq!((rec().config.before_s, rec().config.after_s), (30, 5), "bornes");
        until("refus", 15, || rec().state == RecordState::Failing).await;
        assert!(rec().error.unwrap().contains("refusé"));
        // Pas d'essais en boucle avec un mauvais mot de passe (le direct du mouvement en fait un aussi).
        let n = sim.state.auth_failures.load(std::sync::atomic::Ordering::Relaxed);
        sleep(Duration::from_secs(4)).await;
        assert_eq!(sim.state.auth_failures.load(std::sync::atomic::Ordering::Relaxed), n);

        hub.update_camera(&id, super::super::CameraPatch { password: Some("CODE1234".into()), ..Default::default() }, Source::User).unwrap();
        until("connexion", 15, || matches!(rec().state, RecordState::Watching | RecordState::Recording)).await;
        hub.record_event(&id);
        until("événement", 5, || rec().state == RecordState::Recording).await;
        assert!(rec().since.is_some());

        for (set, why) in [
            (RecordingSettings { limit_gb: 0, ..Default::default() }, "de 1 à"),
            (RecordingSettings { limit_gb: 100_000, folder: Some(dir.join("videos")), ..Default::default() }, "au plus sur ce disque"),
            (RecordingSettings { limit_gb: 1, folder: Some("videos".into()), ..Default::default() }, "chemin complet"),
            (RecordingSettings { limit_gb: 1, folder: Some("\\\\serveur\\partage".into()), ..Default::default() }, "dossier réseau"),
            (RecordingSettings { limit_gb: 1, folder: Some(dir.join("homesmart.json").join("x")), ..Default::default() }, "impossible d'écrire"),
        ] {
            let e = hub.set_recording(set, Source::User).await.unwrap_err();
            assert!(format!("{e:#}").contains(why), "{e:#}");
        }
        assert_eq!(hub.recording().await.settings.limit_gb, 1, "réglages gardés");
        assert_eq!(rec().state, RecordState::Recording, "un refus n'interrompt rien");

        // Autre dossier : les anciens fichiers restent où ils sont, la suite va dans le nouveau.
        hub.set_recording(RecordingSettings { limit_gb: 2, max_days: Some(7), folder: Some(dir.join("autre")) }, Source::User).await.unwrap();
        assert_eq!(walk(&dir.join("videos")).len(), 1);
        until("reprise", 15, || matches!(rec().state, RecordState::Watching | RecordState::Recording)).await;
        hub.record_event(&id);
        until("suite", 10, || !walk(&dir.join("autre")).is_empty()).await;
        // Caméra supprimée : ses enregistrements restent, et s'effacent à la demande.
        hub.remove_camera(&id, Source::User).unwrap();
        until("fichier fini", 10, || walk(&dir.join("autre")).iter().all(|f| !f.contains(".part"))).await;
        let v = hub.recording().await;
        assert_eq!((v.cameras.len(), &v.cameras[0].camera), (1, &None));
        assert_eq!(hub.delete_footage(&v.cameras[0].folder, None, Source::User).await.unwrap().0, 1);
        hub.shutdown_all().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
