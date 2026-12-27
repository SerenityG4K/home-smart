//! ASH : la liaison série des clés Silicon Labs (document UG101). Trames numérotées, contrôlées par
//! un CRC et confirmées une à une ; ce qui se perd est renvoyé.

use crate::native::port::Port;
use anyhow::{bail, Result};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::Instant;

const FLAG: u8 = 0x7E;
const ESCAPE: u8 = 0x7D;
const XON: u8 = 0x11;
const XOFF: u8 = 0x13;
const SUBSTITUTE: u8 = 0x18;
const CANCEL: u8 = 0x1A;

const RST: u8 = 0xC0;
const RSTACK: u8 = 0xC1;
const ERROR: u8 = 0xC2;

/// Sans confirmation après ce délai, une trame repart.
const ACK_WITHIN: Duration = Duration::from_millis(1600);
const TRIES: u32 = 5;

/// CRC-CCITT (0x1021, départ 0xFFFF).
fn crc(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |mut c: u16, b| {
        c ^= u16::from(*b) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
        c
    })
}

/// Mélange les données (et les démêle : la même opération), pour éviter les longues suites
/// d'octets réservés.
pub fn scramble(data: &mut [u8]) {
    let mut r = 0x42u8;
    for b in data {
        *b ^= r;
        r = if r & 1 == 0 { r >> 1 } else { (r >> 1) ^ 0xB8 };
    }
}

/// Trame complète : contrôle, données, CRC, octets réservés échappés, fin.
pub fn frame(control: u8, data: &[u8]) -> Vec<u8> {
    let mut raw = vec![control];
    raw.extend_from_slice(data);
    raw.extend_from_slice(&crc(&raw).to_be_bytes());
    let mut out = Vec::with_capacity(raw.len() + 4);
    for b in raw {
        if matches!(b, FLAG | ESCAPE | XON | XOFF | SUBSTITUTE | CANCEL) {
            out.extend_from_slice(&[ESCAPE, b ^ 0x20]);
        } else {
            out.push(b);
        }
    }
    out.push(FLAG);
    out
}

/// Demande de redémarrage, précédée d'une annulation de ce qui traînait.
pub fn reset() -> Vec<u8> {
    let mut out = vec![CANCEL];
    out.extend(frame(RST, &[]));
    out
}

/// Découpe le flux en trames valides : (contrôle, données).
#[derive(Default)]
pub struct Reader {
    buf: Vec<u8>,
    escaped: bool,
    /// Trame abîmée : ignorée jusqu'à la fin.
    bad: bool,
}

impl Reader {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        for &b in bytes {
            match b {
                FLAG => {
                    let raw = std::mem::take(&mut self.buf);
                    let bad = std::mem::take(&mut self.bad) || std::mem::take(&mut self.escaped);
                    if !bad && raw.len() >= 3 && crc(&raw[..raw.len() - 2]) == u16::from_be_bytes([raw[raw.len() - 2], raw[raw.len() - 1]]) {
                        out.push((raw[0], raw[1..raw.len() - 2].to_vec()));
                    }
                }
                CANCEL => {
                    self.buf.clear();
                    (self.bad, self.escaped) = (false, false);
                }
                SUBSTITUTE => self.bad = true,
                XON | XOFF => {}
                ESCAPE => self.escaped = true,
                b => {
                    self.buf.push(if std::mem::take(&mut self.escaped) { b ^ 0x20 } else { b });
                    // Une vraie trame ne dépasse pas 131 octets.
                    if self.buf.len() > 256 {
                        self.buf.clear();
                        self.bad = true;
                    }
                }
            }
        }
        out
    }
}

/// La clé vient-elle de redémarrer (trame RSTACK) ?
pub fn is_reset_ack(control: u8) -> bool {
    control == RSTACK
}

/// Trame de données à envoyer, avant sa confirmation.
struct Pending {
    num: u8,
    data: Vec<u8>,
    tries: u32,
    resend: Instant,
}

