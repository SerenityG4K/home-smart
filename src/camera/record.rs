//! Enregistrement d'une caméra : son flux est copié dans les fichiers de `footage`, sans décoder ni
//! ré-encoder. La HD en H.265 s'enregistre donc sans FFmpeg, et presque sans processeur.
//!
//! `capture` lit le flux RTSP (une connexion à elle, à côté du direct) ; `Muxer` range les paquets,
//! dans un fil à part : un disque lent ne bloque pas le réseau. Sur événement, les dernières secondes
//! restent en mémoire, pour que la séquence commence avant ce qui l'a déclenchée.

use super::footage::{Segment, Store, SEGMENT_SECS};
use super::mp4::{self, Run, Sample, Track, VIDEO_SCALE};
use super::stream::{self, Codec};
use super::StreamStats;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Local, Utc};
use futures::StreamExt;
use retina::codec::{CodecItem, FrameFormat, ParametersRef};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// Paquets en attente du disque (une dizaine de secondes) ; au-delà, on saute à l'image clé suivante.
pub const QUEUE: usize = 512;
/// Mémoire au plus pour les secondes gardées avant un événement.
const BUFFER_MAX: usize = 64 << 20;
/// Paquets au plus en attente d'écriture : une caméra dont l'horloge n'avance pas ne finirait jamais
/// son morceau d'une seconde.
const PENDING_MAX: usize = 16 << 20;
/// Un morceau du fichier par seconde : ce qu'une coupure de courant peut faire perdre…
const FRAGMENT: i64 = VIDEO_SCALE as i64;
/// …sauf si le système garde l'écriture en mémoire : on la force régulièrement.
const SYNC_EVERY: Duration = Duration::from_secs(10);
/// Saut d'horodatage au-delà duquel la caméra a changé d'heure ou de session.
const JUMP: i64 = 10 * VIDEO_SCALE as i64;

/// Pistes de la session en cours.
#[derive(Debug, PartialEq)]
pub struct Tracks {
    pub video: Track,
    pub audio: Option<Track>,
}

pub enum Packet {
    /// `ticks` : horloge de la vidéo depuis le début de la session.
    Video { ticks: i64, key: bool, at: DateTime<Utc>, data: Vec<u8>, tracks: Arc<Tracks> },
    /// `ticks` et `len` : horloge du son.
    Audio { ticks: i64, len: u32, data: Vec<u8> },
}

impl Packet {
    /// Place prise en mémoire : un paquet vide compte aussi.
    fn size(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Packet::Video { data, .. } | Packet::Audio { data, .. } => data.len(),
            }
    }

    fn is_key(&self) -> bool {
        matches!(self, Packet::Video { key: true, .. })
    }
}

/// Faut-il enregistrer maintenant ? Toujours en continu ; sur événement, tant qu'il dure et un peu après.
#[derive(Default)]
pub struct Gate {
    always: AtomicBool,
    active: AtomicBool,
    last: Mutex<Option<Instant>>,
    margins: Mutex<(Duration, Duration)>,
}

impl Gate {
    pub fn set(&self, always: bool, before: Duration, after: Duration) {
        self.always.store(always, Ordering::Relaxed);
        self.active.store(false, Ordering::Relaxed);
        *self.last.lock().unwrap() = None;
        *self.margins.lock().unwrap() = (before, after);
    }

    /// Quelque chose vient de se passer.
    pub fn event(&self) {
        *self.last.lock().unwrap() = Some(Instant::now());
    }

    /// Quelque chose dure (un mouvement) : début, puis fin.
    pub fn hold(&self, on: bool) {
        if self.active.swap(on, Ordering::Relaxed) != on {
            self.event();
        }
    }

    pub fn is_open(&self) -> bool {
        let after = self.margins.lock().unwrap().1;
        self.always.load(Ordering::Relaxed) || self.active.load(Ordering::Relaxed) || self.last.lock().unwrap().is_some_and(|t| t.elapsed() < after)
    }

    fn before(&self) -> Duration {
        self.margins.lock().unwrap().0
    }
}

