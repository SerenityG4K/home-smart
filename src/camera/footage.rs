//! Enregistrements des caméras gardés par HomeSmart : réglages, rangement des fichiers, et place
//! réservée. Quand elle est pleine, les plus anciens sont effacés pour laisser entrer les nouveaux.
//!
//! Un fichier par tranche de cinq minutes (ou par événement), rangé par caméra et par jour :
//! `<dossier>/<caméra>/2026-12-27/14-05-00.120+0100_300.040s.mp4`. Le nom porte l'heure locale, son
//! décalage (une heure se répète au passage à l'heure d'hiver) et la durée : l'index se relit sans
//! ouvrir les fichiers. Seuls les fichiers dont le nom suit exactement cette forme sont comptés et
//! effacés ; tout ce que l'utilisateur range à côté est ignoré.

use super::playback::{self, Clip, DayFootage};
use super::{mp4, Quality};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const GB: u64 = 1_000_000_000;
/// Place réservée : bornes, et valeur proposée au départ.
pub const LIMIT_GB: std::ops::RangeInclusive<u32> = 1..=100_000;
const DEFAULT_GB: u32 = 20;
/// Place toujours laissée libre sur le disque, même si la place réservée n'est pas atteinte.
pub const KEEP_FREE: u64 = 2 * GB;
/// Durée d'un fichier en continu.
pub const SEGMENT_SECS: f64 = 300.0;
/// Deux fichiers plus proches que cela se suivent : une seule séquence à l'écran.
const JOIN_MS: i64 = 2000;
/// Plus longue séquence présentée d'un seul tenant (secondes) : trois fichiers.
const CLIP_MAX: i64 = 16 * 60;
/// Un fichier ne dure jamais plus (recherche dans l'index).
const LONGEST_MS: i64 = 3_600_000;
/// La place libre du disque est relue au plus toutes les 10 s.
const FREE_EVERY: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum RecordMode {
    #[default]
    Off,
    /// Jour et nuit.
    Continuous,
    /// Seulement quand quelque chose bouge, ou quand l'IA signale quelque chose.
    Event,
}

impl RecordMode {
    pub const ALL: [RecordMode; 3] = [RecordMode::Off, RecordMode::Continuous, RecordMode::Event];

    pub fn label(self) -> &'static str {
        match self {
            RecordMode::Off => "arrêté",
            RecordMode::Continuous => "en continu",
            RecordMode::Event => "sur événement",
        }
    }
}

/// Enregistrement d'une caméra. Arrêté par défaut.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct RecordConfig {
    pub mode: RecordMode,
    pub quality: Quality,
    pub audio: bool,
    /// Sur événement : secondes gardées avant et après.
    pub before_s: u16,
    pub after_s: u16,
}

impl Default for RecordConfig {
    fn default() -> Self {
        RecordConfig { mode: RecordMode::Off, quality: Quality::Main, audio: true, before_s: 5, after_s: 15 }
    }
}

impl RecordConfig {
    pub fn is_default(&self) -> bool {
        *self == RecordConfig::default()
    }

    /// Valeurs ramenées dans leurs bornes (l'avant-événement est gardé en mémoire).
    pub fn bounded(mut self) -> Self {
        self.before_s = self.before_s.min(30);
        self.after_s = self.after_s.clamp(5, 300);
        self
    }
}

/// Réglages communs à toutes les caméras.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct RecordingSettings {
    /// Place réservée aux enregistrements, en Go.
    pub limit_gb: u32,
    /// Effacer aussi ce qui a plus de tant de jours.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_days: Option<u32>,
    /// Dossier choisi (`None` : `default_folder`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        RecordingSettings { limit_gb: DEFAULT_GB, max_days: None, folder: None }
    }
}

impl RecordingSettings {
    pub fn is_default(&self) -> bool {
        *self == RecordingSettings::default()
    }

    pub fn dir(&self) -> PathBuf {
        self.folder.clone().unwrap_or_else(default_folder)
    }
}