/// Tient la liaison, jusqu'à la fermeture de `out` ou une panne. La clé vient de redémarrer : les
/// numéros partent de zéro des deux côtés.
pub async fn run(mut port: Box<dyn Port>, mut out: mpsc::UnboundedReceiver<Vec<u8>>, heard: mpsc::UnboundedSender<Vec<u8>>) -> Result<()> {
    let mut reader = Reader::default();
    let (mut next_out, mut next_in) = (0u8, 0u8);
    let mut pending: Option<Pending> = None;
    let mut buf = [0u8; 512];
    loop {
        let resend = pending.as_ref().map(|p| p.resend).unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        tokio::select! {
            n = port.read(&mut buf) => {
                let n = n?;
                if n == 0 {
                    bail!("la clé a été débranchée");
                }
                for (control, mut data) in reader.push(&buf[..n]) {
                    let acked = match control {
                        c if c & 0x80 == 0 => {
                            let num = (c >> 4) & 7;
                            if num == next_in {
                                next_in = (next_in + 1) & 7;
                                scramble(&mut data);
                                port.write_all(&frame(0x80 | next_in, &[])).await?;
                                if heard.send(data).is_err() {
                                    return Ok(());
                                }
                            } else {
                                // Déjà reçue (notre confirmation s'est perdue), ou une autre manque.
                                let answer = if c & 0x08 != 0 { 0x80 } else { 0xA0 };
                                port.write_all(&frame(answer | next_in, &[])).await?;
                            }
                            c & 7
                        }
                        c if c & 0xE0 == 0x80 => c & 7,
                        c if c & 0xE0 == 0xA0 => {
                            if let Some(p) = pending.as_mut() {
                                p.resend = Instant::now();
                            }
                            c & 7
                        }
                        ERROR => bail!("la clé signale une erreur de liaison (code {:#04x})", data.get(1).copied().unwrap_or(0)),
                        RSTACK => bail!("la clé a redémarré toute seule"),
                        _ => continue,
                    };
                    if pending.as_ref().is_some_and(|p| (p.num + 1) & 7 == acked) {
                        pending = None;
                    }
                }
            }
            m = out.recv(), if pending.is_none() => {
                let Some(mut data) = m else { return Ok(()) };
                scramble(&mut data);
                port.write_all(&frame((next_out << 4) | next_in, &data)).await?;
                pending = Some(Pending { num: next_out, data, tries: 1, resend: Instant::now() + ACK_WITHIN });
                next_out = (next_out + 1) & 7;
            }
            () = tokio::time::sleep_until(resend), if pending.is_some() => {
                let p = pending.as_mut().expect("une trame attend");
                if p.tries >= TRIES {
                    bail!("la clé ne répond plus");
                }
                p.tries += 1;
                p.resend = Instant::now() + ACK_WITHIN;
                port.write_all(&frame((p.num << 4) | 0x08 | next_in, &p.data)).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exemples donnés par Silicon Labs dans UG101.
    #[test]
    fn frames_match_the_reference_document() {
        assert_eq!(reset(), [0x1A, 0xC0, 0x38, 0xBC, 0x7E]);
        assert_eq!(frame(RSTACK, &[0x02, 0x02]), [0xC1, 0x02, 0x02, 0x9B, 0x7B, 0x7E]);
        assert_eq!(frame(ERROR, &[0x02, 0x52]), [0xC2, 0x02, 0x52, 0x98, 0xDE, 0x7E]);
        assert_eq!(frame(0x81, &[]), [0x81, 0x60, 0x59, 0x7E]);
        assert_eq!(frame(0xA6, &[]), [0xA6, 0x34, 0xDC, 0x7E]);
        // Commande « version » : 00 00 00 02, mélangée, trame n° 2 qui confirme jusqu'à 5.
        let mut data = [0x00, 0x00, 0x00, 0x02];
        scramble(&mut data);
        assert_eq!(frame(0x25, &data), [0x25, 0x42, 0x21, 0xA8, 0x56, 0xA6, 0x09, 0x7E]);
    }

    #[test]
    fn a_damaged_frame_is_dropped_and_the_next_one_read() {
        let mut r = Reader::default();
        let good = frame(0x25, &[FLAG, ESCAPE, XON, 7]);
        let mut bad = good.clone();
        bad[2] ^= 1;
        let mut all = bad;
        all.extend_from_slice(&[1, 2, CANCEL]);
        all.extend_from_slice(&good);
        // Même coupées n'importe où, les trames se relisent.
        let got: Vec<_> = all.chunks(3).flat_map(|c| r.push(c)).collect();
        assert_eq!(got, vec![(0x25, vec![FLAG, ESCAPE, XON, 7])]);
    }

    #[test]
    fn damaged_frames_never_stop_the_server() {
        crate::noise::damaged(&[&frame(0x25, &[0, 0, 0, 2]), &reset()], |m| {
            let mut r = Reader::default();
            let (a, b) = m.split_at(m.len() / 2);
            r.push(a);
            r.push(b);
            // Bien emballé, contenu faux.
            Reader::default().push(&frame(m.first().copied().unwrap_or(0), m));
        });
    }
}