/// Ce que le rangement signale.
pub enum Note {
    /// Un fichier commence ; `true` : il ne prolonge pas le précédent.
    Started(bool),
    /// Une séquence est finie (plusieurs fichiers si elle est longue) : début, fin, octets.
    Ended(DateTime<Utc>, DateTime<Utc>, u64),
}

/// Range les paquets d'une caméra dans des fichiers successifs.
pub struct Muxer {
    store: Arc<Store>,
    cam: String,
    gate: Arc<Gate>,
    note: Box<dyn Fn(Note) + Send>,
    file: Option<Open>,
    buffer: VecDeque<Packet>,
    /// Octets de `buffer`.
    kept: usize,
    /// Séquence en cours : début, octets des fichiers déjà terminés.
    run: Option<(DateTime<Utc>, u64)>,
}

struct Open {
    out: std::fs::File,
    start: DateTime<Utc>,
    base: i64,
    tracks: Arc<Tracks>,
    seq: u32,
    /// Image reçue, dont la durée n'est pas encore connue.
    last: Option<(i64, bool, Vec<u8>)>,
    video: Vec<Sample>,
    /// Horloge de décodage : au début du morceau en attente, puis à sa fin.
    from: u64,
    to: u64,
    audio: Vec<Sample>,
    audio_from: u64,
    /// Octets de `video` et `audio`.
    pending: usize,
    size: u64,
    synced: Instant,
}

impl Muxer {
    pub fn new(store: Arc<Store>, cam: &str, gate: Arc<Gate>, note: Box<dyn Fn(Note) + Send>) -> Self {
        Muxer { store, cam: cam.to_string(), gate, note, file: None, buffer: VecDeque::new(), kept: 0, run: None }
    }

    pub fn push(&mut self, p: Packet) -> Result<()> {
        if self.file.is_none() && !self.gate.is_open() {
            self.keep(p);
            return Ok(());
        }
        self.kept = 0;
        for old in std::mem::take(&mut self.buffer) {
            self.write(old)?;
        }
        self.write(p)?;
        if self.file.is_some() && !self.gate.is_open() {
            self.finish()?;
        }
        Ok(())
    }

    /// Garde le paquet en mémoire, et oublie ce qui est plus vieux que l'avant-événement. La mémoire
    /// commence toujours par une image clé, et ne dépasse jamais `BUFFER_MAX` : les plus vieilles
    /// images partent d'abord, même si la caméra n'envoie plus d'image clé.
    fn keep(&mut self, p: Packet) {
        if let Packet::Video { key: true, at, .. } = &p {
            let limit = *at - chrono::Duration::from_std(self.gate.before()).unwrap_or_default();
            let cut = if *at <= limit {
                self.buffer.len()
            } else {
                self.buffer.iter().rposition(|q| matches!(q, Packet::Video { key: true, at, .. } if *at <= limit)).unwrap_or(0)
            };
            self.forget(cut);
        }
        while !self.buffer.is_empty() && self.kept + p.size() > BUFFER_MAX {
            let next = self.buffer.iter().skip(1).position(Packet::is_key).map_or(self.buffer.len(), |i| i + 1);
            self.forget(next);
        }
        if (self.buffer.is_empty() && !p.is_key()) || p.size() > BUFFER_MAX {
            return;
        }
        self.kept += p.size();
        self.buffer.push_back(p);
    }

    /// Oublie les `n` paquets les plus anciens.
    fn forget(&mut self, n: usize) {
        self.kept -= self.buffer.drain(..n).map(|p| p.size()).sum::<usize>();
    }

