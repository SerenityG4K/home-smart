//! `Remote` : le serveur vu du client, avec la même API que le `Hub` (mêmes noms, mêmes
//! signatures) pour que l'interface n'ait presque rien à changer.
//!
//! - Lectures : servies par un cache local, rafraîchi en tâche de fond (lots `Get` toutes les
//!   250 ms au plus, aussitôt après un événement du serveur ou une action). Une lecture jamais
//!   faite rend la valeur par défaut le temps d'un aller-retour.
//! - Actions : appels au serveur ; les versions synchrones attendent la réponse (le hub
//!   répondait tout de suite, le serveur en quelques millisecondes sur le réseau local).
//! - Images, son, téléchargements : messages binaires poussés par le serveur.
//! - Journal et historique d'énergie : copies locales tenues à jour.

use super::conn::{self, Credentials, Failure, Ws};
use super::profile::{self, Profile};
use crate::native::Protocol;
use crate::api::{self, binary, ClientMsg, GetKey, ServerMsg, WatchCam, Welcome};
use crate::camera::stream::AudioSink;
use crate::camera::{Frame, Quality};
use crate::energy::EnergyStore;
use crate::hub::{Alert, Event, Level, Source};
use anyhow::{anyhow, bail, Context, Result};
use futures::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Notify};
use tokio_tungstenite::tungstenite::Message;

/// Une lecture non redemandée depuis ce délai n'est plus rafraîchie.
const WANTED_FOR: Duration = Duration::from_secs(3);
/// Une caméra non affichée depuis ce délai n'est plus regardée.
const WATCH_FOR: Duration = Duration::from_millis(2500);
/// Entrées du journal recopiées au départ.
const JOURNAL_FIRST: usize = 5000;
const JOURNAL_KEEP: usize = 20_000;
/// Délai d'une action synchrone.
const SYNC_TIMEOUT: Duration = Duration::from_secs(20);

/// État de la liaison avec le serveur.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkState {
    /// Pas de session : écran de connexion (avec la raison, s'il y en a une).
    LoggedOut { reason: Option<String> },
    Connecting,
    Online,
    /// Lien perdu : nouvelle tentative en cours.
    Offline { reason: String },
    /// Certificat inconnu : à faire confirmer (son empreinte).
    Untrusted { fingerprint: String },
    /// Certificat différent de celui retenu.
    Changed { expected: String, seen: String },
    /// Identifiants refusés.
    Denied { reason: String, retry_after_s: Option<u64> },
    /// Mot de passe accepté : le compte demande son code de double authentification (`reason` :
    /// le code précédent était faux).
    NeedCode { reason: Option<String> },
}

type Done = Box<dyn FnOnce(Result<Value>) + Send>;
type Progress = Arc<dyn Fn(Value) + Send + Sync>;

struct Pending {
    done: Done,
    progress: Option<Progress>,
}

struct Entry {
    method: String,
    args: Value,
    raw: Option<Value>,
    hash: u64,
    version: u64,
    typed: Option<(u64, Arc<dyn Any + Send + Sync>)>,
    accessed: Instant,
    fetched: Option<Instant>,
    every: Duration,
    inflight: bool,
}

#[derive(Clone, Copy)]
struct Watched {
    accessed: Option<Instant>,
    want: Option<(Quality, Instant)>,
}

struct Download {
    file: std::fs::File,
    path: PathBuf,
    size: Option<u64>,
    received: u64,
    done: Option<tokio::sync::oneshot::Sender<Result<PathBuf>>>,
}

/// Copie locale du journal du serveur (plus récente à la fin).
#[derive(Default)]
struct Mirror {
    entries: VecDeque<Alert>,
    last_id: u64,
    len: usize,
    synced: bool,
}

/// Export d'enregistrement : téléchargement vers le PC du client.
#[derive(Clone)]
enum Fetch {
    Running(Arc<AtomicU64>, u64),
    Done(PathBuf),
    Failed(String),
}

pub struct Remote {
    rt: tokio::runtime::Handle,
    pub events: broadcast::Sender<Event>,
    profile: Mutex<Profile>,
    creds: Mutex<Option<Credentials>>,
    /// Identifiants en attente du code de double authentification (`submit_code`).
    awaiting_code: Mutex<Option<Credentials>>,
    state: Mutex<LinkState>,
    welcome: Mutex<Option<Welcome>>,
    out: Mutex<Option<mpsc::UnboundedSender<Message>>>,
    wake: Notify,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, Pending>>,
    gets: Mutex<HashMap<u64, Vec<String>>>,
    cache: Mutex<HashMap<String, Entry>>,
    poll_now: Notify,
    dirty: AtomicBool,
    frames: Mutex<HashMap<(String, bool), Arc<Frame>>>,
    watched: Mutex<HashMap<(String, bool), Watched>>,
    watch_sent: Mutex<Vec<WatchCam>>,
    waker: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
    audio: Mutex<HashMap<(String, bool), AudioSink>>,
    downloads: Mutex<HashMap<u64, Download>>,
    exports: Mutex<HashMap<PathBuf, Fetch>>,
    journal: Mutex<Mirror>,
    journal_now: AtomicBool,
    journal_hook: RwLock<Option<Arc<dyn Fn(&[Alert]) + Send + Sync>>>,
    energy: Mutex<Option<(u64, Arc<EnergyStore>)>>,
    local_server: Mutex<Option<std::process::Child>>,
    /// Certificats des serveurs de cette machine (`tls/cert.pem` de leur dossier de données) :
    /// un serveur local n'est accepté sans question que s'il présente l'un d'eux. N'importe quel
    /// programme peut écouter sur 127.0.0.1 : l'adresse seule ne prouve rien.
    local_certs: Mutex<Vec<PathBuf>>,
    /// Toujours télécharger les fichiers, même d'un serveur sur ce PC (essais).
    always_download: AtomicBool,
    /// Démarrer le serveur de ce PC s'il est éteint (jamais en démo).
    starts_server: AtomicBool,
    me: std::sync::Weak<Remote>,
}

impl Remote {
    /// Prépare la liaison ; se connecte tout de suite si un jeton est gardé.
    pub fn new(rt: tokio::runtime::Handle, profile: Profile) -> Arc<Remote> {
        let (events, _) = broadcast::channel(256);
        let token = if profile.remember { profile::load_token() } else { None };
        let r = Arc::new_cyclic(|me| Remote {
            me: me.clone(),
            rt: rt.clone(),
            events,
            profile: Mutex::new(profile),
            creds: Mutex::new(token.map(Credentials::Token)),
            awaiting_code: Mutex::default(),
            state: Mutex::new(LinkState::Connecting),
            welcome: Mutex::default(),
            out: Mutex::default(),
            wake: Notify::new(),
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            gets: Mutex::default(),
            cache: Mutex::default(),
            poll_now: Notify::new(),
            dirty: AtomicBool::new(false),
            frames: Mutex::default(),
            watched: Mutex::default(),
            watch_sent: Mutex::default(),
            waker: RwLock::default(),
            audio: Mutex::default(),
            downloads: Mutex::default(),
            exports: Mutex::default(),
            journal: Mutex::default(),
            journal_now: AtomicBool::new(false),
            journal_hook: RwLock::default(),
            energy: Mutex::default(),
            local_server: Mutex::default(),
            // Le serveur que ce client démarre lui-même range ses données à côté de la configuration.
            local_certs: Mutex::new(crate::config::default_path().parent().map(|d| d.join("tls").join("cert.pem")).into_iter().collect()),
            always_download: AtomicBool::new(false),
            starts_server: AtomicBool::new(true),
        });
        rt.spawn(r.clone().link_loop());
        rt.spawn(r.clone().poller());
        r
    }

    // ---------- Liaison ----------

    pub fn state(&self) -> LinkState {
        self.state.lock().unwrap().clone()
    }

    pub fn welcome(&self) -> Option<Welcome> {
        self.welcome.lock().unwrap().clone()
    }

    pub fn profile(&self) -> Profile {
        self.profile.lock().unwrap().clone()
    }

    /// Garde la taille du texte de ce poste, et l'inscrit au journal.
    pub fn set_text_scale(&self, scale: f32) {
        {
            let mut p = self.profile.lock().unwrap();
            if (p.text_scale - scale).abs() < 0.001 {
                return;
            }
            p.text_scale = scale;
            if let Err(e) = p.save() {
                tracing::warn!("taille du texte non gardée : {e:#}");
            }
        }
        if self.is_online() {
            self.log(Level::Info, Source::User, "", format!("Taille du texte de l'application : {:.0} %", scale * 100.0));
        }
    }

    pub fn is_online(&self) -> bool {
        matches!(*self.state.lock().unwrap(), LinkState::Online)
    }

    fn set_state(&self, s: LinkState) {
        let changed = {
            let mut cur = self.state.lock().unwrap();
            let changed = *cur != s;
            *cur = s;
            changed
        };
        if changed {
            self.repaint();
        }
    }

    /// Connexion par identifiant et mot de passe (écran de connexion).
    pub fn login(&self, server: &str, user: &str, password: &str, remember: bool) -> Result<()> {
        profile::endpoint(server)?;
        {
            let mut p = self.profile.lock().unwrap();
            p.server = server.trim().to_string();
            p.user = user.trim().to_string();
            p.remember = remember;
            let _ = p.save();
        }
        *self.awaiting_code.lock().unwrap() = None;
        *self.creds.lock().unwrap() = Some(Credentials::Password { user: user.trim().to_string(), password: password.to_string(), remember, code: None });
        self.set_state(LinkState::Connecting);
        self.wake.notify_one();
        Ok(())
    }

