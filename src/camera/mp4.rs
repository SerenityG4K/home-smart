//! Écriture de fichiers `.mp4` fragmentés (ISO/IEC 14496-12), en Rust pur : la vidéo et le son de la
//! caméra y sont copiés tels quels, sans rien décoder ni ré-encoder.
//!
//! Un fichier fragmenté est une suite de petits morceaux complets : après une coupure de courant, tout
//! ce qui a été écrit reste lisible, sauf le morceau en cours (une seconde environ). `scan` retrouve la
//! partie saine d'un fichier interrompu.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Horloge de la piste vidéo : celle du RTP pour H.264 et H.265.
pub const VIDEO_SCALE: u32 = 90_000;
const VIDEO: u32 = 1;
const AUDIO: u32 = 2;
/// Secondes entre 1904 (origine des dates du format) et 1970.
const EPOCH_1904: i64 = 2_082_844_800;

/// Piste : sa description (`avc1`, `hvc1`, `mp4a`, `alaw`…), son horloge et, pour l'image, sa taille.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub entry: Vec<u8>,
    pub scale: u32,
    pub dims: (u16, u16),
}

/// Une image, ou un paquet de son.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub duration: u32,
    /// Décalage entre l'ordre de décodage et l'affichage (images B ; 0 presque toujours).
    pub offset: i32,
    pub key: bool,
    pub data: Vec<u8>,
}

/// Les échantillons d'une piste dans un morceau ; `base` : instant du premier, sur l'horloge de la piste.
pub struct Run<'a> {
    pub base: u64,
    pub samples: &'a [Sample],
}

fn boxed(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let at = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(kind);
    body(out);
    let len = (out.len() - at) as u32;
    out[at..at + 4].copy_from_slice(&len.to_be_bytes());
}

/// Boîte « complète » : version et drapeaux d'abord.
fn full(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Vec<u8>)) {
    boxed(out, kind, |o| {
        u32s(o, &[(version as u32) << 24 | flags]);
        body(o);
    });
}

fn u32s(out: &mut Vec<u8>, v: &[u32]) {
    v.iter().for_each(|x| out.extend_from_slice(&x.to_be_bytes()));
}