    fn write(&mut self, p: Packet) -> Result<()> {
        let (ticks, key, at, data, tracks) = match p {
            Packet::Video { ticks, key, at, data, tracks } => (ticks, key, at, data, tracks),
            Packet::Audio { ticks, len, data } => {
                if let Some(f) = self.file.as_mut() {
                    f.sound(ticks, len, data);
                    if f.pending >= PENDING_MAX {
                        f.flush(&self.store, &self.cam)?;
                    }
                }
                return Ok(());
            }
        };
        let mut start = at;
        if let Some(f) = &self.file {
            let jump = f.last.as_ref().is_some_and(|(t, ..)| (ticks - t).abs() > JUMP);
            let secs = (ticks - f.base) as f64 / VIDEO_SCALE as f64;
            let day = |t: DateTime<Utc>| t.with_timezone(&Local).date_naive();
            if jump {
                self.close(None)?;
            } else if key && (secs >= SEGMENT_SECS || f.size >= self.store.segment_max() || f.tracks != tracks || day(f.start) != day(at)) {
                // Le fichier suivant reprend exactement où celui-ci finit, tant que l'horloge de la
                // caméra et celle d'ici sont d'accord.
                let next = f.start + chrono::Duration::milliseconds((secs * 1000.0).round() as i64);
                if (next - at).num_milliseconds().abs() < 1500 {
                    start = next;
                }
                self.close(Some(ticks))?;
            }
        }
        if self.file.is_none() {
            if !key {
                return Ok(());
            }
            let fresh = self.run.is_none();
            self.run.get_or_insert((start, 0));
            let mut f = Open::new(self.store.create(&self.cam, start)?, start, ticks, tracks);
            let head = mp4::header(&f.tracks.video, f.tracks.audio.as_ref(), start);
            f.put(&self.store, &self.cam, &head)?;
            self.file = Some(f);
            (self.note)(Note::Started(fresh));
        }
        let Some(f) = self.file.as_mut() else { return Ok(()) };
        f.image(ticks, key, data);
        if (f.to - f.from) as i64 >= FRAGMENT || f.pending >= PENDING_MAX {
            f.flush(&self.store, &self.cam)?;
        }
        Ok(())
    }

    /// Termine le fichier en cours. `next` : horodatage de l'image qui suit, si elle est connue.
    fn close(&mut self, next: Option<i64>) -> Result<Option<Segment>> {
        let Some(mut f) = self.file.take() else { return Ok(None) };
        let r = f.end(next, &self.store, &self.cam);
        drop(f.out);
        let done = self.store.finish(&self.cam);
        if let (Some(s), Some(run)) = (&done, self.run.as_mut()) {
            run.1 += s.size;
        }
        r.map(|_| done)
    }

    /// Fin de la séquence : plus rien à enregistrer, flux coupé, ou arrêt.
    pub fn finish(&mut self) -> Result<()> {
        let r = self.close(None);
        if let Some((start, bytes)) = self.run.take() {
            if let Ok(Some(s)) = &r {
                (self.note)(Note::Ended(start, s.end(), bytes));
            }
        }
        r.map(drop)
    }
}

impl Drop for Muxer {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

impl Open {
    fn new(out: std::fs::File, start: DateTime<Utc>, base: i64, tracks: Arc<Tracks>) -> Self {
        Open { out, start, base, tracks, seq: 0, last: None, video: Vec::new(), from: 0, to: 0, audio: Vec::new(), audio_from: 0, pending: 0, size: 0, synced: Instant::now() }
    }

    fn image(&mut self, ticks: i64, key: bool, data: Vec<u8>) {
        self.settle(Some(ticks));
        self.last = Some((ticks, key, data));
    }

    /// Range l'image en attente : sa durée va jusqu'à la suivante. Des images affichées dans un autre
    /// ordre qu'elles n'arrivent (images B) gardent leur instant d'affichage par `offset`.
    fn settle(&mut self, next: Option<i64>) {
        let Some((ticks, key, data)) = self.last.take() else { return };
        let shown = ticks - self.base;
        let usual = self.video.last().map_or(VIDEO_SCALE / 25, |s| s.duration);
        let duration = next.map_or(usual as i64, |n| n - self.base - self.to as i64).clamp(1, JUMP) as u32;
        self.pending += std::mem::size_of::<Sample>() + data.len();
        self.video.push(Sample { duration, offset: (shown - self.to as i64) as i32, key, data });
        self.to += duration as u64;
    }

    fn sound(&mut self, ticks: i64, len: u32, data: Vec<u8>) {
        let Some(a) = &self.tracks.audio else { return };
        // Le son d'avant la première image n'a pas sa place dans ce fichier.
        let at = ticks - (self.base as i128 * a.scale as i128 / VIDEO_SCALE as i128) as i64;
        if at < 0 {
            return;
        }
        if self.audio.is_empty() {
            self.audio_from = at as u64;
        }
        self.pending += std::mem::size_of::<Sample>() + data.len();
        self.audio.push(Sample { duration: len, offset: 0, key: true, data });
    }