    /// Code de double authentification (ou code de secours) demandé après le mot de passe.
    pub fn submit_code(&self, code: &str) {
        let Some(Credentials::Password { user, password, remember, .. }) = self.awaiting_code.lock().unwrap().take() else {
            return;
        };
        *self.creds.lock().unwrap() = Some(Credentials::Password { user, password, remember, code: Some(code.trim().to_string()) });
        self.set_state(LinkState::Connecting);
        self.wake.notify_one();
    }

    /// Double authentification activée sur le compte connecté.
    pub fn mfa_enabled(&self) -> bool {
        self.welcome.lock().unwrap().as_ref().is_some_and(|w| w.mfa)
    }

    /// Certificat d'un serveur de cette machine (son `tls/cert.pem`) à accepter sans question quand
    /// il répond sur 127.0.0.1 : serveur de démonstration, essais.
    pub fn allow_local_certificate(&self, cert_pem: PathBuf) {
        self.local_certs.lock().unwrap().push(cert_pem);
    }

    /// L'empreinte vue est celle d'un certificat rangé par un serveur de cette machine.
    fn is_local_certificate(&self, fp: &str) -> bool {
        self.local_certs.lock().unwrap().iter().any(|p| crate::client::fingerprint_of_pem_file(p).as_deref() == Some(fp))
    }

    /// Accepte le certificat vu (après comparaison de l'empreinte avec celle du serveur).
    pub fn trust(&self, fingerprint: &str) {
        {
            let mut p = self.profile.lock().unwrap();
            if let Ok(ep) = profile::endpoint(&p.server) {
                p.pins.insert(ep.key(), fingerprint.to_string());
                let _ = p.save();
            }
        }
        self.set_state(LinkState::Connecting);
        self.wake.notify_one();
    }

    /// Ferme la session (le jeton est révoqué sur le serveur).
    pub fn logout(&self) {
        self.send(ClientMsg::Logout);
        profile::save_token("");
        *self.creds.lock().unwrap() = None;
        *self.welcome.lock().unwrap() = None;
        self.set_state(LinkState::LoggedOut { reason: None });
        self.wake.notify_one();
    }

    /// Abandonne la connexion en cours (retour à l'écran de connexion).
    pub fn cancel(&self) {
        *self.creds.lock().unwrap() = None;
        *self.awaiting_code.lock().unwrap() = None;
        self.set_state(LinkState::LoggedOut { reason: None });
        self.wake.notify_one();
    }

