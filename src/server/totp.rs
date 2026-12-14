//! Double authentification : codes à 6 chiffres renouvelés toutes les 30 s (TOTP, RFC 6238),
//! ceux d'Aegis, 2FAS, Google Authenticator, Bitwarden… Secret de 160 bits, HMAC-SHA1 (ce que
//! toutes ces applications attendent), un pas de tolérance de chaque côté (horloge du téléphone
//! un peu décalée), et jamais deux fois le même pas (un code vu par-dessus l'épaule ne resert
//! pas). Codes de secours : 10 codes à usage unique, dont le serveur ne garde que l'empreinte.

use anyhow::Result;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::{Digest, Sha256};

pub const DIGITS: usize = 6;
pub const PERIOD: u64 = 30;
const SECRET_BYTES: usize = 20;
pub const RECOVERY_CODES: usize = 10;
const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// Lettres et chiffres sans ambiguïté à la lecture (ni 0/o, ni 1/l/i).
const RECOVERY_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// Nouveau secret, en base32 (ce que l'utilisateur recopie s'il ne peut pas lire le QR code).
pub fn new_secret() -> String {
    let mut b = [0u8; SECRET_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut b);
    base32(&b)
}

/// Base32 RFC 4648, sans `=`.
pub fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Base32 → octets (espaces, tirets et minuscules acceptés). `None` si un caractère est inconnu.
pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in text.chars().filter(|c| !matches!(c, ' ' | '-' | '=')) {
        let v = B32.iter().position(|&x| x as char == c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// Pas de 30 s d'un instant (secondes Unix).
pub fn step_of(unix: u64) -> u64 {
    unix / PERIOD
}

/// Code d'un pas (HOTP, RFC 4226).
pub fn code_at(secret: &[u8], step: u64) -> String {
    let mut mac = <Hmac<sha1::Sha1> as Mac>::new_from_slice(secret).expect("HMAC accepte toute taille de clé");
    mac.update(&step.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[h.len() - 1] & 0x0f) as usize;
    let n = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    format!("{:0width$}", n % 10u32.pow(DIGITS as u32), width = DIGITS)
}

/// Le code tapé (espaces permis) : 6 chiffres, ou `None`.
pub fn normalize(code: &str) -> Option<String> {
    let c: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    (c.len() == DIGITS && c.chars().all(|c| c.is_ascii_digit())).then_some(c)
}

/// Vérifie un code : renvoie le pas reconnu (à retenir, pour refuser ce code et les plus anciens
/// ensuite). `last` : dernier pas déjà accepté.
pub fn verify(secret_b32: &str, code: &str, unix: u64, last: u64) -> Option<u64> {
    let code = normalize(code)?;
    let secret = base32_decode(secret_b32)?;
    let now = step_of(unix);
    [now.saturating_sub(1), now, now + 1].into_iter().filter(|&s| s > last).find(|&s| same(code_at(&secret, s).as_bytes(), code.as_bytes()))
}

/// Comparaison en temps constant.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Lien `otpauth://` que les applications lisent dans le QR code.
pub fn uri(issuer: &str, account: &str, secret_b32: &str) -> String {
    let label = format!("{}:{}", enc(issuer), enc(account));
    format!("otpauth://totp/{label}?secret={secret_b32}&issuer={}&algorithm=SHA1&digits={DIGITS}&period={PERIOD}", enc(issuer))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// QR code en SVG (modules noirs sur fond blanc, marge de 4 modules).
pub fn qr_svg(text: &str) -> Result<String> {
    let qr = qrcode::QrCode::new(text.as_bytes())?;
    let w = qr.width();
    let size = w + 8;
    let mut path = String::new();
    for (i, c) in qr.to_colors().iter().enumerate() {
        if *c == qrcode::Color::Dark {
            path.push_str(&format!("M{} {}h1v1h-1z", i % w + 4, i / w + 4));
        }
    }
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" shape-rendering="crispEdges"><rect width="{size}" height="{size}" fill="#fff"/><path d="{path}" fill="#000"/></svg>"##
    ))
}

/// 10 codes de secours (« abcd-efgh »), à montrer une seule fois.
pub fn recovery_codes() -> Vec<String> {
    (0..RECOVERY_CODES)
        .map(|_| {
            let mut b = [0u8; 8];
            rand::rngs::OsRng.fill_bytes(&mut b);
            let c: String = b.iter().map(|x| RECOVERY_ALPHABET[*x as usize % RECOVERY_ALPHABET.len()] as char).collect();
            format!("{}-{}", &c[..4], &c[4..])
        })
        .collect()
}

/// Empreinte d'un code de secours (tirets, espaces et majuscules ignorés).
pub fn recovery_hash(code: &str) -> String {
    let c: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    hex::encode(Sha256::digest(format!("homesmart-recovery:{c}").as_bytes()))
}

/// Ressemble à un code de secours (8 lettres ou chiffres) plutôt qu'à un code à 6 chiffres.
pub fn looks_like_recovery(code: &str) -> bool {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).count() == 8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Valeurs de référence de la RFC 6238 (annexe B, SHA-1, 8 chiffres ramenés à 6).
    #[test]
    fn rfc6238_vectors() {
        let secret = b"12345678901234567890";
        for (t, expected8) in [(59u64, "94287082"), (1111111109, "07081804"), (1111111111, "14050471"), (1234567890, "89005924"), (2000000000, "69279037"), (20000000000, "65353130")] {
            assert_eq!(code_at(secret, step_of(t)), expected8[2..], "t = {t}");
        }
    }

    #[test]
    fn base32_round_trip() {
        assert_eq!(base32(b"12345678901234567890"), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32_decode("gezd gnbv-gy3tqojq GEZDGNBVGY3TQOJQ").unwrap(), b"12345678901234567890");
        assert!(base32_decode("GEZ1").is_none());
        let s = new_secret();
        assert_eq!(s.len(), 32);
        assert_eq!(base32_decode(&s).unwrap().len(), SECRET_BYTES);
    }

    #[test]
    fn verify_window_and_replay() {
        let s = base32(b"12345678901234567890");
        let t = 1_111_111_111u64;
        let code = code_at(b"12345678901234567890", step_of(t));
        let step = verify(&s, &code, t, 0).unwrap();
        assert_eq!(step, step_of(t));
        // Horloge du téléphone décalée de 30 s : accepté ; de 90 s : refusé.
        assert!(verify(&s, &code, t + 30, 0).is_some());
        assert!(verify(&s, &code, t + 90, 0).is_none());
        // Le même code une seconde fois : refusé.
        assert!(verify(&s, &code, t + 5, step).is_none());
        assert!(verify(&s, "12 34 56", t, 0).is_none() || code == "123456");
        assert!(verify(&s, "abcdef", t, 0).is_none());
        assert_eq!(normalize(" 081 804 ").as_deref(), Some("081804"));
    }

    #[test]
    fn uri_and_qr() {
        let u = uri("HomeSmart", "jean dupont@maison", "ABC");
        assert_eq!(u, "otpauth://totp/HomeSmart:jean%20dupont%40maison?secret=ABC&issuer=HomeSmart&algorithm=SHA1&digits=6&period=30");
        let svg = qr_svg(&u).unwrap();
        assert!(svg.starts_with("<svg") && svg.contains("h1v1h-1z"));
    }

    #[test]
    fn recovery() {
        let codes = recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert!(codes.iter().all(|c| c.len() == 9 && c.as_bytes()[4] == b'-'));
        assert_ne!(codes[0], codes[1]);
        assert_eq!(recovery_hash(&codes[0]), recovery_hash(&codes[0].to_uppercase().replace('-', " ")));
        assert!(looks_like_recovery(&codes[0]) && !looks_like_recovery("123456"));
    }
}
