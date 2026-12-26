//! Appareils Tuya « à points de données » : au lieu des fonctions de la norme, ils parlent par
//! numéros (« 1 : vrai, 2 : 45 ») dont le sens change d'un produit à l'autre. Les familles les plus
//! courantes sont reconnues ; les autres s'affichent avec leurs numéros.
//!
//! Correspondances relevées dans zigbee-herdsman-converters (licence MIT).

use super::stick::Bytes;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Family {
    /// Moteur de volet : 1 commande, 2 position voulue, 3 position.
    Cover,
    /// Température (1) et humidité (2), pile (4).
    Climate,
    /// Humidité du sol (3), température (5), pile (15).
    Soil,
    Unknown,
}

const COVERS: &str = "1fuxihti 2jwrgrro 2odrmqwq 3i3exuay 3ylew7b4 4vobcgd3 57hjqelq 5sbebbzs 5zbp6j0u 7shyddj3 a2jcoyuk axgvo9jh b2u1drdv bqcqqjpb \
cowvfni3 dpqsvdbi en3wvcbx fctwhugx fdtjuw7u feolm6rk g5wdnuow gaj531w3 guvc7pdy hojryzzd hsgrhjpf ic7jtutb lh3arisb llm0epxg m1wl5fvq m6lwazh9 n1aauwb4 \
nkoabg8w nladmfvf nogaemzt nueqqe6k nv6nxo0c odlldrxx ol5jlkkr r0jdjrvi rddyvrci rmymn92d rsj5pu8y swlgvdlh tvrvdj6o udank5zs vvvtcehj wmcdj3aq wzre8hu2 \
xaabybja xu4a5rhj xuzcvlku yia0p3tr yrugsphv zpzndjez zuq5xxib zuz7f94z zxxfv8wi";
const COVERS_INVERTED: &str = "wmcdj3aq nogaemzt xuzcvlku xaabybja rmymn92d gubdgai2 r0jdjrvi";
const CLIMATES: &str = "bq5c8xfe bjawzodf qyflbnbj";
const SOILS: &str = "myd45weu ga1maeof 2se8efxh";

/// Fin du nom de fabricant (`_TZE200_cowvfni3`) : elle désigne le produit.
fn product(maker: &str) -> &str {
    if maker.starts_with("_T") { maker.rsplit('_').next().unwrap_or_default() } else { "" }
}

fn listed(list: &str, maker: &str) -> bool {
    let p = product(maker);
    !p.is_empty() && list.split_whitespace().any(|w| w == p)
}

pub fn family(maker: &str) -> Family {
    if listed(COVERS, maker) {
        Family::Cover
    } else if listed(CLIMATES, maker) {
        Family::Climate
    } else if listed(SOILS, maker) {
        Family::Soil
    } else {
        Family::Unknown
    }
}

/// Ce volet compte-t-il son ouverture à l'envers ?
pub fn inverted(maker: &str) -> bool {
    listed(COVERS_INVERTED, maker)
}

/// Numéro d'ordre pour (ouvrir, arrêter, fermer).
pub fn cover_orders(maker: &str) -> (u8, u8, u8) {
    match product(maker) {
        "rddyvrci" => (2, 0, 1),
        "wmcdj3aq" | "cowvfni3" => (2, 1, 0),
        _ => (0, 1, 2),
    }
}

/// L'humidité est donnée en dixièmes par ce produit.
pub fn fine_humidity(maker: &str) -> bool {
    matches!(product(maker), "bjawzodf" | "zl1kmjqx")
}

/// Valeurs d'un message, par numéro. Un choix devient `{"choix": n}`, une série d'indicateurs
/// `{"bits": n}` : pour les distinguer d'une mesure.
pub fn points(body: &[u8]) -> Vec<(u8, Value)> {
    let mut b = Bytes(body);
    let mut out = Vec::new();
    // Numéro du message.
    if b.take(2).is_none() {
        return out;
    }
    while let (Some(dp), Some(kind), Some(len)) = (b.u8(), b.u8(), b.take(2)) {
        let Some(raw) = b.take(usize::from(u16::from_be_bytes([len[0], len[1]]))) else { break };
        let int = raw.iter().take(8).fold(0u64, |v, b| (v << 8) | u64::from(*b));
        out.push((
            dp,
            match kind {
                1 => json!(int != 0),
                2 => json!(int as u32 as i32),
                3 => json!(String::from_utf8_lossy(raw)),
                4 => json!({ "choix": int }),
                5 => json!({ "bits": int }),
                _ => continue,
            },
        ));
    }
    out
}

/// Ordre à envoyer : numéro du message, puis la valeur dans le genre qu'attend l'appareil.
pub fn order(seq: u8, dp: u8, v: &Value) -> Vec<u8> {
    let (kind, raw): (u8, Vec<u8>) = match v {
        Value::Bool(on) => (1, vec![u8::from(*on)]),
        Value::Object(o) => (4, vec![o.get("choix").and_then(Value::as_u64).unwrap_or(0) as u8]),
        v => (2, (v.as_f64().unwrap_or(0.0).round() as i32).to_be_bytes().to_vec()),
    };
    let mut out = vec![0, seq, dp, kind, 0, raw.len() as u8];
    out.extend(raw);
    out
}

/// Réponse à « quelle heure est-il ? » : heure universelle puis heure d'ici.
pub fn clock(now: u32, here: u32) -> Vec<u8> {
    [&[8, 0][..], &now.to_be_bytes(), &here.to_be_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_are_read_and_written_alike() {
        // Deux points dans un même message : température 21,5 et un choix.
        let body = [0x00, 0x12, 1, 2, 0, 4, 0, 0, 0, 215, 9, 4, 0, 1, 2];
        assert_eq!(points(&body), vec![(1, json!(215)), (9, json!({ "choix": 2 }))]);
        for v in [json!(true), json!(-40), json!({ "choix": 1 })] {
            assert_eq!(points(&order(7, 3, &v)), vec![(3, v)]);
        }
        assert_eq!(points(&[0, 1, 1, 2, 0, 9, 1]), vec![]);
    }

    #[test]
    fn products_are_recognised_whatever_their_prefix() {
        assert_eq!((family("_TZE200_cowvfni3"), family("_TZE284_myd45weu"), family("IKEA of Sweden")), (Family::Cover, Family::Soil, Family::Unknown));
        assert_eq!(cover_orders("_TZE200_cowvfni3"), (2, 1, 0));
        assert!(inverted("_TZE200_xaabybja") && !inverted("_TZE200_cowvfni3"));
    }
}