    async fn link_loop(self: Arc<Self>) {
        let mut backoff = Duration::from_millis(500);
        let mut tried_local = false;
        loop {
            let creds = self.creds.lock().unwrap().as_ref().map(|c| match c {
                Credentials::Password { user, password, remember, code } => Credentials::Password { user: user.clone(), password: password.clone(), remember: *remember, code: code.clone() },
                Credentials::Token(t) => Credentials::Token(t.clone()),
            });
            let Some(creds) = creds else {
                if !matches!(self.state(), LinkState::LoggedOut { .. } | LinkState::Denied { .. } | LinkState::NeedCode { .. }) {
                    self.set_state(LinkState::LoggedOut { reason: None });
                }
                self.wake.notified().await;
                continue;
            };
            let prof = self.profile();
            let ep = match profile::endpoint(&prof.server) {
                Ok(e) => e,
                Err(e) => {
                    *self.creds.lock().unwrap() = None;
                    self.set_state(LinkState::LoggedOut { reason: Some(format!("{e:#}")) });
                    continue;
                }
            };
            if !matches!(self.state(), LinkState::Offline { .. }) {
                self.set_state(LinkState::Connecting);
            }
            match conn::open(&ep, prof.pin_for(&prof.server)).await {
                Err(Failure::Network(e)) => {
                    // Serveur sur ce PC et éteint : on le démarre (une fois).
                    if ep.is_loopback() && !tried_local && self.starts_server.load(Ordering::Relaxed) {
                        tried_local = true;
                        self.start_local_server(ep.port);
                        backoff = Duration::from_millis(700);
                    }
                    self.set_state(LinkState::Offline { reason: e });
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = self.wake.notified() => {}
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(8));
                }
                Err(Failure::Untrusted(fp)) => {
                    if ep.is_loopback() && self.is_local_certificate(&fp) {
                        // Serveur de cette machine, certificat lu dans son dossier : retenu d'office.
                        let mut p = self.profile.lock().unwrap();
                        p.pins.insert(ep.key(), fp);
                        let _ = p.save();
                        continue;
                    }
                    self.set_state(LinkState::Untrusted { fingerprint: fp });
                    self.wait_user().await;
                }
                Err(Failure::Changed { expected, seen }) => {
                    self.set_state(LinkState::Changed { expected, seen });
                    self.wait_user().await;
                }
                Err(Failure::Denied { reason, retry_after_s, .. }) => {
                    self.set_state(LinkState::Denied { reason, retry_after_s });
                    self.wait_user().await;
                }
                Ok((mut ws, _fp)) => match conn::authenticate(&mut ws, &creds).await {
                    Err(Failure::Denied { reason, retry_after_s, need_code }) => {
                        *self.creds.lock().unwrap() = None;
                        if let (true, Credentials::Password { user, password, remember, code }) = (need_code, &creds) {
                            // Mot de passe juste : on garde les identifiants le temps de taper le code.
                            *self.awaiting_code.lock().unwrap() = Some(Credentials::Password { user: user.clone(), password: password.clone(), remember: *remember, code: None });
                            self.set_state(LinkState::NeedCode { reason: code.is_some().then_some(reason) });
                        } else if matches!(creds, Credentials::Token(_)) {
                            profile::save_token("");
                            self.set_state(LinkState::LoggedOut { reason: Some(reason) });
                        } else {
                            self.set_state(LinkState::Denied { reason, retry_after_s });
                        }
                    }
                    Err(e) => {
                        self.set_state(LinkState::Offline { reason: e.to_string() });
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(8));
                    }
                    Ok(w) => {
                        backoff = Duration::from_millis(500);
                        if !w.token.is_empty() {
                            if prof.remember {
                                profile::save_token(&w.token);
                            }
                            *self.creds.lock().unwrap() = Some(Credentials::Token(w.token.clone()));
                        }
                        *self.welcome.lock().unwrap() = Some(w);
                        let ended = self.clone().session(ws).await;
                        if let Some(reason) = ended {
                            // Session fermée par le serveur (révoquée, expirée).
                            *self.creds.lock().unwrap() = None;
                            profile::save_token("");
                            *self.welcome.lock().unwrap() = None;
                            self.set_state(LinkState::LoggedOut { reason: Some(reason) });
                        } else if self.creds.lock().unwrap().is_some() {
                            self.set_state(LinkState::Offline { reason: "connexion perdue".into() });
                        }
                    }
                },
            }
        }
    }

    /// Démo : si son serveur tarde à répondre, ne pas lancer à sa place le vrai serveur, avec les
    /// vraies données (à appeler avant `login`).
    pub fn never_start_server(&self) {
        self.starts_server.store(false, Ordering::Relaxed);
    }

    /// Attend une décision de l'utilisateur (connexion, confiance, abandon).
    async fn wait_user(&self) {
        self.wake.notified().await;
    }

    /// Lance `homesmart-server` (à côté de ce programme) quand le serveur est sur ce PC et éteint.
    fn start_local_server(&self, port: u16) {
        let Ok(me) = std::env::current_exe() else { return };
        let exe = me.with_file_name(if cfg!(windows) { "homesmart-server.exe" } else { "homesmart-server" });
        if !exe.exists() {
            return;
        }
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("run");
        // Port habituel : les réglages du serveur décident de l'écoute (réseau local compris) ;
        // un autre port : ce PC seulement.
        if port != api::DEFAULT_PORT {
            cmd.args(["--listen", &format!("127.0.0.1:{port}")]);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000 | 0x0000_0008); // CREATE_NO_WINDOW | DETACHED_PROCESS
        }
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(child) => {
                tracing::info!("serveur HomeSmart local démarré ({})", exe.display());
                *self.local_server.lock().unwrap() = Some(child);
            }
            Err(e) => tracing::warn!("serveur local non démarré : {e}"),
        }
    }

    /// Une session ouverte : renvoie `Some(raison)` si le serveur l'a fermée, `None` si le lien
    /// est tombé.
    async fn session(self: Arc<Self>, ws: Ws) -> Option<String> {
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        *self.out.lock().unwrap() = Some(tx);
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        // Reprise : tout est redemandé.
        for e in self.cache.lock().unwrap().values_mut() {
            e.inflight = false;
            e.fetched = None;
        }
        self.watch_sent.lock().unwrap().clear();
        let listening: Vec<(String, bool)> = self.audio.lock().unwrap().keys().cloned().collect();
        for (id, pb) in listening {
            self.fire("listen", json!([id, pb, true]));
        }
        self.journal.lock().unwrap().synced = false;
        self.journal_now.store(true, Ordering::Relaxed);
        self.set_state(LinkState::Online);
        self.poll_now.notify_one();
        let _ = self.events.send(Event::Cameras);

        let mut closed = None;
        while let Some(m) = stream.next().await {
            match m {
                Ok(Message::Text(t)) => {
                    if let Some(reason) = self.on_text(&t) {
                        closed = Some(reason);
                        break;
                    }
                }
                Ok(Message::Binary(b)) => self.on_binary(&b),
                Ok(Message::Close(_)) => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        *self.out.lock().unwrap() = None;
        writer.abort();
        let pending: Vec<Pending> = self.pending.lock().unwrap().drain().map(|(_, p)| p).collect();
        for p in pending {
            (p.done)(Err(anyhow!("connexion au serveur perdue")));
        }
        self.gets.lock().unwrap().clear();
        for (_, d) in self.downloads.lock().unwrap().drain() {
            if let Some(tx) = d.done {
                let _ = tx.send(Err(anyhow!("connexion au serveur perdue")));
            }
        }
        closed
    }

    fn send(&self, m: ClientMsg) -> bool {
        let Ok(text) = serde_json::to_string(&m) else { return false };
        match self.out.lock().unwrap().as_ref() {
            Some(tx) => tx.send(Message::Text(text.into())).is_ok(),
            None => false,
        }
    }

    fn on_text(&self, t: &str) -> Option<String> {
        let Ok(msg) = serde_json::from_str::<ServerMsg>(t) else { return None };
        match msg {
            ServerMsg::Reply { id, ok, err } => {
                if let Some(p) = self.pending.lock().unwrap().remove(&id) {
                    (p.done)(match err {
                        Some(e) => Err(anyhow!(e)),
                        None => Ok(ok.unwrap_or(Value::Null)),
                    });
                }
                self.dirty.store(true, Ordering::Relaxed);
                self.poll_now.notify_one();
            }
            ServerMsg::Values { id, values } => {
                let keys = self.gets.lock().unwrap().remove(&id).unwrap_or_default();
                let mut changed = false;
                {
                    let mut c = self.cache.lock().unwrap();
                    let now = Instant::now();
                    for k in &keys {
                        if let Some(e) = c.get_mut(k) {
                            e.inflight = false;
                            e.fetched = Some(now);
                        }
                    }
                    for v in values {
                        let Some(k) = keys.get(v.index) else { continue };
                        if let Some(e) = c.get_mut(k) {
                            e.raw = Some(v.value);
                            e.hash = v.hash;
                            e.version += 1;
                            changed = true;
                        }
                    }
                }
                if changed {
                    self.repaint();
                }
            }
            ServerMsg::Event { event } => {
                if let Ok(ev) = serde_json::from_value::<Event>(event) {
                    if matches!(ev, Event::Alert(_) | Event::AlertsCleared) {
                        self.journal_now.store(true, Ordering::Relaxed);
                    }
                    let _ = self.events.send(ev);
                }
                self.dirty.store(true, Ordering::Relaxed);
                self.poll_now.notify_one();
            }
            ServerMsg::Progress { id, value } => {
                let p = self.pending.lock().unwrap().get(&id).and_then(|p| p.progress.clone());
                if let Some(p) = p {
                    p(value);
                }
            }
            ServerMsg::Closed { reason } => return Some(reason),
            ServerMsg::Welcome(_) | ServerMsg::Denied { .. } => {}
        }
        None
    }

    fn on_binary(&self, b: &[u8]) {
        let Some(&kind) = b.first() else { return };
        match kind {
            binary::LIVE_FRAME | binary::PLAYBACK_FRAME => {
                let Some((_, cam, rest)) = api::read_cam_header(b) else { return };
                if rest.len() < 12 {
                    return;
                }
                let seq = u64::from_le_bytes(rest[..8].try_into().unwrap());
                let jpeg = rest[12..].to_vec();
                let playback = kind == binary::PLAYBACK_FRAME;
                let cam = cam.to_string();
                // Accusé tout de suite : le serveur prépare la suivante pendant le décodage.
                self.send(ClientMsg::FrameAck { cam: cam.clone(), playback });
                match crate::vision::picture::decode(&jpeg) {
                    Ok(mut f) => {
                        f.seq = seq;
                        self.frames.lock().unwrap().insert((cam, playback), Arc::new(f));
                        self.repaint();
                    }
                    Err(e) => tracing::debug!("image illisible ({cam}) : {e:#}"),
                }
            }
            binary::LIVE_AUDIO | binary::PLAYBACK_AUDIO => {
                let Some((_, cam, rest)) = api::read_cam_header(b) else { return };
                if rest.len() < 4 {
                    return;
                }
                let rate = u32::from_le_bytes(rest[..4].try_into().unwrap());
                let sink = self.audio.lock().unwrap().get(&(cam.to_string(), kind == binary::PLAYBACK_AUDIO)).cloned();
                if let Some(sink) = sink {
                    let samples: Vec<f32> = rest[4..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
                    sink(&samples, rate);
                }
            }
            binary::FILE_CHUNK => {
                if b.len() < 17 {
                    return;
                }
                let transfer = u64::from_le_bytes(b[1..9].try_into().unwrap());
                let offset = u64::from_le_bytes(b[9..17].try_into().unwrap());
                let mut d = self.downloads.lock().unwrap();
                let Some(dl) = d.get_mut(&transfer) else { return };
                use std::io::{Seek, SeekFrom, Write};
                if dl.file.seek(SeekFrom::Start(offset)).and_then(|_| dl.file.write_all(&b[17..])).is_err() {
                    if let Some(tx) = dl.done.take() {
                        let _ = tx.send(Err(anyhow!("écriture de {} impossible", dl.path.display())));
                    }
                    d.remove(&transfer);
                    return;
                }
                dl.received += (b.len() - 17) as u64;
                Self::finish_download(&mut d, transfer);
            }
            _ => {}
        }
    }

    fn finish_download(d: &mut HashMap<u64, Download>, transfer: u64) {
        let complete = d.get(&transfer).is_some_and(|x| x.size.is_some_and(|s| x.received >= s));
        if complete {
            if let Some(mut x) = d.remove(&transfer) {
                use std::io::Write;
                let _ = x.file.flush();
                if let Some(tx) = x.done.take() {
                    let _ = tx.send(Ok(x.path.clone()));
                }
            }
        }
    }

    // ---------- Rafraîchissement en tâche de fond ----------

    async fn poller(self: Arc<Self>) {
        let mut last_journal = Instant::now() - Duration::from_secs(60);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                _ = self.poll_now.notified() => {
                    // Regroupe les demandes rapprochées.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            }
            if !self.is_online() {
                continue;
            }
            let dirty = self.dirty.swap(false, Ordering::Relaxed);
            let now = Instant::now();
            let mut keys = Vec::new();
            let mut names = Vec::new();
            {
                let mut c = self.cache.lock().unwrap();
                c.retain(|_, e| now.duration_since(e.accessed) < Duration::from_secs(60));
                for (k, e) in c.iter_mut() {
                    if e.inflight || now.duration_since(e.accessed) > WANTED_FOR {
                        continue;
                    }
                    let due = match e.fetched {
                        None => true,
                        Some(f) => now.duration_since(f) >= e.every || (dirty && now.duration_since(f) >= Duration::from_millis(120) && e.every < Duration::from_secs(10)),
                    };
                    if due {
                        e.inflight = true;
                        keys.push(GetKey { method: e.method.clone(), args: e.args.clone(), hash: e.hash });
                        names.push(k.clone());
                    }
                }
            }
            if !keys.is_empty() {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                self.gets.lock().unwrap().insert(id, names.clone());
                if !self.send(ClientMsg::Get { id, keys }) {
                    self.gets.lock().unwrap().remove(&id);
                    let mut c = self.cache.lock().unwrap();
                    for k in names {
                        if let Some(e) = c.get_mut(&k) {
                            e.inflight = false;
                        }
                    }
                }
            }
            self.send_watch();
            if self.journal_now.swap(false, Ordering::Relaxed) || last_journal.elapsed() > Duration::from_secs(5) {
                last_journal = Instant::now();
                self.clone().sync_journal().await;
            }
        }
    }

    fn send_watch(&self) {
        let now = Instant::now();
        let mut list: Vec<WatchCam> = {
            let mut w = self.watched.lock().unwrap();
            w.retain(|_, x| x.accessed.is_some_and(|a| now.duration_since(a) < WATCH_FOR) || x.want.is_some_and(|(_, at)| now.duration_since(at) < WATCH_FOR));
            w.iter()
                .map(|((id, playback), x)| {
                    let want = x.want.filter(|(_, at)| now.duration_since(*at) < WATCH_FOR).map(|(q, _)| q);
                    let max_width = if *playback || want == Some(Quality::Main) { 0 } else { 1280 };
                    WatchCam { id: id.clone(), playback: *playback, max_width, want: if *playback { None } else { want } }
                })
                .collect()
        };
        list.sort_by(|a, b| (&a.id, a.playback).cmp(&(&b.id, b.playback)));
        let mut sent = self.watch_sent.lock().unwrap();
        if *sent != list && self.send(ClientMsg::Watch { cams: list.clone() }) {
            *sent = list;
        }
    }

    async fn sync_journal(self: Arc<Self>) {
        let (after, limit) = {
            let j = self.journal.lock().unwrap();
            if j.synced {
                (j.last_id, JOURNAL_KEEP)
            } else {
                (0, JOURNAL_FIRST)
            }
        };
        let Ok(delta) = self.call::<crate::server_types::JournalDelta>("journal_sync", json!([{ "after": after, "limit": limit }])).await else { return };
        let mut j = self.journal.lock().unwrap();
        if delta.reset {
            j.entries.clear();
        }
        let mut fresh: Vec<Alert> = delta
            .entries
            .into_iter()
            .map(|(id, mut e)| {
                e.id = id;
                e
            })
            .collect();
        fresh.sort_by_key(|e| e.id);
        let first = !j.synced || delta.reset;
        let mut added = Vec::new();
        for e in fresh {
            match j.entries.iter_mut().rev().find(|x| x.id == e.id) {
                Some(x) => *x = e,
                None => {
                    if j.entries.back().is_none_or(|b| b.id < e.id) {
                        if !first {
                            added.push(e.clone());
                        }
                        j.entries.push_back(e);
                    }
                }
            }
        }
        while j.entries.len() > JOURNAL_KEEP {
            j.entries.pop_front();
        }
        j.last_id = delta.last_id.max(j.entries.back().map_or(0, |e| e.id));
        j.len = delta.len;
        j.synced = true;
        drop(j);
        if !added.is_empty() {
            let hook = self.journal_hook.read().unwrap().clone();
            if let Some(h) = hook {
                h(&added);
            }
        }
        self.repaint();
    }

    /// Le journal a été recopié au moins une fois depuis la connexion.
    pub fn journal_ready(&self) -> bool {
        self.journal.lock().unwrap().synced
    }

    /// Appelée avec les nouvelles entrées du journal (pas celles déjà là à la connexion).
    pub fn set_journal_hook(&self, f: Arc<dyn Fn(&[Alert]) + Send + Sync>) {
        *self.journal_hook.write().unwrap() = Some(f);
    }

    fn repaint(&self) {
        if let Some(w) = self.waker.read().unwrap().as_ref() {
            w();
        }
    }

    // ---------- Lectures et appels ----------

    fn key(method: &str, args: &Value) -> String {
        format!("{method}\u{1}{args}")
    }

    /// Lecture servie par le cache (`None` tant qu'elle n'est pas arrivée).
    pub fn read<T: DeserializeOwned + Clone + Send + Sync + 'static>(&self, method: &str, args: Value) -> Option<T> {
        self.read_every(method, args, Duration::from_millis(1000))
    }

    fn read_every<T: DeserializeOwned + Clone + Send + Sync + 'static>(&self, method: &str, args: Value, every: Duration) -> Option<T> {
        self.shared(method, args, every).map(|x| T::clone(&x))
    }

    /// Comme `read_every`, sans recopier : pour les longues listes lues à chaque image dessinée.
    fn shared<T: DeserializeOwned + Send + Sync + 'static>(&self, method: &str, args: Value, every: Duration) -> Option<Arc<T>> {
        let key = Self::key(method, &args);
        let mut c = self.cache.lock().unwrap();
        let fresh = !c.contains_key(&key);
        let e = c.entry(key).or_insert_with(|| Entry { method: method.to_string(), args, raw: None, hash: 0, version: 0, typed: None, accessed: Instant::now(), fetched: None, every, inflight: false });
        e.accessed = Instant::now();
        e.every = every;
        if fresh {
            drop(c);
            self.poll_now.notify_one();
            return None;
        }
        let raw = e.raw.as_ref()?;
        if raw.get("__error").is_some() {
            return None;
        }
        if let Some((v, t)) = &e.typed {
            if *v == e.version {
                if let Ok(x) = t.clone().downcast::<T>() {
                    return Some(x);
                }
            }
        }
        match serde_json::from_value::<T>(raw.clone()) {
            Ok(x) => {
                let x = Arc::new(x);
                e.typed = Some((e.version, x.clone()));
                Some(x)
            }
            Err(err) => {
                tracing::warn!("lecture « {method} » illisible : {err}");
                None
            }
        }
    }

    /// Remplace tout de suite la valeur en cache (action dont on connaît le résultat).
    fn optimistic<T: Serialize>(&self, method: &str, args: Value, value: &T) {
        let key = Self::key(method, &args);
        if let Some(e) = self.cache.lock().unwrap().get_mut(&key) {
            if let Ok(v) = serde_json::to_value(value) {
                e.raw = Some(v);
                e.version += 1;
                e.hash = 0;
            }
        }
    }

    fn send_call(&self, method: &str, args: Value, done: Done, progress: Option<Progress>) -> Option<u64> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send_call_id(id, method, args, done, progress)
    }

    fn send_call_id(&self, id: u64, method: &str, args: Value, done: Done, progress: Option<Progress>) -> Option<u64> {
        self.pending.lock().unwrap().insert(id, Pending { done, progress });
        if self.send(ClientMsg::Call { id, method: method.to_string(), args }) {
            Some(id)
        } else {
            if let Some(p) = self.pending.lock().unwrap().remove(&id) {
                (p.done)(Err(anyhow!("serveur HomeSmart injoignable")));
            }
            None
        }
    }

    /// Appel attendu.
    pub async fn call<T: DeserializeOwned>(&self, method: &str, args: Value) -> Result<T> {
        self.call_progress(method, args, None).await
    }

    async fn call_progress<T: DeserializeOwned>(&self, method: &str, args: Value, progress: Option<Progress>) -> Result<T> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.send_call(method, args, Box::new(move |r| drop(tx.send(r))), progress);
        let v = tokio::time::timeout(Duration::from_secs(900), rx).await.map_err(|_| anyhow!("le serveur ne répond pas"))?.map_err(|_| anyhow!("connexion au serveur perdue"))??;
        serde_json::from_value(v).context("réponse du serveur illisible")
    }

    /// Appel attendu depuis le fil de l'interface (réponse en quelques millisecondes).
    pub fn call_sync<T: DeserializeOwned>(&self, method: &str, args: Value) -> Result<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.send_call(method, args, Box::new(move |r| drop(tx.send(r))), None);
        let v = rx.recv_timeout(SYNC_TIMEOUT).map_err(|_| anyhow!("le serveur ne répond pas"))??;
        serde_json::from_value(v).context("réponse du serveur illisible")
    }

    /// Appel sans attendre la réponse (erreur notée seulement).
    pub fn fire(&self, method: &str, args: Value) {
        let m = method.to_string();
        self.send_call(method, args, Box::new(move |r| {
            if let Err(e) = r {
                tracing::warn!("{m} : {e:#}");
            }
        }), None);
    }

    /// Fonction appelée à chaque nouvelle image ou valeur reçue (redessin de l'interface).
    pub fn set_frame_waker(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.waker.write().unwrap() = Some(f);
    }

    /// Télécharge un fichier du serveur (capture, export) dans `dir` ; renvoie le chemin local.
    pub async fn download(&self, server_path: &Path, dir: &Path) -> Result<PathBuf> {
        if self.server_is_local() && server_path.is_file() {
            return Ok(server_path.to_path_buf());
        }
        let name = server_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "fichier".into());
        std::fs::create_dir_all(dir)?;
        let mut local = dir.join(&name);
        let mut n = 2;
        while local.exists() {
            let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let ext = Path::new(&name).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            local = dir.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        let file = std::fs::File::create(&local).with_context(|| format!("création de {}", local.display()))?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.downloads.lock().unwrap().insert(id, Download { file, path: local.clone(), size: None, received: 0, done: Some(tx) });
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        self.send_call_id(id, "download", json!([server_path, id]), Box::new(move |r| drop(rtx.send(r))), None);
        let reply = rrx.await.map_err(|_| anyhow!("connexion au serveur perdue"));
        let size = match reply.and_then(|r| r) {
            Ok(v) => v.get("size").and_then(|s| s.as_u64()).unwrap_or(0),
            Err(e) => {
                self.downloads.lock().unwrap().remove(&id);
                let _ = std::fs::remove_file(&local);
                return Err(e);
            }
        };
        {
            let mut d = self.downloads.lock().unwrap();
            if let Some(x) = d.get_mut(&id) {
                x.size = Some(size);
            }
            Self::finish_download(&mut d, id);
        }
        match rx.await {
            Ok(Ok(p)) => Ok(p),
            Ok(Err(e)) => {
                let _ = std::fs::remove_file(&local);
                Err(e)
            }
            Err(_) => {
                let _ = std::fs::remove_file(&local);
                Err(anyhow!("téléchargement interrompu"))
            }
        }
    }

    /// Essais : télécharger même ce qui est déjà sur ce PC.
    pub fn always_download(&self) {
        self.always_download.store(true, Ordering::Relaxed);
    }

    fn server_is_local(&self) -> bool {
        !self.always_download.load(Ordering::Relaxed)
            && profile::endpoint(&self.profile.lock().unwrap().server).is_ok_and(|e| e.is_loopback())
    }

    /// Le serveur est-il en démonstration ?
    pub fn is_demo(&self) -> bool {
        self.welcome.lock().unwrap().as_ref().is_some_and(|w| w.server.demo)
    }

    /// Le serveur n'est pas au fuseau horaire de cette machine : (le sien, celui d'ici).
    pub fn zone_gap(&self) -> Option<(String, String)> {
        let server = self.welcome.lock().unwrap().as_ref()?.server.zone?;
        crate::api::zone_gap(server, crate::api::local_zone())
    }

    /// Avertissement permanent : identifiants par défaut encore en service.
    pub fn default_credentials(&self) -> bool {
        self.read::<Value>("session", json!([])).and_then(|v| v.get("default_credentials").and_then(|b| b.as_bool())).unwrap_or_else(|| self.welcome.lock().unwrap().as_ref().is_some_and(|w| w.default_credentials))
    }
}