/// `HOMESMART_FOOTAGE`, sinon `Vidéos/HomeSmart/Caméras`.
pub fn default_folder() -> PathBuf {
    match std::env::var_os("HOMESMART_FOOTAGE").filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => playback::recordings_dir().join("Caméras"),
    }
}

/// Un fichier enregistré (ou en cours d'écriture).
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub path: PathBuf,
    pub start: DateTime<Utc>,
    pub ms: i64,
    pub size: u64,
}

impl Segment {
    pub fn end(&self) -> DateTime<Utc> {
        self.start + chrono::Duration::milliseconds(self.ms)
    }
}

/// Place prise par une caméra.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub bytes: u64,
    pub secs: i64,
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
    /// Octets écrits par jour, d'après les dernières 24 h (`None` : pas assez de recul).
    pub per_day: Option<f64>,
}

/// Dossier d'une caméra : son identifiant, s'il fait un nom de dossier sans danger ; sinon une forme
/// nettoyée, suivie d'une empreinte qui la garde unique.
pub fn folder_of(cam: &str) -> String {
    let safe = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    if !cam.is_empty() && cam.len() <= 80 && cam.chars().all(safe) {
        return cam.to_string();
    }
    let clean: String = cam.chars().take(40).map(|c| if safe(c) { c } else { '-' }).collect();
    let hash: String = Sha256::digest(cam.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("{clean}-{hash}")
}

const STAMP: &str = "%H-%M-%S%.3f%z";
const PART: &str = ".part.mp4";

fn final_name(start: DateTime<FixedOffset>, ms: i64) -> String {
    format!("{}_{}.{:03}s.mp4", start.format(STAMP), ms / 1000, ms % 1000)
}

fn part_name(start: DateTime<FixedOffset>) -> String {
    format!("{}{PART}", start.format(STAMP))
}

/// Début et durée d'après le nom (`None` : fichier en cours d'écriture). Un nom qui n'est pas
/// exactement de notre main ne donne rien.
fn parse_name(day: &str, name: &str) -> Option<(DateTime<FixedOffset>, Option<i64>)> {
    let (stamp, ms) = match name.strip_suffix(PART) {
        Some(stamp) => (stamp, None),
        None => {
            let (stamp, secs) = name.strip_suffix("s.mp4")?.split_once('_')?;
            let (s, frac) = secs.split_once('.')?;
            // Un fichier dure quelques minutes : au-delà d'un jour, le nom n'est pas de nous.
            let ms = s.parse::<i64>().ok()?.checked_mul(1000)?.checked_add(frac.parse().ok()?)?;
            (stamp, Some(Some(ms).filter(|ms| (0..=86_400_000).contains(ms))?))
        }
    };
    let start = DateTime::parse_from_str(&format!("{day} {stamp}"), &format!("%Y-%m-%d {STAMP}")).ok()?;
    let again = ms.map_or_else(|| part_name(start), |ms| final_name(start, ms));
    (again == name && start.format("%Y-%m-%d").to_string() == day).then_some((start, ms))
}

/// Ce fichier est-il un de nos enregistrements (et pas un export) ?
pub fn is_footage(path: &Path) -> bool {
    let name = |p: Option<&std::ffi::OsStr>| p.map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    parse_name(&name(path.parent().and_then(Path::file_name)), &name(path.file_name())).is_some()
}

/// Place libre et taille du disque qui porte ce dossier (ou son plus proche parent existant).
pub fn disk_space(dir: &Path) -> Result<(u64, u64)> {
    let at = dir.ancestors().find(|p| p.is_dir()).ok_or_else(|| anyhow!("dossier introuvable : {}", dir.display()))?;
    disk_space_at(at).with_context(|| format!("place libre de {}", at.display()))
}

#[cfg(windows)]
fn disk_space_at(dir: &Path) -> Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY : chaîne terminée par un zéro, et pointeurs vers des variables locales vivantes.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((free, total))
}

