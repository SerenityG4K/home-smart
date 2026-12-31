//! Médias vers les clients : images JPEG des caméras (une à la fois par caméra et par client,
//! la suivante après accusé de réception : le débit suit la connexion), son PCM 16 bits, fichiers.

use super::auth::{Granted, Origin};
use super::Server;
use crate::api::{binary, put_cam_header, WatchCam};
use crate::camera::stream::AudioSink;
use crate::camera::Frame;
use crate::hub::{Hub, Source};
use anyhow::{anyhow, bail, Context, Result};
use axum::extract::ws::Message;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};

/// Qualité JPEG des images envoyées.
const JPEG_QUALITY: u8 = 80;
/// Sans accusé de réception dans ce délai, on renvoie quand même (accusé perdu).
const ACK_TIMEOUT: Duration = Duration::from_secs(3);
/// `camera_want` répété à ce rythme pour garder ouverts les flux regardés.
const WANT_EVERY: Duration = Duration::from_millis(700);
/// Morceaux d'un téléchargement.
const CHUNK: usize = 256 * 1024;

type Listeners = Arc<Mutex<Vec<(u64, mpsc::Sender<Message>)>>>;

/// État partagé par toutes les connexions.
pub struct Media {
    /// Réveillé à chaque nouvelle image décodée par le hub.
    frames: Arc<Notify>,
    /// Dernière image encodée par (caméra, relecture, largeur) : plusieurs clients, un seul encodage.
    jpeg: Mutex<HashMap<(String, bool, u32), (u64, Arc<Vec<u8>>)>>,
    /// Clients qui écoutent le son d'une caméra (direct ou relecture).
    audio: Mutex<HashMap<(String, bool), Listeners>>,
}

impl Media {
    pub fn new(hub: &Arc<Hub>) -> Media {
        let frames = Arc::new(Notify::new());
        let n = frames.clone();
        hub.set_frame_waker(Arc::new(move || n.notify_waiters()));
        Media { frames, jpeg: Mutex::default(), audio: Mutex::default() }
    }

    /// Le client écoute (ou plus) le son d'une caméra ; le hub n'a qu'une sortie par caméra,
    /// partagée entre tous les clients qui écoutent.
    pub fn listen(&self, hub: &Arc<Hub>, conn: &Conn, cam: &str, playback: bool, on: bool) -> Result<()> {
        let key = (cam.to_string(), playback);
        let mut map = self.audio.lock().unwrap();
        // Regardé sous ce verrou : `disconnect` passe après `close`, donc après tout ajout.
        let on = on && !conn.is_closed();
        let list = map.entry(key.clone()).or_default().clone();
        let mut l = list.lock().unwrap();
        let was_empty = l.is_empty();
        l.retain(|(id, _)| *id != conn.id);
        if on {
            l.push((conn.id, conn.tx.clone()));
        }
        let now_empty = l.is_empty();
        drop(l);
        if now_empty {
            map.remove(&key);
        }
        drop(map);
        if was_empty && !now_empty {
            let sink = audio_sink(cam, playback, list);
            set_audio(hub, cam, playback, Some(sink), Source::User)?;
        } else if !was_empty && now_empty {
            set_audio(hub, cam, playback, None, Source::User)?;
        }
        Ok(())
    }

    /// Fin d'une connexion : le son qu'elle seule écoutait est coupé.
    pub fn disconnect(&self, hub: &Arc<Hub>, conn: &Conn) {
        let keys: Vec<(String, bool)> = self.audio.lock().unwrap().keys().cloned().collect();
        for (cam, playback) in keys {
            let listening = self.audio.lock().unwrap().get(&(cam.clone(), playback)).is_some_and(|l| l.lock().unwrap().iter().any(|(id, _)| *id == conn.id));
            if listening {
                let mut map = self.audio.lock().unwrap();
                let Some(list) = map.get(&(cam.clone(), playback)).cloned() else { continue };
                list.lock().unwrap().retain(|(id, _)| *id != conn.id);
                if list.lock().unwrap().is_empty() {
                    map.remove(&(cam.clone(), playback));
                    drop(map);
                    let _ = set_audio(hub, &cam, playback, None, Source::System);
                }
            }
        }
    }

    fn encoded(&self, cam: &str, playback: bool, max_width: u32, frame: &Frame) -> Option<Arc<Vec<u8>>> {
        let key = (cam.to_string(), playback, max_width);
        self.jpeg.lock().unwrap().get(&key).filter(|(seq, _)| *seq == frame.seq).map(|(_, j)| j.clone())
    }