// ================= API du hub =================

impl Remote {
    // ----- Appareils -----
    pub fn list(&self) -> Arc<Vec<crate::hub::DeviceView>> {
        self.shared("list", json!([]), Duration::from_millis(500)).unwrap_or_default()
    }
    pub fn view(&self, id: &str) -> Option<crate::hub::DeviceView> {
        self.list().iter().find(|d| d.id == id).cloned()
    }
    pub fn config_of(&self, id: &str) -> Option<crate::config::DeviceConfig> {
        self.read("config_of", json!([id])).flatten()
    }
    pub fn discovered(&self) -> Vec<crate::hub::DiscoveredView> {
        self.read("discovered", json!([])).unwrap_or_default()
    }
    pub fn trigger_scan(&self) {
        self.fire("trigger_scan", json!([]));
    }
    pub async fn power(&self, id: &str, on: bool, dp: Option<String>, _s: Source) -> Result<String> {
        self.call("power", json!([id, on, dp])).await
    }
    pub async fn set_dps(&self, id: &str, dps: serde_json::Map<String, Value>, _s: Source) -> Result<()> {
        self.call("set_dps", json!([id, dps])).await
    }
    pub async fn set_countdown(&self, id: &str, secs: u64, _s: Source) -> Result<()> {
        self.call("set_countdown", json!([id, secs])).await
    }
    pub fn refresh(&self, id: &str) -> Result<()> {
        self.fire("refresh", json!([id]));
        Ok(())
    }
    pub fn add(&self, cfg: crate::config::DeviceConfig) -> Result<crate::hub::DeviceView> {
        self.call_sync("add", json!([cfg]))
    }
    pub fn update(&self, id: &str, p: crate::hub::DevicePatch) -> Result<crate::hub::DeviceView> {
        self.call_sync("update", json!([id, p]))
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        self.call_sync("remove", json!([id]))
    }
    pub fn set_safety(&self, id: &str, safety: crate::automation::Safety) -> Result<()> {
        self.call_sync("set_safety", json!([id, safety]))
    }
    pub fn schedules(&self) -> Vec<crate::automation::Schedule> {
        self.read("schedules", json!([])).unwrap_or_default()
    }
    pub fn save_schedule(&self, s: crate::automation::Schedule) -> Result<u64> {
        self.call_sync("save_schedule", json!([s]))
    }
    pub fn delete_schedule(&self, id: u64) {
        let _ = self.call_sync::<()>("delete_schedule", json!([id]));
    }
    /// Historique d'énergie (copie locale, relue toutes les 30 s).
    pub fn energy<R>(&self, f: impl FnOnce(&EnergyStore) -> R) -> R {
        let key = Self::key("energy_store", &json!([]));
        let _ = self.read_every::<Value>("energy_store", json!([]), Duration::from_secs(30));
        let (version, raw) = {
            let c = self.cache.lock().unwrap();
            match c.get(&key) {
                Some(e) => (e.version, e.raw.clone()),
                None => (0, None),
            }
        };
        let store = {
            let mut cur = self.energy.lock().unwrap();
            match (&*cur, raw) {
                (Some((v, s)), _) if *v == version => s.clone(),
                (_, Some(raw)) => {
                    let s = Arc::new(EnergyStore::from_json(raw));
                    *cur = Some((version, s.clone()));
                    s
                }
                (Some((_, s)), None) => s.clone(),
                (None, None) => Arc::new(EnergyStore::from_json(Value::Null)),
            }
        };
        f(&store)
    }
    pub fn house(&self) -> crate::house::HousePlan {
        self.read_every("house", json!([]), Duration::from_secs(5)).unwrap_or_default()
    }
    pub fn set_house(&self, plan: crate::house::HousePlan, what: &str, key: &str) {
        self.optimistic("house", json!([]), &plan);
        self.fire("set_house", json!([plan, what, key]));
    }
    pub fn prefs(&self) -> crate::config::Prefs {
        self.read_every("prefs", json!([]), Duration::from_secs(5)).unwrap_or_default()
    }
    pub fn set_prefs(&self, p: crate::config::Prefs) {
        self.optimistic("prefs", json!([]), &p);
        self.fire("set_prefs", json!([p]));
    }