#[cfg(unix)]
fn disk_space_at(dir: &Path) -> Result<(u64, u64)> {
    let s = rustix::fs::statvfs(dir)?;
    Ok((s.f_bavail.saturating_mul(s.f_frsize), s.f_blocks.saturating_mul(s.f_frsize)))
}

/// Index : (début en millisecondes, dossier de la caméra), donc du plus ancien au plus récent.
type Key = (i64, String);

#[derive(Default)]
struct Inner {
    root: Option<PathBuf>,
    limit: u64,
    segments: BTreeMap<Key, Segment>,
    /// Fichiers en cours d'écriture, un par caméra.
    open: HashMap<String, Segment>,
    used: u64,
    free: Option<(Instant, u64)>,
    /// Effacés pour faire de la place depuis le dernier `take_purged` : (nombre, octets).
    purged: BTreeMap<String, (u32, u64)>,
    /// Fichiers terminés pendant une relecture : à renommer quand elle sera finie.
    late: Vec<Key>,
    /// Relectures et exports en cours.
    readers: usize,
}

/// Relecture en cours : les fichiers terminés pendant ce temps gardent leur nom provisoire.
pub struct Hold(Arc<Store>);

impl Drop for Hold {
    fn drop(&mut self) {
        let mut g = self.0.inner.lock().unwrap();
        g.readers = g.readers.saturating_sub(1);
        g.rename_late();
    }
}

/// Les enregistrements sur le disque, partagés par toutes les caméras.
#[derive(Default)]
pub struct Store {
    inner: Mutex<Inner>,
}