fn u16s(out: &mut Vec<u8>, v: &[u16]) {
    v.iter().for_each(|x| out.extend_from_slice(&x.to_be_bytes()));
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// Description d'une piste son que `retina` ne sait pas ranger en `.mp4` : G.711 et PCM 16 bits.
pub fn sound_entry(encoding: &str, rate: u32, channels: u16) -> Option<Vec<u8>> {
    let kind: &[u8; 4] = match encoding.to_ascii_lowercase().as_str() {
        "pcma" => b"alaw",
        "pcmu" => b"ulaw",
        // PCM 16 bits, octet de poids fort d'abord : tel qu'il arrive en RTP.
        "l16" => b"twos",
        _ => return None,
    };
    let mut out = Vec::new();
    boxed(&mut out, kind, |o| {
        u16s(o, &[0, 0, 0, 1, 0, 0, 0, 0, channels, 16, 0, 0]);
        u32s(o, &[rate.min(u16::MAX as u32) << 16]);
    });
    Some(out)
}

/// Début du fichier : type, puis description des pistes. `at` : date de la première image.
pub fn header(video: &Track, audio: Option<&Track>, at: DateTime<Utc>) -> Vec<u8> {
    let created = (at.timestamp() + EPOCH_1904).clamp(0, u32::MAX as i64) as u32;
    let mut out = Vec::with_capacity(1024);
    boxed(&mut out, b"ftyp", |o| {
        o.extend_from_slice(b"isom");
        u32s(o, &[0x200]);
        for brand in [b"isom", b"iso5", b"iso6", b"mp41"] {
            o.extend_from_slice(brand);
        }
    });
    boxed(&mut out, b"moov", |o| {
        full(o, b"mvhd", 0, 0, |o| {
            u32s(o, &[created, created, 1000, 0, 0x0001_0000]);
            u16s(o, &[0x0100, 0]);
            u32s(o, &[0, 0]);
            u32s(o, &MATRIX);
            u32s(o, &[0; 6]);
            u32s(o, &[AUDIO + 1]);
        });
        trak(o, VIDEO, video, created);
        if let Some(a) = audio {
            trak(o, AUDIO, a, created);
        }
        boxed(o, b"mvex", |o| {
            for id in [Some(VIDEO), audio.map(|_| AUDIO)].into_iter().flatten() {
                full(o, b"trex", 0, 0, |o| u32s(o, &[id, 1, 0, 0, 0]));
            }
        });
    });
    out
}

fn trak(out: &mut Vec<u8>, id: u32, t: &Track, created: u32) {
    let video = id == VIDEO;
    boxed(out, b"trak", |o| {
        full(o, b"tkhd", 0, 3, |o| {
            u32s(o, &[created, created, id, 0, 0, 0, 0]);
            u16s(o, &[0, 0, if video { 0 } else { 0x0100 }, 0]);
            u32s(o, &MATRIX);
            u32s(o, &[(t.dims.0 as u32) << 16, (t.dims.1 as u32) << 16]);
        });
        boxed(o, b"mdia", |o| {
            // « und » : langue non précisée.
            full(o, b"mdhd", 0, 0, |o| {
                u32s(o, &[created, created, t.scale, 0]);
                u16s(o, &[0x55c4, 0]);
            });
            full(o, b"hdlr", 0, 0, |o| {
                u32s(o, &[0]);
                o.extend_from_slice(if video { b"vide" } else { b"soun" });
                u32s(o, &[0, 0, 0]);
                o.extend_from_slice(b"HomeSmart\0");
            });
            boxed(o, b"minf", |o| {
                if video {
                    full(o, b"vmhd", 0, 1, |o| u16s(o, &[0; 4]));
                } else {
                    full(o, b"smhd", 0, 0, |o| u16s(o, &[0; 2]));
                }
                boxed(o, b"dinf", |o| {
                    full(o, b"dref", 0, 0, |o| {
                        u32s(o, &[1]);
                        full(o, b"url ", 0, 1, |_| {});
                    });
                });
                // Tables vides : les échantillons sont décrits morceau par morceau.
                boxed(o, b"stbl", |o| {
                    full(o, b"stsd", 0, 0, |o| {
                        u32s(o, &[1]);
                        o.extend_from_slice(&t.entry);
                    });
                    full(o, b"stts", 0, 0, |o| u32s(o, &[0]));
                    full(o, b"stsc", 0, 0, |o| u32s(o, &[0]));
                    full(o, b"stsz", 0, 0, |o| u32s(o, &[0, 0]));
                    full(o, b"stco", 0, 0, |o| u32s(o, &[0]));
                });
            });
        });
    });
}

/// Un morceau : ses échantillons d'image, puis de son.
pub fn fragment(seq: u32, video: Run, audio: Option<Run>) -> Vec<u8> {
    let runs: Vec<(u32, Run)> = [(VIDEO, Some(video)), (AUDIO, audio)].into_iter().filter_map(|(id, r)| r.filter(|r| !r.samples.is_empty()).map(|r| (id, r))).collect();
    let bytes: usize = runs.iter().flat_map(|(_, r)| r.samples).map(|s| s.data.len()).sum();
    let mut out = Vec::with_capacity(bytes + 256 + runs.iter().map(|(_, r)| r.samples.len() * 16).sum::<usize>());
    let mut patches = Vec::new();
    boxed(&mut out, b"moof", |o| {
        full(o, b"mfhd", 0, 0, |o| u32s(o, &[seq]));
        for (id, r) in &runs {
            boxed(o, b"traf", |o| {
                // Positions comptées depuis le début du morceau.
                full(o, b"tfhd", 0, 0x02_0000, |o| u32s(o, &[*id]));
                full(o, b"tfdt", 1, 0, |o| o.extend_from_slice(&r.base.to_be_bytes()));
                full(o, b"trun", 1, 0xf01, |o| {
                    u32s(o, &[r.samples.len() as u32]);
                    patches.push(o.len());
                    u32s(o, &[0]);
                    for s in r.samples {
                        u32s(o, &[s.duration, s.data.len() as u32, if s.key { 0x0200_0000 } else { 0x0101_0000 }, s.offset as u32]);
                    }
                });
            });
        }
    });
    let mut at = out.len() + 8;
    for (p, (_, r)) in patches.into_iter().zip(&runs) {
        out[p..p + 4].copy_from_slice(&(at as u32).to_be_bytes());
        at += r.samples.iter().map(|s| s.data.len()).sum::<usize>();
    }
    boxed(&mut out, b"mdat", |o| runs.iter().flat_map(|(_, r)| r.samples).for_each(|s| o.extend_from_slice(&s.data)));
    out
}

/// Partie saine d'un fichier écrit par `header` et `fragment` : (octets à garder, durée de l'image en
/// secondes). Durée nulle : aucun morceau complet.
pub fn scan(path: &Path) -> Result<(u64, f64)> {
    let mut f = std::fs::File::open(path).with_context(|| format!("ouverture de {}", path.display()))?;
    let len = f.metadata()?.len();
    let (mut at, mut good, mut end, mut pending) = (0u64, 0u64, 0u64, None);
    let mut head = [0u8; 8];
    while at + 8 <= len {
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut head)?;
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        // Fin d'un disque coupé net : des zéros à la place de la suite.
        if size < 8 || at + size > len {
            break;
        }
        match &head[4..8] {
            b"moof" => {
                // Description seule : quelques Ko, jamais la vidéo.
                if size > 4 << 20 {
                    bail!("morceau illisible");
                }
                let mut b = vec![0u8; size as usize - 8];
                f.read_exact(&mut b)?;
                pending = video_end(&b);
            }
            b"mdat" => {
                if let Some(e) = pending.take() {
                    (good, end) = (at + size, e);
                }
            }
            _ => {}
        }
        at += size;
    }
    Ok((good, end as f64 / VIDEO_SCALE as f64))
}