    // ----- Journal (copie locale) -----
    pub fn log(&self, level: Level, _source: Source, device: &str, message: impl Into<String>) {
        self.fire("log", json!([level, device, message.into()]));
    }
    pub fn alerts(&self, limit: usize) -> Vec<Alert> {
        self.journal.lock().unwrap().entries.iter().rev().take(limit).cloned().collect()
    }
    pub fn journal_query(&self, limit: usize, pred: impl Fn(&Alert) -> bool) -> Vec<Alert> {
        self.journal.lock().unwrap().entries.iter().rev().filter(|e| pred(e)).take(limit).cloned().collect()
    }
    pub fn journal_len(&self) -> usize {
        let j = self.journal.lock().unwrap();
        j.len.max(j.entries.len())
    }
    pub fn alerts_after(&self, since: u64) -> Vec<Alert> {
        self.journal.lock().unwrap().entries.iter().rev().take_while(|e| e.id > since).cloned().collect()
    }
    pub fn alert_stats(&self, since: u64) -> (u64, usize) {
        let j = self.journal.lock().unwrap();
        (j.last_id, j.entries.iter().rev().take_while(|e| e.id > since).filter(|e| e.level != Level::Info).count())
    }
    pub fn journal_path(&self) -> PathBuf {
        self.read_every("journal_path", json!([]), Duration::from_secs(30)).unwrap_or_default()
    }
    pub fn recent_problems(&self, limit: usize, days: i64) -> Vec<Alert> {
        self.read::<Vec<(u64, Alert)>>("recent_problems", json!([limit, days]))
            .unwrap_or_default()
            .into_iter()
            .map(|(id, mut e)| {
                e.id = id;
                e
            })
            .collect()
    }
    pub fn problems(&self) -> Vec<crate::hub::Problem> {
        self.read_every("problems", json!([]), Duration::from_millis(700)).unwrap_or_default()
    }
    pub fn dismiss_problem(&self, id: u64, _s: Source) {
        self.fire("dismiss_problem", json!([id]));
    }

    // ----- Scénarios -----
    pub fn scenarios(&self) -> Vec<crate::automation::Scenario> {
        self.read("scenarios", json!([])).unwrap_or_default()
    }
    pub fn add_scenario(&self, s: crate::automation::Scenario, _src: Source) -> Result<crate::automation::Scenario> {
        self.call_sync("add_scenario", json!([s]))
    }
    pub fn remove_scenario(&self, id: u64, _s: Source) {
        let _ = self.call_sync::<()>("remove_scenario", json!([id]));
    }
    pub fn set_scenario_enabled(&self, id: u64, on: bool, _s: Source) {
        let _ = self.call_sync::<()>("set_scenario_enabled", json!([id, on]));
    }