impl Store {
    /// Prend ce dossier : relit l'index et répare les fichiers interrompus. Bloquant. `create` : le
    /// créer s'il manque ; sinon c'est une erreur (disque débranché : ne pas remplir celui du système).
    pub fn open(&self, root: &Path, limit: u64, create: bool) -> Result<()> {
        if create {
            private_dir(root)?;
        } else if !root.is_dir() {
            bail!("dossier introuvable : {} (disque débranché ?)", root.display());
        }
        let mut fresh = Inner { root: Some(root.to_path_buf()), limit, ..Inner::default() };
        for cam in subfolders(root) {
            let folder = root.join(&cam);
            for day in subfolders(&folder) {
                for entry in std::fs::read_dir(folder.join(&day)).into_iter().flatten().flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let Some((start, ms)) = parse_name(&day, &name) else { continue };
                    // Un lien vers ailleurs n'est pas un enregistrement.
                    let Some(meta) = entry.metadata().ok().filter(|m| m.is_file()) else { continue };
                    let found = Segment { path: entry.path(), start: start.with_timezone(&Utc), ms: ms.unwrap_or(0), size: meta.len() };
                    let seg = match ms {
                        Some(_) => Some(found),
                        None => repair(found, start),
                    };
                    if let Some(s) = seg {
                        fresh.used += s.size;
                        fresh.segments.insert((s.start.timestamp_millis(), cam.clone()), s);
                    }
                }
            }
        }
        let mut g = self.inner.lock().unwrap();
        fresh.readers = g.readers;
        *g = fresh;
        Ok(())
    }

    pub fn hold(self: &Arc<Self>) -> Hold {
        self.inner.lock().unwrap().readers += 1;
        Hold(self.clone())
    }

    /// Dossier inaccessible : plus rien ne s'enregistre ni ne se relit.
    pub fn close_all(&self) {
        let mut g = self.inner.lock().unwrap();
        *g = Inner { readers: g.readers, ..Inner::default() };
    }

    pub fn is_open(&self) -> bool {
        self.inner.lock().unwrap().root.is_some()
    }

    pub fn used(&self) -> u64 {
        self.inner.lock().unwrap().used
    }

    /// Nouvelle place réservée : efface tout de suite ce qui dépasse.
    pub fn set_limit(&self, limit: u64) {
        let mut g = self.inner.lock().unwrap();
        g.limit = limit;
        while g.used > g.limit && g.drop_oldest().is_some() {}
    }

    /// Taille à partir de laquelle un fichier est coupé : une petite place réservée garde ainsi de quoi
    /// effacer sans toucher au fichier en cours.
    pub fn segment_max(&self) -> u64 {
        self.inner.lock().unwrap().limit / 20
    }

    /// Commence un fichier pour cette caméra.
    pub fn create(&self, cam: &str, at: DateTime<Utc>) -> Result<std::fs::File> {
        let mut g = self.inner.lock().unwrap();
        let root = g.root.clone().ok_or_else(|| anyhow!("dossier des enregistrements indisponible"))?;
        if !root.is_dir() {
            bail!("dossier introuvable : {} (disque débranché ?)", root.display());
        }
        let local = at.with_timezone(&Local).fixed_offset();
        let cam = folder_of(cam);
        let dir = root.join(&cam).join(local.format("%Y-%m-%d").to_string());
        private_dir(&dir)?;
        let path = dir.join(part_name(local));
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).with_context(|| format!("création de {}", path.display()))?;
        g.open.insert(cam, Segment { path, start: at, ms: 0, size: 0 });
        Ok(file)
    }

    /// Fait la place de `n` octets, et les compte. Efface les plus anciens enregistrements si la place
    /// réservée est atteinte ; si c'est le disque qui se remplit, n'efface que l'équivalent de ce qui
    /// s'écrit (un autre programme qui remplit le disque ne fait pas disparaître tout l'historique).
    pub fn reserve(&self, cam: &str, n: u64) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let mut freed = 0;
        loop {
            let over = g.used + n > g.limit;
            let tight = g.free_left()? < KEEP_FREE + n && freed < n;
            if !over && !tight {
                break;
            }
            match g.drop_oldest() {
                Some(size) => freed += size,
                None if over => bail!("place réservée pleine, et rien d'ancien à effacer"),
                None => bail!("disque presque plein (moins de {} Go libres)", KEEP_FREE / GB),
            }
        }
        g.used += n;
        if let Some((_, f)) = g.free.as_mut() {
            *f = f.saturating_sub(n);
        }
        if let Some(o) = g.open.get_mut(&folder_of(cam)) {
            o.size += n;
        }
        Ok(())
    }

    /// Le fichier en cours dure maintenant `ms` : il est déjà relisible jusque-là.
    pub fn progress(&self, cam: &str, ms: i64) {
        if let Some(o) = self.inner.lock().unwrap().open.get_mut(&folder_of(cam)) {
            o.ms = ms;
        }
    }

    /// Termine le fichier en cours. `None` : il ne contenait aucune image, il est supprimé.
    pub fn finish(&self, cam: &str) -> Option<Segment> {
        let cam = folder_of(cam);
        let mut g = self.inner.lock().unwrap();
        let mut s = g.open.remove(&cam)?;
        if s.ms <= 0 {
            g.used = g.used.saturating_sub(s.size);
            let _ = std::fs::remove_file(&s.path);
            return None;
        }
        let key = (s.start.timestamp_millis(), cam);
        if g.readers > 0 || !settle(&mut s) {
            g.late.push(key.clone());
        }
        g.segments.insert(key, s.clone());
        Some(s)
    }

    /// Ménage régulier : fichiers à renommer, enregistrements trop vieux. Bloquant.
    pub fn tidy(&self, max_days: Option<u32>) {
        let mut g = self.inner.lock().unwrap();
        g.rename_late();
        let Some(oldest) = max_days.map(|d| Utc::now() - chrono::Duration::days(d as i64)) else { return };
        let old: Vec<Key> = g.segments.iter().take_while(|(_, s)| s.start < oldest).filter(|(_, s)| s.end() < oldest).map(|(k, _)| k.clone()).collect();
        for key in old {
            g.drop_one(&key);
        }
    }

    /// Ce qui a été effacé depuis le dernier appel, par dossier de caméra : (nombre, octets).
    pub fn take_purged(&self) -> BTreeMap<String, (u32, u64)> {
        std::mem::take(&mut self.inner.lock().unwrap().purged)
    }

    /// Efface les enregistrements d'un dossier de caméra commencés dans la période : (nombre, octets).
    /// Le fichier en cours d'écriture reste.
    pub fn delete(&self, folder: &str, a: DateTime<Utc>, b: DateTime<Utc>) -> (u32, u64) {
        if b <= a {
            return (0, 0);
        }
        let mut g = self.inner.lock().unwrap();
        let keys: Vec<Key> = g.segments.range((a.timestamp_millis(), String::new())..(b.timestamp_millis(), String::new())).filter(|((_, c), _)| c == folder).map(|(k, _)| k.clone()).collect();
        let mut out = (0, 0);
        for key in keys {
            if let Some(size) = g.remove(&key) {
                out = (out.0 + 1, out.1 + size);
            }
        }
        out
    }

    /// Fichiers d'une caméra qui touchent la période, dans l'ordre. Période à l'envers : aucun
    /// (`range` arrêterait le programme).
    pub fn between(&self, cam: &str, a: DateTime<Utc>, b: DateTime<Utc>) -> Vec<Segment> {
        if b <= a {
            return Vec::new();
        }
        let cam = folder_of(cam);
        let g = self.inner.lock().unwrap();
        let (from, to) = (a.timestamp_millis() - LONGEST_MS, b.timestamp_millis());
        let mut out: Vec<Segment> = g.segments.range((from, String::new())..(to, String::new())).filter(|((_, c), s)| *c == cam && s.end() > a).map(|(_, s)| s.clone()).collect();
        out.extend(g.open.get(&cam).filter(|o| o.ms > 0 && o.start < b && o.end() > a).cloned());
        out
    }

    /// Enregistrements d'une journée (heure locale), comme ceux d'une carte SD. En continu, un quart
    /// d'heure environ par séquence : de quoi s'y retrouver et exporter un passage.
    pub fn day(&self, cam: &str, date: NaiveDate) -> DayFootage {
        let mut clips: Vec<Clip> = Vec::new();
        if let Some((a, b)) = playback::day_window(date) {
            for s in self.between(cam, a, b) {
                let c = Clip { start: s.start.max(a), end: s.end().min(b) };
                match clips.last_mut() {
                    Some(last) if (c.start - last.end).num_milliseconds() <= JOIN_MS && (c.end - last.start).num_seconds() <= CLIP_MAX => last.end = last.end.max(c.end),
                    _ => clips.push(c),
                }
            }
        }
        // Rien à analyser, contrairement à une carte SD : une heure sans fichier est une heure sans vidéo.
        let known: Vec<playback::HourFootage> = (0..24)
            .map(|hour| {
                let future = playback::day_window(date).is_some_and(|(a, _)| a + chrono::Duration::hours(hour as i64) > Utc::now());
                playback::HourFootage { hour, future, answered: !future, ..Default::default() }
            })
            .collect();
        DayFootage { date, hours: playback::hours_from_clips(date, &clips, &known), clips, progress: 1.0, complete: true, failed: 0, scanned_at: Some(Utc::now()) }
    }

    /// Place prise par chaque dossier de caméra.
    pub fn usage(&self) -> BTreeMap<String, Usage> {
        let g = self.inner.lock().unwrap();
        let day_ago = Utc::now() - chrono::Duration::hours(24);
        let mut out: BTreeMap<String, (Usage, f64)> = BTreeMap::new();
        for (cam, s) in g.segments.iter().map(|((_, c), s)| (c, s)).chain(&g.open) {
            let (u, recent) = out.entry(cam.clone()).or_insert_with(|| (Usage { bytes: 0, secs: 0, first: s.start, last: s.end(), per_day: None }, 0.0));
            u.bytes += s.size;
            u.secs += s.ms / 1000;
            (u.first, u.last) = (u.first.min(s.start), u.last.max(s.end()));
            if s.start >= day_ago {
                *recent += s.size as f64;
            }
        }
        out.into_iter()
            .map(|(cam, (mut u, recent))| {
                let span = (Utc::now() - u.first.max(day_ago)).num_seconds() as f64;
                u.per_day = (span >= 600.0 && recent > 0.0).then(|| recent * 86_400.0 / span);
                (cam, u)
            })
            .collect()
    }
}