    fn remember(&self, cam: &str, playback: bool, max_width: u32, seq: u64, jpeg: Arc<Vec<u8>>) {
        let mut map = self.jpeg.lock().unwrap();
        if map.len() > 64 {
            map.clear();
        }
        map.insert((cam.to_string(), playback, max_width), (seq, jpeg));
    }
}

fn set_audio(hub: &Arc<Hub>, cam: &str, playback: bool, sink: Option<AudioSink>, source: Source) -> Result<()> {
    if playback {
        hub.set_playback_audio(cam, sink, source)
    } else {
        hub.set_camera_audio(cam, sink, source)
    }
}

/// Sortie son du hub → messages binaires vers chaque client qui écoute (perdus si un client est
/// trop lent : le son temps réel ne s'accumule pas).
fn audio_sink(cam: &str, playback: bool, listeners: Listeners) -> AudioSink {
    let kind = if playback { binary::PLAYBACK_AUDIO } else { binary::LIVE_AUDIO };
    let cam = cam.to_string();
    Arc::new(move |samples: &[f32], rate: u32| {
        let mut b = Vec::with_capacity(samples.len() * 2 + cam.len() + 8);
        put_cam_header(&mut b, kind, &cam);
        b.extend_from_slice(&rate.to_le_bytes());
        for s in samples {
            b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        let msg = Message::Binary(b.into());
        for (_, tx) in listeners.lock().unwrap().iter() {
            let _ = tx.try_send(msg.clone());
        }
    })
}

/// Une connexion authentifiée.
pub struct Conn {
    pub id: u64,
    tx: mpsc::Sender<Message>,
    /// Canal fermé : ce qui est déjà lancé (appel, téléchargement) s'arrête aussi.
    closed: AtomicBool,
    granted: Mutex<Granted>,
    pub origin: Origin,
    watch: Mutex<Vec<WatchCam>>,
    watch_changed: Notify,
    /// Images envoyées sans accusé de réception, et dernier numéro envoyé.
    inflight: Mutex<HashMap<(String, bool), (Instant, u64)>>,
    /// Connexion Smart Life en cours (import des clés).
    pub cloud: Mutex<Option<Arc<super::rpc::CloudLogin>>>,
}

impl Conn {
    pub fn new(id: u64, tx: mpsc::Sender<Message>, granted: Granted, origin: Origin) -> Conn {
        Conn { id, tx, closed: AtomicBool::new(false), granted: Mutex::new(granted), origin, watch: Mutex::default(), watch_changed: Notify::new(), inflight: Mutex::default(), cloud: Mutex::default() }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn granted(&self) -> Granted {
        self.granted.lock().unwrap().clone()
    }

    pub fn set_granted(&self, g: Granted) {
        *self.granted.lock().unwrap() = g;
    }

    /// « admin · 192.168.1.20 · HomeSmart (Bureau) » : l'auteur des actions dans le journal.
    pub fn actor(&self) -> String {
        let g = self.granted.lock().unwrap();
        let mut s = format!("{} · {}", g.user, self.origin.place());
        if !self.origin.client.is_empty() {
            s.push_str(" · ");
            s.push_str(&self.origin.client);
        }
        s
    }

    pub async fn send(&self, m: Message) {
        let _ = self.tx.send(m).await;
    }

    pub fn set_watch(&self, cams: Vec<WatchCam>) {
        let cams: Vec<WatchCam> = cams.into_iter().take(32).collect();
        let mut inflight = self.inflight.lock().unwrap();
        inflight.retain(|(id, pb), _| cams.iter().any(|c| &c.id == id && c.playback == *pb));
        *self.watch.lock().unwrap() = cams;
        self.watch_changed.notify_one();
    }

    pub fn ack(&self, cam: &str, playback: bool) {
        if let Some(e) = self.inflight.lock().unwrap().get_mut(&(cam.to_string(), playback)) {
            e.0 = Instant::now() - ACK_TIMEOUT;
        }
        self.watch_changed.notify_one();
    }

    /// Peut-on envoyer une image de cette caméra (rien en attente, et une image plus récente) ?
    fn ready(&self, cam: &str, playback: bool, seq: u64) -> bool {
        match self.inflight.lock().unwrap().get(&(cam.to_string(), playback)) {
            Some((at, last)) => *last != seq && at.elapsed() >= ACK_TIMEOUT,
            None => true,
        }
    }

    fn sent(&self, cam: &str, playback: bool, seq: u64) {
        self.inflight.lock().unwrap().insert((cam.to_string(), playback), (Instant::now(), seq));
    }
}

/// Envoie les images des caméras regardées par une connexion, et garde leurs flux ouverts.
pub async fn frame_pump(server: Arc<Server>, conn: Arc<Conn>) {
    let mut last_want = Instant::now() - WANT_EVERY;
    loop {
        tokio::select! {
            _ = server.media.frames.notified() => {}
            _ = conn.watch_changed.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
        let watch = conn.watch.lock().unwrap().clone();
        if watch.is_empty() {
            continue;
        }
        if last_want.elapsed() >= WANT_EVERY {
            last_want = Instant::now();
            let actor = conn.actor();
            for w in &watch {
                if let Some(q) = w.want {
                    crate::journal::ACTOR.sync_scope(actor.clone(), || server.hub.camera_want(&w.id, q));
                }
            }
        }
        for w in &watch {
            let frame = if w.playback { server.hub.camera_playback_frame(&w.id) } else { server.hub.camera_frame(&w.id) };
            let Some(frame) = frame else { continue };
            if !conn.ready(&w.id, w.playback, frame.seq) {
                continue;
            }
            let (jpeg, width, height) = match server.media.encoded(&w.id, w.playback, w.max_width, &frame) {
                Some(j) => {
                    let (w2, h2) = scaled_size(frame.width, frame.height, w.max_width);
                    (j, w2, h2)
                }
                None => {
                    let f = frame.clone();
                    let max = w.max_width;
                    let Ok(Ok((j, w2, h2))) = tokio::task::spawn_blocking(move || encode_jpeg(&f, max)).await else { continue };
                    let j = Arc::new(j);
                    server.media.remember(&w.id, w.playback, w.max_width, frame.seq, j.clone());
                    (j, w2, h2)
                }
            };
            let kind = if w.playback { binary::PLAYBACK_FRAME } else { binary::LIVE_FRAME };
            let mut b = Vec::with_capacity(jpeg.len() + w.id.len() + 16);
            put_cam_header(&mut b, kind, &w.id);
            b.extend_from_slice(&frame.seq.to_le_bytes());
            b.extend_from_slice(&(width as u16).to_le_bytes());
            b.extend_from_slice(&(height as u16).to_le_bytes());
            b.extend_from_slice(&jpeg);
            if conn.tx.try_send(Message::Binary(b.into())).is_ok() {
                conn.sent(&w.id, w.playback, frame.seq);
            }
        }
    }
}

/// Taille après réduction à `max_width` (0 : taille d'origine), proportions gardées.
fn scaled_size(w: usize, h: usize, max_width: u32) -> (usize, usize) {
    if max_width == 0 || w <= max_width as usize {
        return (w, h);
    }
    let nw = max_width as usize;
    (nw, ((h * nw) / w).max(1))
}

/// Encode une image en JPEG, réduite au besoin (moyenne des pixels couverts).
pub fn encode_jpeg(frame: &Frame, max_width: u32) -> Result<(Vec<u8>, usize, usize)> {
    let (w, h) = scaled_size(frame.width, frame.height, max_width);
    if w > u16::MAX as usize || h > u16::MAX as usize || frame.rgba.len() < frame.width * frame.height * 4 {
        bail!("image invalide");
    }
    let small;
    let pixels = if (w, h) == (frame.width, frame.height) {
        &frame.rgba
    } else {
        small = downscale(&frame.rgba, frame.width, frame.height, w, h);
        &small
    };
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY).encode(pixels, w as u16, h as u16, jpeg_encoder::ColorType::Rgba).map_err(|e| anyhow!("JPEG : {e}"))?;
    Ok((out, w, h))
}

/// Moyenne d'au plus quelques pixels par case (tous si la réduction est faible, sinon un sur
/// `écart / 4`) : assez pour éviter le crénelage, sans coûter cher. Les colonnes sont calculées une
/// fois, et les sommes faites ligne par ligne, dans l'ordre de la mémoire.
fn downscale(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let cols: Vec<(usize, usize, usize)> = (0..dw)
        .map(|x| {
            let x0 = x * sw / dw;
            let x1 = ((x + 1) * sw / dw).max(x0 + 1).min(sw);
            let step = ((x1 - x0) / 4).max(1);
            (x0, step, (x1 - x0).div_ceil(step))
        })
        .collect();
    let mut out = vec![0u8; dw * dh * 4];
    let mut acc = vec![[0u32; 4]; dw];
    for (y, line) in out.chunks_exact_mut(dw * 4).enumerate() {
        let y0 = y * sh / dh;
        let y1 = ((y + 1) * sh / dh).max(y0 + 1).min(sh);
        let step = ((y1 - y0) / 4).max(1);
        acc.fill([0; 4]);
        for yy in (y0..y1).step_by(step) {
            let row = src[yy * sw * 4..(yy + 1) * sw * 4].as_chunks::<4>().0;
            for (a, &(x0, dx, n)) in acc.iter_mut().zip(&cols) {
                let mut x = x0;
                for _ in 0..n {
                    let p = row[x];
                    for c in 0..4 {
                        a[c] += p[c] as u32;
                    }
                    x += dx;
                }
            }
        }
        let rows = (y1 - y0).div_ceil(step);
        for ((o, a), &(_, _, n)) in line.as_chunks_mut::<4>().0.iter_mut().zip(&acc).zip(&cols) {
            let inv = inverse((rows * n) as u32);
            for c in 0..4 {
                o[c] = mean(a[c], inv);
            }
        }
    }
    out
}

/// Division par `n` (49 pixels au plus) remplacée par une multiplication, au résultat identique.
fn inverse(n: u32) -> u32 {
    (1 << 22) / n + 1
}

fn mean(sum: u32, inverse: u32) -> u8 {
    ((sum as u64 * inverse as u64) >> 22) as u8
}

/// Dossiers dont les fichiers peuvent être téléchargés : captures et enregistrements exportés.
fn downloadable(path: &Path) -> Result<PathBuf> {
    const REFUSED: &str = "téléchargement refusé : seuls les captures et les enregistrements exportés sont téléchargeables";
    let roots = [crate::camera::captures_dir(), crate::camera::playback::recordings_dir()];
    // D'abord sur le texte, sans rien ouvrir : chercher un fichier sur un partage réseau désigné par
    // un client lui enverrait les identifiants de ce compte.
    if path.components().any(|c| c == std::path::Component::ParentDir) || !roots.iter().any(|r| path.starts_with(r)) {
        bail!(REFUSED);
    }
    let real = std::fs::canonicalize(path).with_context(|| format!("fichier introuvable : {}", path.display()))?;
    for root in roots {
        if let Ok(root) = std::fs::canonicalize(&root) {
            // Les enregistrements bruts des caméras, rangés à côté, ne se prennent que par un export.
            if real.starts_with(&root) && real.is_file() && !crate::camera::footage::is_footage(&real) {
                return Ok(real);
            }
        }
    }
    bail!(REFUSED)
}

/// Démarre l'envoi d'un fichier par morceaux binaires (numéro de transfert choisi par le client) ;
/// renvoie (taille, nom).
pub fn start_download(conn: &Arc<Conn>, path: &Path, transfer: u64) -> Result<(u64, String)> {
    let real = downloadable(path)?;
    let size = std::fs::metadata(&real)?.len();
    let name = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let conn = conn.clone();
    tokio::spawn(async move { send_file(&conn, &real, transfer).await });
    Ok((size, name))
}

/// Le fichier, morceau par morceau, tant que le canal est ouvert.
async fn send_file(conn: &Conn, real: &Path, transfer: u64) {
    use tokio::io::AsyncReadExt;
    let Ok(mut f) = tokio::fs::File::open(real).await else { return };
    let mut offset = 0u64;
    let mut buf = vec![0u8; CHUNK];
    while !conn.is_closed() {
        let n = match f.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut b = Vec::with_capacity(n + 17);
        b.push(binary::FILE_CHUNK);
        b.extend_from_slice(&transfer.to_le_bytes());
        b.extend_from_slice(&offset.to_le_bytes());
        b.extend_from_slice(&buf[..n]);
        if conn.tx.send(Message::Binary(b.into())).await.is_err() {
            break;
        }
        offset += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La réduction écrite simplement, case par case : la version rapide doit rendre les mêmes pixels.
    fn reference(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
        let mut out = vec![0u8; dw * dh * 4];
        for y in 0..dh {
            let y0 = y * sh / dh;
            let y1 = ((y + 1) * sh / dh).max(y0 + 1).min(sh);
            for x in 0..dw {
                let x0 = x * sw / dw;
                let x1 = ((x + 1) * sw / dw).max(x0 + 1).min(sw);
                let mut acc = [0u32; 4];
                // Au plus 4 × 4 échantillons : assez pour éviter le crénelage, sans coûter cher.
                let sy = ((y1 - y0) / 4).max(1);
                let sx = ((x1 - x0) / 4).max(1);
                let mut n = 0u32;
                let mut yy = y0;
                while yy < y1 {
                    let mut xx = x0;
                    while xx < x1 {
                        let i = (yy * sw + xx) * 4;
                        for c in 0..4 {
                            acc[c] += src[i + c] as u32;
                        }
                        n += 1;
                        xx += sx;
                    }
                    yy += sy;
                }
                let o = (y * dw + x) * 4;
                for c in 0..4 {
                    out[o + c] = (acc[c] / n.max(1)) as u8;
                }
            }
        }
        out
    }

    #[test]
    fn the_fast_reduction_gives_the_very_same_pixels() {
        for n in 1..=64u32 {
            assert!((0..=n * 255).all(|sum| mean(sum, inverse(n)) == (sum / n) as u8), "division par {n}");
        }
        for (sw, sh, dw) in [(2304usize, 1296usize, 960usize), (640, 360, 390), (640, 480, 320), (1000, 562, 333), (1920, 1080, 90), (97, 55, 96), (64, 3, 7), (5, 5, 1)] {
            let mut s = 7u32;
            let src: Vec<u8> = (0..sw * sh * 4)
                .map(|_| {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (s >> 24) as u8
                })
                .collect();
            let (dw, dh) = scaled_size(sw, sh, dw as u32);
            assert!(downscale(&src, sw, sh, dw, dh) == reference(&src, sw, sh, dw, dh), "{sw}×{sh} → {dw}×{dh}");
        }
    }

    /// Session révoquée : le téléchargement s'arrête en route, et le son ne se rebranche pas.
    #[tokio::test]
    async fn a_closed_channel_gets_nothing_more() {
        let dir = std::env::temp_dir().join(format!("hs-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("video.mp4");
        std::fs::write(&file, vec![7u8; CHUNK * 20]).unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let g = Granted { user: "a".into(), perms: vec![], default_credentials: false, mfa: true, token: String::new(), session_hash: "0123456789".into() };
        let conn = Arc::new(Conn::new(1, tx, g, Origin::local("essai")));
        let c = conn.clone();
        let sending = tokio::spawn(async move { send_file(&c, &file, 1).await });
        assert!(rx.recv().await.is_some());
        conn.close();
        let mut late = 0;
        while !sending.is_finished() || !rx.is_empty() {
            late += usize::from(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_ok());
        }
        assert!(late <= 2, "{late} morceaux après la fermeture");
        let hub = Hub::new(dir.join("homesmart.json")).unwrap();
        let media = Media::new(&hub);
        media.listen(&hub, &conn, "cam", false, true).unwrap();
        assert!(media.audio.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_from_elsewhere_is_refused_before_being_opened() {
        let ours = crate::camera::captures_dir();
        for p in [r"\\serveur\partage\x.png".into(), r"/\serveur\partage\x.png".into(), r"\\?\UNC\serveur\partage\x.png".into(), PathBuf::from("x.png"), ours.join("..").join("x.png")] {
            let e = downloadable(&p).unwrap_err().to_string();
            assert!(e.contains("refusé"), "{} : {e}", p.display());
        }
        // Le bon dossier : cherché pour de vrai.
        let e = downloadable(&ours.join("absente-0123456789.png")).unwrap_err().to_string();
        assert!(e.contains("introuvable"), "{e}");
    }

    #[test]
    fn jpeg_encoding_and_scaling() {
        let (w, h) = (64usize, 32usize);
        let mut rgba = vec![0u8; w * h * 4];
        for (i, px) in rgba.chunks_mut(4).enumerate() {
            px.copy_from_slice(&[(i % 255) as u8, 100, 200, 255]);
        }
        let frame = Frame { seq: 1, width: w, height: h, rgba };
        let (jpeg, ew, eh) = encode_jpeg(&frame, 0).unwrap();
        assert_eq!((ew, eh), (64, 32));
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        let (small, sw, sh) = encode_jpeg(&frame, 16).unwrap();
        assert_eq!((sw, sh), (16, 8));
        let decoded = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(&small)).decode().unwrap();
        assert_eq!(decoded.len(), 16 * 8 * 3);
        assert_eq!(scaled_size(1920, 1080, 640), (640, 360));
        assert_eq!(scaled_size(320, 240, 640), (320, 240));
    }
}