    // ----- Caméras -----
    pub fn cameras(&self) -> Arc<Vec<crate::hub::CameraView>> {
        self.shared("cameras", json!([]), Duration::from_millis(700)).unwrap_or_default()
    }
    pub fn camera(&self, id: &str) -> Option<crate::hub::CameraView> {
        self.cameras().iter().find(|c| c.id == id).cloned()
    }
    pub fn camera_config(&self, id: &str) -> Option<crate::camera::CameraConfig> {
        self.read_every("camera_config", json!([id]), Duration::from_secs(3)).flatten()
    }
    /// L'interface affiche cette caméra : flux gardé ouvert par le serveur, images envoyées.
    pub fn camera_want(&self, id: &str, q: Quality) {
        let now = Instant::now();
        let mut w = self.watched.lock().unwrap();
        let e = w.entry((id.to_string(), false)).or_insert(Watched { accessed: None, want: None });
        // Deux demandes rapprochées (vignette et plein écran) : la plus exigeante.
        let keep = e.want.filter(|(old, at)| *old > q && now.duration_since(*at) < Duration::from_millis(800)).map(|(old, _)| old);
        e.want = Some((keep.unwrap_or(q), now));
        e.accessed = Some(now);
    }
    pub fn camera_frame(&self, id: &str) -> Option<Arc<Frame>> {
        self.watched.lock().unwrap().entry((id.to_string(), false)).or_insert(Watched { accessed: None, want: None }).accessed = Some(Instant::now());
        self.frames.lock().unwrap().get(&(id.to_string(), false)).cloned()
    }
    pub fn camera_playback_frame(&self, id: &str) -> Option<Arc<Frame>> {
        self.watched.lock().unwrap().entry((id.to_string(), true)).or_insert(Watched { accessed: None, want: None }).accessed = Some(Instant::now());
        self.frames.lock().unwrap().get(&(id.to_string(), true)).cloned()
    }
    pub fn add_camera(&self, cfg: crate::camera::CameraConfig, _s: Source) -> Result<crate::hub::CameraView> {
        self.call_sync("add_camera", json!([cfg]))
    }
    pub async fn test_camera(&self, cfg: &crate::camera::CameraConfig, _s: Source) -> crate::hub::TestReport {
        match self.call("test_camera", json!([cfg])).await {
            Ok(r) => r,
            Err(e) => crate::hub::TestReport { video_error: Some(format!("{e:#}")), ..Default::default() },
        }
    }
    pub async fn pair_camera(&self, cfg: crate::camera::CameraConfig, api_port: u16, code: String, _s: Source) -> Result<crate::hub::CameraView> {
        self.call("pair_camera", json!([cfg, api_port, code])).await
    }
    pub fn update_camera(&self, id: &str, p: crate::hub::CameraPatch, _s: Source) -> Result<crate::hub::CameraView> {
        self.call_sync("update_camera", json!([id, p]))
    }
    pub fn remove_camera(&self, id: &str, _s: Source) -> Result<()> {
        self.call_sync("remove_camera", json!([id]))
    }
    pub async fn scan_cameras(&self, _s: Source) -> Vec<crate::camera::discover::Found> {
        self.call("scan_cameras", json!([])).await.unwrap_or_default()
    }
    pub async fn camera_stop(&self, id: &str, _s: Source) -> Result<()> {
        self.call("camera_stop", json!([id])).await
    }
    pub fn camera_retry(&self, id: &str, _s: Source) -> Result<()> {
        self.call_sync("camera_retry", json!([id]))
    }
    pub async fn camera_move(&self, id: &str, pan: f32, tilt: f32, _s: Source) -> Result<()> {
        self.call("camera_move", json!([id, pan, tilt])).await
    }
    pub async fn camera_home(&self, id: &str, _s: Source) -> Result<()> {
        self.call("camera_home", json!([id])).await
    }
    pub async fn camera_goto_preset(&self, id: &str, token: &str, _s: Source) -> Result<()> {
        self.call("camera_goto_preset", json!([id, token])).await
    }
    pub async fn camera_save_preset(&self, id: &str, name: &str, _s: Source) -> Result<String> {
        self.call("camera_save_preset", json!([id, name])).await
    }
    pub async fn camera_remove_preset(&self, id: &str, token: &str, _s: Source) -> Result<()> {
        self.call("camera_remove_preset", json!([id, token])).await
    }
    /// Capture : prise par le serveur, téléchargée dans le dossier des captures de ce PC.
    pub async fn camera_snapshot(&self, id: &str, _s: Source) -> Result<PathBuf> {
        let server_path: PathBuf = self.call("camera_snapshot", json!([id])).await?;
        self.download(&server_path, &crate::camera::captures_dir()).await
    }
    /// Écoute (Some) ou coupe (None) le son du direct, joué sur ce PC.
    pub fn set_camera_audio(&self, id: &str, sink: Option<AudioSink>, _s: Source) -> Result<()> {
        self.set_audio(id, false, sink)
    }
    pub fn set_playback_audio(&self, id: &str, sink: Option<AudioSink>, _s: Source) -> Result<()> {
        self.set_audio(id, true, sink)
    }
    fn set_audio(&self, id: &str, playback: bool, sink: Option<AudioSink>) -> Result<()> {
        let on = sink.is_some();
        match sink {
            Some(s) => self.audio.lock().unwrap().insert((id.to_string(), playback), s),
            None => self.audio.lock().unwrap().remove(&(id.to_string(), playback)),
        };
        self.call_sync("listen", json!([id, playback, on]))
    }
    pub async fn camera_encoders(&self, id: &str) -> Result<Vec<(Quality, crate::hub::EncoderConfig, crate::hub::EncoderOptions)>> {
        self.call("camera_encoders", json!([id])).await
    }
    pub async fn camera_set_encoder(&self, id: &str, q: Quality, new: crate::hub::EncoderConfig, _s: Source) -> Result<Option<String>> {
        self.call("camera_set_encoder", json!([id, q, new])).await
    }
    pub async fn camera_imaging(&self, id: &str) -> Result<(crate::camera::onvif::ImagingSettings, crate::camera::onvif::ImagingOptions)> {
        self.call("camera_imaging", json!([id])).await
    }
    pub async fn camera_set_imaging(&self, id: &str, before: crate::camera::onvif::ImagingSettings, after: crate::camera::onvif::ImagingSettings, _s: Source) -> Result<()> {
        self.call("camera_set_imaging", json!([id, before, after])).await
    }
    pub async fn camera_agent(&self, id: &str) -> Result<crate::camera::agent::AgentState> {
        self.call("camera_agent", json!([id])).await
    }
    pub async fn set_camera_agent_settings(&self, id: &str, before: homesmart_cam_proto::Settings, after: homesmart_cam_proto::Settings, _s: Source) -> Result<homesmart_cam_proto::Settings> {
        self.call("set_camera_agent_settings", json!([id, before, after])).await
    }
    pub fn camera_motion(&self, id: &str) -> Option<crate::camera::MotionConfig> {
        self.read("camera_motion", json!([id])).flatten()
    }
    pub fn set_camera_motion(&self, id: &str, m: crate::camera::MotionConfig, _s: Source) -> Result<()> {
        self.optimistic("camera_motion", json!([id]), &Some(&m));
        self.call_sync("set_camera_motion", json!([id, m]))
    }
    pub fn camera_motion_region(&self, id: &str) -> Option<crate::vision::geom::BBox> {
        self.read_every("camera_motion_region", json!([id]), Duration::from_millis(300)).flatten()
    }
    pub fn camera_tamper(&self, id: &str) -> Option<crate::camera::TamperConfig> {
        self.read("camera_tamper", json!([id])).flatten()
    }
    pub async fn set_camera_tamper(&self, id: &str, t: crate::camera::TamperConfig, _s: Source) -> Result<()> {
        self.call("set_camera_tamper", json!([id, t])).await
    }
    pub async fn set_camera_tapo_password(&self, id: &str, password: &str, _s: Source) -> Result<()> {
        self.call("set_camera_tapo_password", json!([id, password])).await
    }
    pub async fn camera_alarm(&self, id: &str) -> Result<crate::tplink::camera::AlarmConfig> {
        self.call("camera_alarm", json!([id])).await
    }
    pub async fn camera_set_alarm(&self, id: &str, a: crate::tplink::camera::AlarmConfig, _s: Source) -> Result<()> {
        self.call("camera_set_alarm", json!([id, a])).await
    }
    pub async fn camera_trigger_alarm(&self, id: &str, on: bool, _s: Source) -> Result<()> {
        self.call("camera_trigger_alarm", json!([id, on])).await
    }
    pub async fn camera_tapo_sd(&self, id: &str) -> Result<Vec<crate::tplink::camera::SdCard>> {
        self.call("camera_tapo_sd", json!([id])).await
    }
    pub async fn camera_auto_track(&self, id: &str) -> Result<bool> {
        self.call("camera_auto_track", json!([id])).await
    }
    pub async fn camera_set_auto_track(&self, id: &str, on: bool, _s: Source) -> Result<()> {
        self.call("camera_set_auto_track", json!([id, on])).await
    }
    pub fn ffmpeg_status(&self) -> crate::hub::FfmpegStatus {
        self.read("ffmpeg_status", json!([])).unwrap_or_default()
    }
    pub fn install_ffmpeg(&self, _s: Source) {
        self.fire("install_ffmpeg", json!([]));
    }
    pub fn refresh_ffmpeg(&self, _s: Source) {
        self.fire("refresh_ffmpeg", json!([]));
    }

    // ----- Enregistrements -----
    pub async fn camera_recording_days(&self, id: &str, dates: Vec<chrono::NaiveDate>) -> Result<Vec<(chrono::NaiveDate, Option<bool>)>> {
        self.call("camera_recording_days", json!([id, dates])).await
    }
    pub async fn camera_scan_day(&self, id: &str, date: chrono::NaiveDate, prev: Option<crate::camera::playback::DayFootage>, progress: impl Fn(&crate::camera::playback::DayFootage) + Send + Sync + 'static) -> Result<crate::camera::playback::DayFootage> {
        let p: Progress = Arc::new(move |v: Value| {
            if let Ok(d) = serde_json::from_value::<crate::camera::playback::DayFootage>(v) {
                progress(&d);
            }
        });
        self.call_progress("camera_scan_day", json!([id, date, prev]), Some(p)).await
    }
    pub async fn camera_thumbnail(&self, id: &str, at: chrono::DateTime<chrono::Utc>, width: u32, height: u32) -> Result<Frame> {
        self.thumbnail("camera_thumbnail", id, at, width, height).await
    }
    async fn thumbnail(&self, method: &str, id: &str, at: chrono::DateTime<chrono::Utc>, width: u32, height: u32) -> Result<Frame> {
        let v: Value = self.call(method, json!([id, at, width, height])).await?;
        let b64 = v.get("jpeg").and_then(|j| j.as_str()).ok_or_else(|| anyhow!("vignette absente"))?;
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
        crate::vision::picture::decode(&bytes)
    }
    /// État de la relecture ; un export terminé sur le serveur est téléchargé sur ce PC, et
    /// `export_done` donne alors le fichier local.
    pub fn camera_playback(&self, id: &str) -> Option<crate::hub::PlaybackView> {
        let mut v: crate::hub::PlaybackView = self.read_every("camera_playback", json!([id]), Duration::from_millis(400)).flatten()?;
        if let Some(server_path) = v.export_done.clone() {
            let state = self.exports.lock().unwrap().get(&server_path).cloned();
            match state {
                Some(Fetch::Done(local)) => v.export_done = Some(local),
                Some(Fetch::Failed(e)) => {
                    v.export_done = None;
                    v.export_error = Some(format!("téléchargement de l'export : {e}"));
                }
                Some(Fetch::Running(got, size)) => {
                    v.export_done = None;
                    v.exporting = true;
                    v.export_progress = if size > 0 { got.load(Ordering::Relaxed) as f32 / size as f32 } else { 0.99 };
                }
                None => {
                    let counter = Arc::new(AtomicU64::new(0));
                    self.exports.lock().unwrap().insert(server_path.clone(), Fetch::Running(counter, 0));
                    v.export_done = None;
                    v.exporting = true;
                    v.export_progress = 0.0;
                    self.fetch_export(server_path);
                }
            }
        }
        Some(v)
    }
    fn fetch_export(&self, server_path: PathBuf) {
        let me = self.self_arc();
        self.rt.spawn(async move {
            let Some(me) = me else { return };
            let r = me.download(&server_path, &crate::camera::playback::recordings_dir()).await;
            let state = match r {
                Ok(p) => Fetch::Done(p),
                Err(e) => Fetch::Failed(format!("{e:#}")),
            };
            me.exports.lock().unwrap().insert(server_path, state);
            me.repaint();
        });
    }
    pub fn camera_play_recording(&self, id: &str, start: chrono::DateTime<chrono::Local>, end: chrono::DateTime<chrono::Local>, origin: chrono::DateTime<chrono::Local>, _s: Source) -> Result<()> {
        self.call_sync("camera_play_recording", json!([id, start, end, origin]))
    }
    pub fn camera_pause_playback(&self, id: &str, _s: Source) -> Result<Option<chrono::DateTime<chrono::Local>>> {
        self.call_sync("camera_pause_playback", json!([id]))
    }
    pub fn camera_stop_playback(&self, id: &str, _s: Source) -> Result<()> {
        self.call_sync("camera_stop_playback", json!([id]))
    }
    pub fn camera_export_recording(&self, id: &str, start: chrono::DateTime<chrono::Local>, end: chrono::DateTime<chrono::Local>, _s: Source) -> Result<PathBuf> {
        self.export("camera_export_recording", id, start, end)
    }
    fn export(&self, method: &str, id: &str, start: chrono::DateTime<chrono::Local>, end: chrono::DateTime<chrono::Local>) -> Result<PathBuf> {
        let server: PathBuf = self.call_sync(method, json!([id, start, end]))?;
        let name = server.file_name().map(PathBuf::from).unwrap_or_default();
        Ok(crate::camera::playback::recordings_dir().join(name))
    }
    pub fn camera_cancel_export(&self, id: &str, _s: Source) -> Result<()> {
        self.call_sync("camera_cancel_export", json!([id]))
    }
    pub fn camera_clear_export(&self, id: &str) {
        self.fire("camera_clear_export", json!([id]));
    }