impl Inner {
    fn rename_late(&mut self) {
        if self.readers > 0 {
            return;
        }
        for key in std::mem::take(&mut self.late) {
            if self.segments.get_mut(&key).is_some_and(|s| !settle(s)) {
                self.late.push(key);
            }
        }
    }

    fn free_left(&mut self) -> Result<u64> {
        if let Some((_, f)) = self.free.filter(|(t, _)| t.elapsed() < FREE_EVERY) {
            return Ok(f);
        }
        let root = self.root.as_deref().ok_or_else(|| anyhow!("dossier des enregistrements indisponible"))?;
        let (free, _) = disk_space(root)?;
        self.free = Some((Instant::now(), free));
        Ok(free)
    }

    /// Efface le plus ancien enregistrement effaçable, et rend sa taille.
    fn drop_oldest(&mut self) -> Option<u64> {
        // Un fichier en cours de relecture peut refuser de partir (Windows) : on prend le suivant.
        let keys: Vec<Key> = self.segments.keys().take(8).cloned().collect();
        keys.iter().find_map(|k| self.drop_one(k))
    }

    fn drop_one(&mut self, key: &Key) -> Option<u64> {
        let size = self.remove(key)?;
        let p = self.purged.entry(key.1.clone()).or_default();
        *p = (p.0 + 1, p.1 + size);
        Some(size)
    }