    fn flush(&mut self, store: &Store, cam: &str) -> Result<()> {
        if self.video.is_empty() {
            // Du son sans image, sans fin : il n'a pas de morceau où aller.
            if self.pending >= PENDING_MAX {
                self.audio.clear();
                self.pending = 0;
            }
            return Ok(());
        }
        self.seq += 1;
        let audio = (!self.audio.is_empty()).then_some(Run { base: self.audio_from, samples: &self.audio });
        let bytes = mp4::fragment(self.seq, Run { base: self.from, samples: &self.video }, audio);
        self.put(store, cam, &bytes)?;
        self.from = self.to;
        self.video.clear();
        self.audio.clear();
        self.pending = 0;
        store.progress(cam, (self.to * 1000 / VIDEO_SCALE as u64) as i64);
        if self.synced.elapsed() >= SYNC_EVERY {
            let _ = self.out.sync_data();
            self.synced = Instant::now();
        }
        Ok(())
    }

    fn put(&mut self, store: &Store, cam: &str, bytes: &[u8]) -> Result<()> {
        store.reserve(cam, bytes.len() as u64)?;
        self.out.write_all(bytes).context("écriture de l'enregistrement")?;
        self.size += bytes.len() as u64;
        Ok(())
    }

    fn end(&mut self, next: Option<i64>, store: &Store, cam: &str) -> Result<()> {
        self.settle(next);
        self.flush(store, cam)?;
        let _ = self.out.sync_data();
        Ok(())
    }
}

/// Image clé H.265 : `retina` ne reconnaît que les IDR, alors que beaucoup de caméras envoient des CRA.
/// `data` : unités NAL précédées de leur longueur sur 4 octets.
fn hevc_key(mut data: &[u8]) -> bool {
    while let Some(len) = data.get(..4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize) {
        let Some(&first) = data.get(4) else { return false };
        match (first >> 1) & 0x3f {
            16..=21 => return true,
            0..=15 => return false,
            _ => {}
        }
        data = data.get(4 + len..).unwrap_or_default();
    }
    false
}

fn sound_track(p: Option<ParametersRef<'_>>, encoding: &str) -> Option<Track> {
    let Some(ParametersRef::Audio(p)) = p else { return None };
    let entry = p.mp4_sample_entry().build().ok().or_else(|| mp4::sound_entry(encoding, p.clock_rate(), p.channels().get()))?;
    Some(Track { entry, scale: p.clock_rate(), dims: (0, 0) })
}

/// Lit le flux et envoie ses paquets, jusqu'à une erreur, une coupure, ou l'abandon du futur.
/// `on_stats` est appelé environ une fois par seconde.
pub async fn capture(url: &str, user: &str, password: &str, audio: bool, tx: mpsc::Sender<Packet>, on_stats: impl Fn(StreamStats) + Send) -> Result<()> {
    let opened = stream::open(url, user, password, FrameFormat::MP4, audio.then_some(FrameFormat::MP4), |_| Ok(())).await?;
    let (mut demuxed, index, codec, sound) = (opened.demuxed, opened.video, opened.codec, opened.audio);
    let mut stats = StreamStats { codec: codec.label().into(), ..StreamStats::default() };
    let mut tracks: Option<Arc<Tracks>> = None;
    let (mut window, mut bytes, mut frames, mut skipping) = (Instant::now(), 0u64, 0u32, false);
    loop {
        let item = match timeout(stream::STALL, demuxed.next()).await {
            Err(_) => bail!("plus d'images depuis {} s", stream::STALL.as_secs()),
            Ok(None) => bail!("la caméra a fermé le flux"),
            Ok(Some(r)) => r?,
        };
        let packet = match item {
            CodecItem::VideoFrame(f) => {
                if tracks.is_none() || f.has_new_parameters() {
                    let Some(ParametersRef::Video(v)) = demuxed.streams()[index].parameters() else { continue };
                    let (w, h) = v.pixel_dimensions();
                    (stats.width, stats.height) = (w, h);
                    let entry = v.mp4_sample_entry().build().map_err(|e| anyhow!("vidéo impossible à enregistrer : {e}"))?;
                    let video = Track { entry, scale: VIDEO_SCALE, dims: (w.min(u16::MAX as u32) as u16, h.min(u16::MAX as u32) as u16) };
                    let audio = sound.as_ref().and_then(|(i, enc)| sound_track(demuxed.streams()[*i].parameters(), enc));
                    tracks = Some(Arc::new(Tracks { video, audio }));
                }
                let Some(tracks) = tracks.clone() else { continue };
                let ticks = f.timestamp().elapsed();
                let rap = f.is_random_access_point();
                let data = f.into_data();
                let key = rap || (codec == Codec::H265 && hevc_key(&data));
                (bytes, frames) = (bytes + data.len() as u64, frames + 1);
                if skipping && !key {
                    stats.dropped += 1;
                    continue;
                }
                Packet::Video { ticks, key, at: Utc::now(), data, tracks }
            }
            CodecItem::AudioFrame(f) if !skipping && sound.as_ref().is_some_and(|(i, _)| *i == f.stream_id()) => {
                Packet::Audio { ticks: f.timestamp().elapsed(), len: f.frame_length().get(), data: f.data().to_vec() }
            }
            _ => continue,
        };
        match tx.try_send(packet) {
            Ok(()) => skipping = false,
            Err(mpsc::error::TrySendError::Full(_)) => {
                if !skipping {
                    tracing::warn!("disque trop lent : des images ne sont pas enregistrées");
                }
                (skipping, stats.dropped) = (true, stats.dropped + 1);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => bail!("écriture arrêtée"),
        }
        let elapsed = window.elapsed();
        if elapsed >= Duration::from_secs(1) {
            stats.fps = frames as f32 / elapsed.as_secs_f32();
            stats.kbps = bytes as f32 * 8.0 / 1000.0 / elapsed.as_secs_f32();
            on_stats(stats.clone());
            (window, bytes, frames) = (Instant::now(), 0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::footage::GB;

    fn tracks() -> Arc<Tracks> {
        Arc::new(Tracks { video: Track { entry: vec![0, 0, 0, 8, b'a', b'v', b'c', b'1'], scale: VIDEO_SCALE, dims: (640, 360) }, audio: None })
    }

    /// Image numéro `n` d'un flux à 10 images par seconde, une image clé toutes les 2 s.
    fn image(n: i64, t0: DateTime<Utc>, tracks: &Arc<Tracks>) -> Packet {
        Packet::Video { ticks: 5_000 + n * 9000, key: n % 20 == 0, at: t0 + chrono::Duration::milliseconds(n * 100), data: vec![1; 200], tracks: tracks.clone() }
    }

    fn setup(name: &str, gate: Gate) -> (std::path::PathBuf, Arc<Store>, Muxer, Arc<Gate>, Arc<Mutex<Vec<String>>>) {
        let root = std::env::temp_dir().join(format!("homesmart-record-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (store, gate, notes) = (Arc::new(Store::default()), Arc::new(gate), Arc::new(Mutex::new(Vec::new())));
        store.open(&root, GB, true).unwrap();
        let n = notes.clone();
        let note = Box::new(move |x: Note| {
            n.lock().unwrap().push(match x {
                Note::Started(fresh) => format!("début {fresh}"),
                Note::Ended(a, b, _) => format!("fin {}", (b - a).num_milliseconds()),
            })
        });
        let m = Muxer::new(store.clone(), "cam-a", gate.clone(), note);
        (root, store, m, gate, notes)
    }

    /// Midi : les fichiers changent aussi à minuit.
    fn noon() -> DateTime<Utc> {
        use chrono::TimeZone;
        Local.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn a_long_recording_is_cut_in_files_that_follow_each_other() {
        let gate = Gate::default();
        gate.set(true, Duration::ZERO, Duration::ZERO);
        let (root, store, mut m, _, notes) = setup("suite", gate);
        let (t0, tr) = (noon(), tracks());
        // 700 s, dont le début n'est pas une image clé.
        for n in 7..7000 {
            m.push(image(n, t0, &tr)).unwrap();
        }
        // Le fichier en cours est déjà relisible, à une seconde près.
        let all = |s: &Store| s.between("cam-a", t0, t0 + chrono::Duration::hours(1));
        let live = all(&store);
        assert_eq!(live.len(), 3);
        assert!(live[2].ms >= 97_000 && live[2].path.to_string_lossy().ends_with(".part.mp4"));
        m.finish().unwrap();
        let done = all(&store);
        assert_eq!(done.iter().map(|s| s.ms).collect::<Vec<_>>(), [300_000, 300_000, 98_000]);
        assert_eq!((done[0].start - t0).num_milliseconds(), 2000);
        assert!(done.windows(2).all(|w| w[0].end() == w[1].start));
        for s in &done {
            let (size, secs) = mp4::scan(&s.path).unwrap();
            assert_eq!((size, (secs * 1000.0) as i64), (s.size, s.ms), "{}", s.path.display());
        }
        assert_eq!(*notes.lock().unwrap(), ["début true", "début false", "début false", "fin 698000"]);
        assert_eq!(store.used(), done.iter().map(|s| s.size).sum::<u64>());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Sur événement : les secondes d'avant sont là, et l'enregistrement s'arrête un peu après.
    #[test]
    fn an_event_keeps_what_came_before() {
        let gate = Gate::default();
        gate.set(false, Duration::from_secs(5), Duration::from_millis(60));
        let (root, store, mut m, gate, notes) = setup("evenement", gate);
        let (t0, tr) = (noon(), tracks());
        let all = |s: &Store| s.between("cam-a", t0, t0 + chrono::Duration::hours(1));
        for n in 0..300 {
            m.push(image(n, t0, &tr)).unwrap();
        }
        assert!(all(&store).is_empty() && store.used() == 0, "rien ne s'écrit sans événement");
        gate.hold(true);
        for n in 300..400 {
            m.push(image(n, t0, &tr)).unwrap();
        }
        gate.hold(false);
        m.push(image(400, t0, &tr)).unwrap();
        std::thread::sleep(Duration::from_millis(90));
        m.push(image(401, t0, &tr)).unwrap();
        for n in 402..500 {
            m.push(image(n, t0, &tr)).unwrap();
        }
        let s = all(&store);
        assert_eq!(s.len(), 1);
        // Événement à 30 s : au moins 5 s avant, à partir d'une image clé.
        assert_eq!(((s[0].start - t0).num_milliseconds(), s[0].ms), (22_000, 18_200));
        assert_eq!(*notes.lock().unwrap(), ["début true", "fin 18200"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Images B, horloge de la caméra qui saute, changement de résolution.
    #[test]
    fn odd_streams_stay_readable() {
        let gate = Gate::default();
        gate.set(true, Duration::ZERO, Duration::ZERO);
        let (root, store, mut m, _, _) = setup("bizarre", gate);
        let (t0, tr) = (noon(), tracks());
        // Ordre d'arrivée I P B : affichées 0, 2, 1.
        for (i, shown) in [0, 2, 1, 4, 3, 6, 5].into_iter().enumerate() {
            m.push(Packet::Video { ticks: shown * 9000, key: i == 0, at: t0 + chrono::Duration::milliseconds(i as i64 * 100), data: vec![1; 50], tracks: tr.clone() }).unwrap();
        }
        let f = m.file.as_ref().unwrap();
        let mut at = 0i64;
        for (s, shown) in f.video.iter().zip([0, 2, 1, 4, 3, 6, 5]) {
            assert_eq!(at + s.offset as i64, shown * 9000);
            at += s.duration as i64;
        }
        // L'horloge repart de zéro : nouveau fichier, à l'image clé suivante.
        m.push(Packet::Video { ticks: 90_000_000, key: false, at: t0 + chrono::Duration::seconds(20), data: vec![1; 50], tracks: tr.clone() }).unwrap();
        assert!(m.file.is_none());
        m.push(Packet::Video { ticks: 90_009_000, key: true, at: t0 + chrono::Duration::seconds(21), data: vec![1; 50], tracks: tr }).unwrap();
        // Autre résolution : autre fichier.
        let other = Arc::new(Tracks { video: Track { entry: vec![], scale: VIDEO_SCALE, dims: (1920, 1080) }, audio: None });
        m.push(Packet::Video { ticks: 90_099_000, key: true, at: t0 + chrono::Duration::seconds(22), data: vec![1; 50], tracks: other }).unwrap();
        m.finish().unwrap();
        assert_eq!(store.between("cam-a", t0, t0 + chrono::Duration::hours(1)).len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Place réservée pleine sans rien d'ancien à effacer : l'erreur remonte, rien ne déborde.
    /// Une caméra qui n'envoie qu'une image clé, ou dont l'horloge est arrêtée, ne remplit pas la mémoire.
    #[test]
    fn memory_stays_bounded_without_key_frames() {
        let gate = Gate::default();
        gate.set(false, Duration::from_secs(30), Duration::from_millis(60));
        let (root, store, mut m, gate, _) = setup("memoire", gate);
        let (t0, tr) = (noon(), tracks());
        let big = |n: i64, key: bool, size: usize| Packet::Video { ticks: 5_000 + n * 900, key, at: t0 + chrono::Duration::milliseconds(n * 10), data: vec![1; size], tracks: tr.clone() };
        let total = |m: &Muxer| m.buffer.iter().map(Packet::size).sum::<usize>();
        for n in 0..100 {
            m.push(big(n, n == 0, 1 << 20)).unwrap();
            assert!(total(&m) <= BUFFER_MAX && total(&m) == m.kept, "{n}");
        }
        assert!(m.buffer.is_empty(), "sans nouvelle image clé, rien d'utilisable à garder");
        // Avec des images clés, seules les plus vieilles images partent.
        for n in 0..100 {
            m.push(big(n, n % 10 == 0, 1 << 20)).unwrap();
            assert!(total(&m) <= BUFFER_MAX && total(&m) == m.kept, "{n}");
        }
        assert!(m.buffer.len() > 50 && m.buffer[0].is_key(), "{}", m.buffer.len());
        // Du son seul, par petits paquets, compte aussi.
        let before = m.buffer.len();
        m.push(Packet::Audio { ticks: 0, len: 1024, data: Vec::new() }).unwrap();
        assert!(m.buffer.len() == before + 1 && total(&m) == m.kept);

        // Fichier ouvert : horloge arrêtée, puis son sans image.
        gate.set(true, Duration::ZERO, Duration::ZERO);
        for _ in 0..40 {
            m.push(big(100, true, 1 << 20)).unwrap();
            assert!(m.file.as_ref().unwrap().pending <= PENDING_MAX);
        }
        assert_eq!(m.kept, 0);
        m.finish().unwrap();
        drop(m);
        assert!(store.used() > 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_full_store_stops_the_recording() {
        let gate = Gate::default();
        gate.set(true, Duration::ZERO, Duration::ZERO);
        let (root, store, mut m, _, _) = setup("plein", gate);
        store.set_limit(20_000);
        let (t0, tr) = (noon(), tracks());
        // La place est petite : les fichiers aussi, et les plus anciens laissent la leur.
        for n in 0..3000 {
            m.push(image(n, t0, &tr)).unwrap();
            assert!(store.used() <= 20_000);
        }
        store.set_limit(100);
        let e = (3000..3100).find_map(|n| m.push(image(n, t0, &tr)).err()).expect("refusé");
        assert!(e.to_string().contains("place réservée pleine"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hevc_key_frames_are_recognised() {
        let nal = |kind: u8, len: usize| [&(len as u32).to_be_bytes()[..], &[kind << 1], &vec![0; len - 1][..]].concat();
        assert!(hevc_key(&nal(21, 40)), "CRA");
        assert!(hevc_key(&[nal(39, 12), nal(19, 40)].concat()), "SEI puis IDR");
        assert!(!hevc_key(&nal(1, 40)));
        assert!(!hevc_key(&[0, 0, 0, 200]) && !hevc_key(&[]));
    }

    #[test]
    fn damaged_images_never_stop_the_server() {
        crate::noise::damaged(&[&[0, 0, 0, 2, 0x40, 1, 0, 0, 0, 2, 0x2A, 1]], |m| {
            hevc_key(m);
        });
    }
}