    // ----- Enregistrements gardés par HomeSmart -----
    pub fn recording(&self) -> Option<crate::hub::RecordingView> {
        self.read_every("recording", json!([]), Duration::from_secs(3))
    }
    /// Le changement de dossier relit tous ses fichiers : appel sans attendre le fil de l'interface.
    pub async fn set_recording(&self, s: crate::camera::footage::RecordingSettings, _s: Source) -> Result<crate::hub::RecordingView> {
        let v: crate::hub::RecordingView = self.call("set_recording", json!([s])).await?;
        self.optimistic("recording", json!([]), &v);
        Ok(v)
    }
    pub fn set_camera_record(&self, id: &str, c: crate::camera::footage::RecordConfig, _s: Source) -> Result<()> {
        self.call_sync("set_camera_record", json!([id, c]))
    }
    pub async fn footage_days(&self, id: &str, dates: Vec<chrono::NaiveDate>) -> Result<Vec<(chrono::NaiveDate, Option<bool>)>> {
        self.call("rec_days", json!([id, dates])).await
    }
    pub async fn footage_day(&self, id: &str, date: chrono::NaiveDate) -> Result<crate::camera::playback::DayFootage> {
        self.call("rec_day", json!([id, date])).await
    }
    pub async fn footage_thumbnail(&self, id: &str, at: chrono::DateTime<chrono::Utc>, width: u32, height: u32) -> Result<Frame> {
        self.thumbnail("rec_thumbnail", id, at, width, height).await
    }
    pub fn play_footage(&self, id: &str, start: chrono::DateTime<chrono::Local>, end: chrono::DateTime<chrono::Local>, _s: Source) -> Result<()> {
        self.call_sync("rec_play", json!([id, start, end]))
    }
    pub fn export_footage(&self, id: &str, start: chrono::DateTime<chrono::Local>, end: chrono::DateTime<chrono::Local>, _s: Source) -> Result<PathBuf> {
        self.export("rec_export", id, start, end)
    }
    /// Efface les enregistrements d'une caméra (un jour, ou tous) : (fichiers, octets).
    pub async fn delete_footage(&self, folder: &str, day: Option<chrono::NaiveDate>, _s: Source) -> Result<(u32, u64)> {
        self.call("rec_delete", json!([folder, day])).await
    }

    // ----- Vision -----
    pub fn camera_vision(&self, id: &str) -> crate::vision::CameraVision {
        self.read("camera_vision", json!([id])).unwrap_or_default()
    }
    pub fn set_camera_vision(&self, id: &str, v: crate::vision::CameraVision, _s: Source) -> Result<()> {
        self.optimistic("camera_vision", json!([id]), &v);
        self.call_sync("set_camera_vision", json!([id, v]))
    }
    pub fn camera_analysis(&self, id: &str) -> Option<crate::hub::Analysis> {
        self.read_every("camera_analysis", json!([id]), Duration::from_millis(200)).flatten()
    }
    pub fn camera_listening(&self, id: &str) -> Option<crate::hub::Listening> {
        self.read_every("camera_listening", json!([id]), Duration::from_millis(300)).flatten()
    }
    pub fn vision_status(&self) -> crate::hub::VisionStatus {
        self.read_every("vision_status", json!([]), Duration::from_millis(500)).unwrap_or_else(|| crate::hub::VisionStatus { ..Default::default() })
    }
    pub fn vision_settings(&self) -> crate::vision::VisionSettings {
        self.read("vision_settings", json!([])).unwrap_or_default()
    }
    pub fn vision_armed(&self) -> bool {
        self.read("vision_armed", json!([])).unwrap_or(false)
    }
    pub fn set_vision_armed(&self, on: bool, _s: Source) {
        self.optimistic("vision_armed", json!([]), &on);
        self.fire("set_vision_armed", json!([on]));
    }
    pub fn set_vision_accel(&self, a: crate::vision::engine::Accel, _s: Source) {
        self.fire("set_vision_accel", json!([a]));
    }
    pub fn set_vision_person_model(&self, pm: crate::vision::PersonModel, _s: Source) {
        self.fire("set_vision_person_model", json!([pm]));
    }
    pub fn install_vision_models(&self, _s: Source) {
        self.fire("install_vision_models", json!([]));
    }
    pub fn install_listen_models(&self, sounds: bool, speech: bool, _s: Source) {
        self.fire("install_listen_models", json!([sounds, speech]));
    }
    pub fn vision_events(&self, camera: &str, limit: usize) -> Vec<(chrono::DateTime<chrono::Local>, Level, String)> {
        self.read_every("vision_events", json!([camera, limit]), Duration::from_millis(700)).unwrap_or_default()
    }
    pub fn presence_day(&self, camera: &str, date: chrono::NaiveDate) -> [f32; 24] {
        let v: Vec<f32> = self.read_every("presence_day", json!([camera, date]), Duration::from_secs(20)).unwrap_or_default();
        let mut out = [0.0; 24];
        for (o, x) in out.iter_mut().zip(v) {
            *o = x;
        }
        out
    }
    pub fn known_faces(&self) -> Vec<crate::hub::KnownFaceView> {
        self.read("known_faces", json!([])).unwrap_or_default()
    }
    pub fn enroll_face(&self, camera: &str, track: u32, name: &str, _s: Source) -> Result<()> {
        self.call_sync("enroll_face", json!([camera, track, name]))
    }
    /// Photo choisie sur ce PC : envoyée au serveur, qui en tire l'empreinte du visage.
    pub fn enroll_face_photo(&self, path: &Path, name: &str, _s: Source) -> Result<()> {
        let bytes = std::fs::read(path).with_context(|| format!("lecture de {}", path.display()))?;
        if bytes.len() > 12 << 20 {
            bail!("photo trop lourde (12 Mo au plus)");
        }
        use base64::Engine;
        let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.call_sync("enroll_face_photo", json!([name, file, base64::engine::general_purpose::STANDARD.encode(bytes)]))
    }
    pub fn rename_face(&self, id: &str, name: &str, _s: Source) -> Result<()> {
        self.call_sync("rename_face", json!([id, name]))
    }
    pub fn remove_face(&self, id: &str, _s: Source) -> Result<()> {
        self.call_sync("remove_face", json!([id]))
    }

    // ----- Aspirateurs -----
    pub fn vacuums(&self) -> Arc<Vec<crate::hub::VacuumView>> {
        self.shared("vacuums", json!([]), Duration::from_millis(700)).unwrap_or_default()
    }
    pub fn vacuum(&self, id: &str) -> Option<crate::hub::VacuumView> {
        self.vacuums().iter().find(|v| v.id == id).cloned()
    }
    pub fn is_vacuum(&self, id: &str) -> bool {
        self.read("is_vacuum", json!([id])).unwrap_or(false)
    }
    pub fn vacuum_config(&self, id: &str) -> Option<crate::vacuum::VacuumConfig> {
        self.read("vacuum_config", json!([id])).flatten()
    }
    pub async fn vacuum_command(&self, id: &str, cmd: crate::vacuum::Command, _s: Source) -> Result<()> {
        self.call("vacuum_command", json!([id, cmd])).await
    }
    pub fn add_vacuum(&self, cfg: crate::vacuum::VacuumConfig, _s: Source) -> Result<crate::hub::VacuumView> {
        self.call_sync("add_vacuum", json!([cfg]))
    }
    pub fn update_vacuum(&self, id: &str, p: crate::hub::VacuumPatch, _s: Source) -> Result<crate::hub::VacuumView> {
        self.call_sync("update_vacuum", json!([id, p]))
    }
    pub fn remove_vacuum(&self, id: &str, _s: Source) -> Result<()> {
        self.call_sync("remove_vacuum", json!([id]))
    }
    /// Essai d'une liaison d'aspirateur, depuis le serveur.
    pub async fn test_vacuum_link(&self, link: &crate::vacuum::Link) -> Result<(String, crate::vacuum::Status)> {
        self.call("test_vacuum_link", json!([link])).await
    }
    /// Recherche des aspirateurs sur le réseau du serveur.
    pub async fn vacuum_scan(&self, timeout: Duration) -> Vec<crate::vacuum::scan::Found> {
        self.call("vacuum_scan", json!([timeout.as_secs().max(1)])).await.unwrap_or_default()
    }