    fn remove(&mut self, key: &Key) -> Option<u64> {
        let s = self.segments.get(key)?;
        match std::fs::remove_file(&s.path) {
            Ok(()) => {}
            // Déjà effacé à la main.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::debug!("{} gardé : {e}", s.path.display());
                return None;
            }
        }
        // Jour et caméra vides : leurs dossiers partent aussi (jamais un dossier qui contient encore
        // quelque chose).
        if let Some(day) = s.path.parent() {
            if std::fs::remove_dir(day).is_ok() {
                let _ = day.parent().map(std::fs::remove_dir);
            }
        }
        let size = s.size;
        self.segments.remove(key);
        self.used = self.used.saturating_sub(size);
        if let Some((_, f)) = self.free.as_mut() {
            *f += size;
        }
        Some(size)
    }
}

/// Donne son nom définitif à un fichier terminé. `false` : il est encore tenu ouvert.
fn settle(s: &mut Segment) -> bool {
    let to = s.path.with_file_name(final_name(s.start.with_timezone(&Local).fixed_offset(), s.ms));
    if to == s.path {
        return true;
    }
    let ok = std::fs::rename(&s.path, &to).is_ok();
    if ok {
        s.path = to;
    }
    ok
}

/// Fichier interrompu (coupure de courant, arrêt brutal) : garde ce qui est complet.
fn repair(mut s: Segment, start: DateTime<FixedOffset>) -> Option<Segment> {
    let (good, secs) = mp4::scan(&s.path).unwrap_or((0, 0.0));
    if good == 0 || secs <= 0.0 {
        let _ = std::fs::remove_file(&s.path);
        return None;
    }
    if good < s.size {
        std::fs::OpenOptions::new().write(true).open(&s.path).and_then(|f| f.set_len(good)).ok()?;
    }
    (s.size, s.ms) = (good, (secs * 1000.0).round() as i64);
    let to = s.path.with_file_name(final_name(start, s.ms));
    std::fs::rename(&s.path, &to).ok()?;
    s.path = to;
    Some(s)
}

/// Sous-dossiers d'un dossier (les liens ne sont pas suivis).
fn subfolders(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    out.sort();
    out
}