/// Instant de fin de la piste vidéo décrit par un `moof` (sans son en-tête).
fn video_end(moof: &[u8]) -> Option<u64> {
    let word = |b: &[u8], i: usize| b.get(i..i + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    for (kind, traf) in boxes(moof) {
        if kind != *b"traf" {
            continue;
        }
        let (mut id, mut base, mut span) = (0, 0u64, 0u64);
        for (kind, b) in boxes(traf) {
            match &kind {
                b"tfhd" => id = word(b, 4)?,
                b"tfdt" => base = (word(b, 4)? as u64) << 32 | word(b, 8)? as u64,
                b"trun" => span = (0..word(b, 4)? as usize).map_while(|i| word(b, 12 + i * 16)).map(u64::from).sum(),
                _ => {}
            }
        }
        if id == VIDEO {
            return Some(base + span);
        }
    }
    None
}

fn boxes(mut b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
        let kind = b.get(4..8)?.try_into().ok()?;
        let body = b.get(8..size)?;
        b = &b[size..];
        Some((kind, body))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        let mut entry = Vec::new();
        boxed(&mut entry, b"avc1", |o| o.extend_from_slice(&[0; 78]));
        Track { entry, scale: VIDEO_SCALE, dims: (640, 360) }
    }

    fn sample(key: bool, n: usize) -> Sample {
        Sample { duration: 9000, offset: 0, key, data: vec![7; n] }
    }

    #[test]
    fn a_cut_file_keeps_its_whole_fragments() {
        let path = std::env::temp_dir().join(format!("homesmart-mp4-{}.mp4", std::process::id()));
        let audio = Track { entry: sound_entry("PCMA", 8000, 1).unwrap(), scale: 8000, dims: (0, 0) };
        let mut file = header(&track(), Some(&audio), Utc::now());
        let head = file.len() as u64;
        std::fs::write(&path, &file).unwrap();
        assert_eq!(scan(&path).unwrap(), (0, 0.0), "un en-tête seul ne contient pas d'image");

        let (v, a) = ([sample(true, 900), sample(false, 100)], [Sample { duration: 320, offset: 0, key: true, data: vec![1; 320] }]);
        file.extend(fragment(1, Run { base: 0, samples: &v }, Some(Run { base: 0, samples: &a })));
        let one = file.len() as u64;
        file.extend(fragment(2, Run { base: 18_000, samples: &v }, None));
        let two = file.len() as u64;
        std::fs::write(&path, &file).unwrap();
        assert_eq!(scan(&path).unwrap(), (two, 0.4));

        // Coupure au milieu du second morceau : le premier reste.
        for cut in [two - 1, one + 60, one + 3] {
            std::fs::write(&path, &file[..cut as usize]).unwrap();
            assert_eq!(scan(&path).unwrap(), (one, 0.2), "coupé à {cut}");
        }
        // Fin remplie de zéros (disque coupé net).
        let mut zeros = file[..one as usize].to_vec();
        zeros.extend([0; 5000]);
        std::fs::write(&path, &zeros).unwrap();
        assert_eq!(scan(&path).unwrap(), (one, 0.2));
        assert!(head > 500 && one > head);
        let _ = std::fs::remove_file(&path);
    }

    /// Les positions des échantillons mènent bien à leurs octets.
    #[test]
    fn offsets_point_to_the_data() {
        let v = [sample(true, 50)];
        let a = [Sample { duration: 160, offset: 0, key: true, data: vec![9; 160] }];
        let f = fragment(3, Run { base: 90, samples: &v }, Some(Run { base: 8, samples: &a }));
        let moof = u32::from_be_bytes(f[..4].try_into().unwrap()) as usize;
        let offsets: Vec<usize> = boxes(&f[8..moof])
            .filter(|(k, _)| k == b"traf")
            .flat_map(|(_, t)| boxes(t).filter(|(k, _)| k == b"trun").map(|(_, b)| u32::from_be_bytes(b[8..12].try_into().unwrap()) as usize).collect::<Vec<_>>())
            .collect();
        assert_eq!(offsets, [moof + 8, moof + 58]);
        assert_eq!((f[offsets[0]], f[offsets[1]], f.len()), (7, 9, moof + 8 + 210));
        assert_eq!(video_end(&f[8..moof]), Some(9090));
    }

    #[test]
    fn damaged_files_never_stop_the_server() {
        let mut traf = Vec::new();
        boxed(&mut traf, b"traf", |o| {
            full(o, b"tfhd", 0, 0, |o| u32s(o, &[VIDEO]));
            full(o, b"tfdt", 1, 0, |o| u32s(o, &[0, 9000]));
            full(o, b"trun", 0, 0, |o| u32s(o, &[1, 0, 90, 10, 0, 0]));
        });
        assert_eq!(video_end(&traf), Some(9090));
        crate::noise::damaged(&[&traf], |m| {
            video_end(m);
        });
    }
}