    // ----- Freebox -----
    /// Une Freebox est-elle associée ? (Lecture rare et légère, pour le menu.)
    pub fn freebox_paired(&self) -> bool {
        self.read_every("freebox_paired", json!([]), Duration::from_secs(5)).unwrap_or(false)
    }
    pub fn freebox(&self) -> Option<crate::hub::FreeboxView> {
        self.read_every("freebox", json!([]), Duration::from_millis(1000))
    }
    pub fn freebox_devices(&self) -> Vec<crate::freebox::LanDevice> {
        self.read_every("freebox_devices", json!([]), Duration::from_secs(5)).unwrap_or_default()
    }
    pub fn freebox_calls(&self) -> Vec<crate::freebox::PhoneCall> {
        self.read_every("freebox_calls", json!([]), Duration::from_secs(5)).unwrap_or_default()
    }
    pub fn freebox_pair(&self) -> Result<()> {
        self.call_sync("freebox_pair", json!([]))
    }
    pub fn freebox_pair_cancel(&self) {
        self.fire("freebox_pair_cancel", json!([]));
    }
    pub fn freebox_remove(&self) -> Result<()> {
        self.call_sync("freebox_remove", json!([]))
    }
    pub async fn freebox_wifi(&self, on: bool) -> Result<()> {
        self.call("freebox_wifi", json!([on])).await
    }
    pub async fn freebox_reboot(&self) -> Result<()> {
        self.call("freebox_reboot", json!([])).await
    }
    pub async fn freebox_calls_read(&self) -> Result<()> {
        self.call("freebox_calls_read", json!([])).await
    }

    // ----- Protocoles natifs (Zigbee…) ; leurs appareils arrivent avec `ha_devices` -----
    pub fn native(&self) -> Vec<crate::native::NativeView> {
        self.read_every("native", json!([]), Duration::from_millis(1000)).unwrap_or_default()
    }
    pub async fn native_ports(&self) -> Result<Vec<crate::native::port::PortInfo>> {
        self.call("native_ports", json!([])).await
    }
    pub async fn native_start(&self, p: Protocol, setup: &crate::native::Setup) -> Result<()> {
        self.call("native_start", json!([p, setup])).await
    }
    /// De quoi connecter un appareil au serveur MQTT de HomeSmart.
    pub async fn native_access(&self, p: Protocol) -> Result<crate::native::Access> {
        self.call("native_access", json!([p])).await
    }
    pub async fn native_remove(&self, p: Protocol) -> Result<()> {
        self.call("native_remove", json!([p])).await
    }
    /// Ouvre le réseau aux nouveaux appareils ; 0 seconde : le referme.
    pub async fn native_pair(&self, p: Protocol, secs: u32, code: &str) -> Result<()> {
        self.call("native_pair", json!([p, secs, code])).await
    }
    /// Libère un appareil lié à un autre réseau, quand on appuie sur son bouton.
    pub async fn native_free(&self, p: Protocol, secs: u32) -> Result<()> {
        self.call("native_free", json!([p, secs])).await
    }
    pub async fn native_answer(&self, p: Protocol, text: &str) -> Result<()> {
        self.call("native_answer", json!([p, text])).await
    }
    pub async fn native_forget(&self, id: &str, force: bool) -> Result<()> {
        self.call("native_forget", json!([id, force])).await
    }
    /// Change la région radio de la clé, parmi celles que le réseau annonce.
    pub async fn native_region(&self, p: Protocol, region: &str) -> Result<()> {
        self.call("native_region", json!([p, region])).await
    }
    pub async fn native_reset(&self, p: Protocol) -> Result<()> {
        self.call("native_reset", json!([p])).await
    }

    // ----- Intégrations Home Assistant -----
    pub fn ha(&self) -> Option<crate::ha::HaView> {
        self.read_every("ha", json!([]), Duration::from_millis(2000))
    }
    pub fn ha_devices(&self) -> Arc<Vec<crate::ha::HaDevice>> {
        self.shared("ha_devices", json!([]), Duration::from_millis(1500)).unwrap_or_default()
    }
    pub async fn ha_catalog(&self) -> Result<Vec<crate::ha::HaIntegration>> {
        self.call("ha_catalog", json!([])).await
    }
    pub async fn ha_install(&self) -> Result<()> {
        self.call("ha_install", json!([])).await
    }
    pub async fn ha_restart(&self) -> Result<()> {
        self.call("ha_restart", json!([])).await
    }
    pub async fn ha_remove_module(&self) -> Result<()> {
        self.call("ha_remove_module", json!([])).await
    }
    pub async fn ha_check_update(&self) -> Result<()> {
        self.call("ha_check_update", json!([])).await
    }
    pub async fn ha_update(&self, version: &str, force: bool) -> Result<()> {
        self.call("ha_update", json!([version, force])).await
    }
    pub async fn ha_rollback(&self) -> Result<()> {
        self.call("ha_rollback", json!([])).await
    }
    /// `Some(question)` : rien n'est parti ; la poser, puis rappeler avec `confirmed`.
    pub async fn ha_set(&self, id: &str, entity: &str, key: &str, value: &Value, confirmed: bool) -> Result<Option<String>> {
        self.call("ha_set", json!([id, entity, key, value, confirmed])).await
    }
    pub async fn ha_power(&self, id: &str, on: bool, confirmed: bool) -> Result<Option<String>> {
        self.call("ha_power", json!([id, on, confirmed])).await
    }
    pub async fn ha_refresh(&self, id: &str) -> Result<()> {
        self.call("ha_refresh", json!([id])).await
    }
    pub async fn ha_show(&self, id: &str, entity: &str, on: bool) -> Result<()> {
        self.call("ha_show", json!([id, entity, on])).await
    }
    pub async fn ha_prefs(&self, id: &str, p: &crate::ha::HaPrefs) -> Result<crate::ha::HaDevice> {
        self.call("ha_prefs", json!([id, p])).await
    }
    pub async fn ha_actions(&self, id: &str) -> Result<Vec<crate::ha::HaAction>> {
        self.call("ha_actions", json!([id])).await
    }
    pub async fn ha_run(&self, id: &str, service: &str, data: &serde_json::Map<String, Value>, confirmed: bool) -> Result<crate::hub::HaRun> {
        self.call("ha_run", json!([id, service, data, confirmed])).await
    }
    pub async fn ha_open(&self, what: &crate::ha::HaOpen) -> Result<crate::ha::HaForm> {
        self.call("ha_open", json!([what])).await
    }
    pub async fn ha_next(&self, flow: &str, input: Option<&Value>) -> Result<crate::ha::HaForm> {
        self.call("ha_next", json!([flow, input])).await
    }
    pub fn ha_abort(&self, flow: &str) {
        self.fire("ha_abort", json!([flow]));
    }
    pub async fn ha_remove_entry(&self, entry: &str) -> Result<()> {
        self.call("ha_remove_entry", json!([entry])).await
    }
    pub async fn ha_reload_entry(&self, entry: &str) -> Result<()> {
        self.call("ha_reload_entry", json!([entry])).await
    }

    // ----- Import Smart Life (mené par le serveur : les clés n'arrivent jamais ici) -----
    pub fn cloud_start(&self, user_code: &str) -> Result<()> {
        self.call_sync("cloud_start", json!([user_code]))
    }
    pub fn cloud_state(&self) -> Option<crate::server_types::CloudStep> {
        self.read_every("cloud_state", json!([]), Duration::from_millis(500)).flatten()
    }
    pub fn cloud_cancel(&self) {
        self.fire("cloud_cancel", json!([]));
    }
    pub fn cloud_import(&self, ids: Vec<String>) -> Result<usize> {
        self.call_sync("cloud_import", json!([ids]))
    }

    // ----- Démonstration -----
    pub fn demo_action(&self, what: &str) {
        self.fire("demo_action", json!([what]));
    }
    pub fn demo_host_shutdown(&self) {
        self.demo_action("host_shutdown");
    }

    // ----- Sécurité -----
    pub async fn change_credentials(&self, current: &str, name: &str, password: &str) -> Result<String> {
        let r = self.call("change_credentials", json!([current, name, password])).await;
        self.dirty.store(true, Ordering::Relaxed);
        self.poll_now.notify_one();
        r
    }
    pub async fn sessions(&self) -> Result<Vec<crate::server_types::SessionView>> {
        self.call("sessions", json!([])).await
    }
    pub async fn revoke_session(&self, id: &str) -> Result<()> {
        self.call("revoke_session", json!([id])).await
    }
    pub async fn security_info(&self) -> Result<crate::server_types::SecurityInfo> {
        self.call("security_info", json!([])).await
    }
    pub async fn connections(&self, filter: crate::server_types::ConnFilter) -> Result<Vec<crate::server_types::ConnRecord>> {
        self.call("connections", json!([filter])).await
    }

    /// Redémarre le serveur (droit « Sécurité ») : après la mise à jour de ses programmes.
    pub async fn restart_server(&self, reason: &str) -> Result<()> {
        self.call::<Value>("restart_server", json!([reason])).await.map(|_| ())
    }

    /// Après `restart_server` : attend que le serveur de ce PC s'arrête puis réponde de nouveau
    /// (40 s au plus), pour qu'un client relancé le trouve debout et n'en démarre pas un second.
    pub async fn wait_local_restart(&self) {
        let Ok(ep) = profile::endpoint(&self.profile.lock().unwrap().server) else { return };
        let up = || {
            let host = ep.host.clone();
            async move { tokio::time::timeout(Duration::from_millis(500), tokio::net::TcpStream::connect((host.as_str(), ep.port))).await.is_ok_and(|r| r.is_ok()) }
        };
        let start = std::time::Instant::now();
        // L'ancien s'arrête ~1,2 s après la demande ; le nouveau répond souvent dans le dixième de
        // seconde qui suit, trop vite pour être vu « tombé » : 5 s au plus de ce côté.
        while up().await && start.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        while !up().await && start.elapsed() < Duration::from_secs(40) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Le serveur est-il sur ce PC ?
    pub fn server_on_this_pc(&self) -> bool {
        profile::endpoint(&self.profile.lock().unwrap().server).is_ok_and(|e| e.is_loopback())
    }

    /// À la fermeture du client : rien à arrêter côté serveur.
    pub fn shutdown(&self) {}
}

impl Remote {
    fn self_arc(&self) -> Option<Arc<Remote>> {
        self.me.upgrade()
    }
}