/// Crée le dossier, lisible par ce seul compte (sous Windows, il hérite des droits de son parent).
fn private_dir(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir).with_context(|| format!("création de {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("homesmart-footage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Un fichier de `size` octets et `secs` secondes, commencé à `start`.
    fn put(st: &Store, cam: &str, start: DateTime<Utc>, secs: i64, size: u64) -> Result<Segment> {
        use std::io::Write;
        let mut f = st.create(cam, start)?;
        let r = st.reserve(cam, size);
        if r.is_ok() {
            f.write_all(&vec![0; size as usize])?;
            st.progress(cam, secs * 1000);
        }
        drop(f);
        let s = st.finish(cam);
        r.map(|_| s.unwrap())
    }

    #[test]
    fn names_are_exact_and_foreign_files_are_ignored() {
        let at = DateTime::parse_from_rfc3339("2026-10-25T02:30:05.120+02:00").unwrap();
        let name = final_name(at, 300_040);
        assert_eq!(name, "02-30-05.120+0200_300.040s.mp4");
        assert_eq!(parse_name("2026-10-25", &name), Some((at, Some(300_040))));
        assert_eq!(parse_name("2026-10-25", &part_name(at)), Some((at, None)));
        // La même heure, revenue une seconde fois au passage à l'heure d'hiver, est un autre instant.
        let again = parse_name("2026-10-25", "02-30-05.120+0100_300.040s.mp4").unwrap().0;
        assert_eq!((again - at).num_hours(), 1);
        for bad in ["vacances.mp4", "02-30-05.120+0200.mp4", "2-30-05.120+0200_300.040s.mp4", "02-30-05.120+0200_300.04s.mp4", "02-30-05.120+0200_300.040s.mp4.bak", "02-30-05.120+0200_-1.040s.mp4", "02-30-05.120+0200_9000000000000.000s.mp4"] {
            assert_eq!(parse_name("2026-10-25", bad), None, "{bad}");
        }
        assert_eq!(parse_name("Vacances", &name), None);
    }

    #[test]
    fn a_camera_id_never_leaves_the_folder() {
        assert_eq!(folder_of("cam-192-168-1-164"), "cam-192-168-1-164");
        for id in ["../../etc", "..", "", "C:\\Windows", "Cam", "a/b", "cam-é"] {
            let f = folder_of(id);
            assert!(f.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && f.len() > 12, "{id} → {f}");
        }
        assert_ne!(folder_of("a/b"), folder_of("a.b"));
    }

    /// La place réservée n'est jamais dépassée : les plus anciens partent, toutes caméras confondues,
    /// et ce que l'utilisateur a rangé là reste.
    #[test]
    fn the_oldest_go_first_and_the_limit_holds() {
        let root = temp("quota");
        let st = Store::default();
        st.open(&root, 10_000, true).unwrap();
        let t0 = Utc::now() - chrono::Duration::hours(5);
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        let first = put(&st, "cam-a", at(0), 60, 4000).unwrap();
        put(&st, "cam-b", at(1), 60, 3000).unwrap();
        let mine = first.path.with_file_name("mes notes.txt");
        std::fs::write(&mine, "à garder").unwrap();
        assert_eq!(st.used(), 7000);

        put(&st, "cam-b", at(2), 60, 5000).unwrap();
        assert_eq!(st.used(), 8000);
        assert!(!first.path.exists() && mine.exists());
        assert_eq!(st.take_purged(), BTreeMap::from([("cam-a".to_string(), (1, 4000))]));
        assert!(st.take_purged().is_empty());

        // Plus grand que toute la place réservée : refusé, et rien n'est écrit.
        let e = put(&st, "cam-a", at(3), 60, 20_000).unwrap_err();
        assert!(e.to_string().contains("place réservée pleine"), "{e}");
        assert_eq!(st.used(), 0);

        // Place réduite : on efface tout de suite ce qui dépasse.
        for m in 10..14 {
            put(&st, "cam-a", at(m), 60, 2000).unwrap();
        }
        st.set_limit(5000);
        assert_eq!((st.used(), st.usage()["cam-a"].secs), (4000, 120));

        // Période vide, à l'envers, ou aux limites du calendrier.
        for (a, b) in [(at(20), at(0)), (at(5), at(5)), (DateTime::<Utc>::MAX_UTC, DateTime::<Utc>::MIN_UTC)] {
            assert!(st.between("cam-a", a, b).is_empty());
            assert_eq!(st.delete("cam-a", a, b), (0, 0));
        }
        assert_eq!(st.between("cam-a", DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_index_is_read_back_and_cut_files_are_repaired() {
        let root = temp("index");
        let st = Store::default();
        st.open(&root, GB, true).unwrap();
        let noon = Local.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap().with_timezone(&Utc);
        let at = |s: i64| noon + chrono::Duration::seconds(s);
        // Deux fichiers qui se suivent, puis un trou, puis un autre.
        put(&st, "cam-a", at(0), 300, 500).unwrap();
        put(&st, "cam-a", at(301), 300, 500).unwrap();
        put(&st, "cam-a", at(1200), 30, 500).unwrap();
        put(&st, "cam-b", at(0), 300, 500).unwrap();
        // Un enregistrement coupé net : un morceau entier, puis un bout du suivant.
        let day = root.join("cam-a").join("2026-12-20");
        let track = mp4::Track { entry: vec![0, 0, 0, 8, b'a', b'v', b'c', b'1'], scale: mp4::VIDEO_SCALE, dims: (640, 360) };
        let samples = [mp4::Sample { duration: 180_000, offset: 0, key: true, data: vec![1; 700] }];
        let mut file = mp4::header(&track, None, at(3600));
        file.extend(mp4::fragment(1, mp4::Run { base: 0, samples: &samples }, None));
        let whole = file.len() as u64;
        file.extend(&mp4::fragment(2, mp4::Run { base: 180_000, samples: &samples }, None)[..300]);
        std::fs::write(day.join(part_name(at(3600).with_timezone(&Local).fixed_offset())), &file).unwrap();
        // Un autre, coupé avant la première image.
        let empty = day.join(part_name(at(4000).with_timezone(&Local).fixed_offset()));
        std::fs::write(&empty, &file[..200]).unwrap();

        let st = Store::default();
        st.open(&root, GB, true).unwrap();
        assert_eq!(st.used(), 2000 + whole);
        assert!(!empty.exists());
        let date = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let d = st.day("cam-a", date);
        let spans: Vec<(i64, i64)> = d.clips.iter().map(|c| ((c.start - noon).num_seconds(), (c.end - noon).num_seconds())).collect();
        assert_eq!(spans, [(0, 601), (1200, 1230), (3600, 3602)]);
        assert!(d.complete && d.hours[12].minutes > 10.0 && d.hours[11].minutes == 0.0);
        assert!(d.hours.iter().all(|h| h.answered), "rien à analyser");
        assert_eq!(st.between("cam-a", at(310), at(1210)).len(), 2);
        assert!(st.day("cam-c", date).clips.is_empty());

        // Une journée effacée à la demande : l'autre caméra garde la sienne.
        let (a, b) = playback::day_window(date).unwrap();
        assert_eq!(st.delete("cam-a", a, b), (4, 1500 + whole));
        assert!(!root.join("cam-a").exists() && root.join("cam-b").exists());
        assert_eq!(st.used(), 500);

        // Plus vieux que la durée choisie.
        st.tidy(Some(100_000));
        assert_eq!(st.used(), 500);
        st.tidy(Some(1));
        assert_eq!(st.used(), if Utc::now() - noon > chrono::Duration::days(1) { 0 } else { 500 });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn free_space_is_known() {
        let (free, total) = disk_space(&std::env::temp_dir().join("n'existe").join("pas")).unwrap();
        assert!(free > 0 && total >= free);
    }
}
