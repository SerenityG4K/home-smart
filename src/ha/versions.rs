//! Versions de Home Assistant publiées sur PyPI, et celle à proposer.
//!
//! Lecture seule, sans compte : la même adresse d'où vient le paquet. Rien sur la maison n'est envoyé.

use super::install::PYTHON_VERSION;
use anyhow::{Context, Result};
use serde_json::Value;
use std::time::Duration;

const INDEX: &str = "https://pypi.org/simple/homeassistant/";
/// Environ 2 Mo aujourd'hui.
const INDEX_MAX: u64 = 32 << 20;

/// Ce que PyPI propose de plus récent que la version installée.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    /// La plus récente que ce HomeSmart sait installer.
    pub version: Option<String>,
    /// Plus récente encore, mais elle demande un Python que seul un HomeSmart plus récent apportera.
    pub later: Option<String>,
}

type Number = (u32, u32, u32);

/// Version stable en trois nombres ; une version d'essai (« 2027.1.0b2 ») n'en est pas une.
fn number(v: &str) -> Option<Number> {
    let mut p = v.split('.').map(|n| n.parse::<u32>().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit())));
    let n = (p.next()??, p.next()??, p.next()??);
    p.next().is_none().then_some(n)
}

pub fn is_stable(v: &str) -> bool {
    number(v).is_some()
}

/// `a` est-elle plus récente que `b` ? (illisible : non)
pub fn newer(a: &str, b: &str) -> bool {
    matches!((number(a), number(b)), (Some(a), Some(b)) if a > b)
}

/// Le Python de ce HomeSmart convient-il (« >=3.14.2,<3.16 ») ? Une condition inconnue : non.
fn fits(requires: &str, python: &str) -> bool {
    let Some(have) = number(python) else { return false };
    requires.split(',').map(str::trim).filter(|c| !c.is_empty()).all(|c| {
        let at = c.find(|x: char| x.is_ascii_digit()).unwrap_or(c.len());
        let (op, v) = (c[..at].trim(), c[at..].trim());
        let full = match v.matches('.').count() {
            0 => format!("{v}.0.0"),
            1 => format!("{v}.0"),
            _ => v.to_string(),
        };
        let Some(want) = number(&full) else { return false };
        match op {
            ">=" => have >= want,
            ">" => have > want,
            "<=" => have <= want,
            "<" => have < want,
            "!=" => have != want,
            _ => false,
        }
    })
}

/// La version à proposer, d'après l'index de PyPI (PEP 691).
fn pick(index: &Value, current: &str) -> Offer {
    let (mut best, mut later): (Option<String>, Option<String>) = (None, None);
    for f in index["files"].as_array().into_iter().flatten() {
        let name = f["filename"].as_str().unwrap_or_default();
        let Some(v) = name.strip_prefix("homeassistant-").and_then(|n| n.strip_suffix(".whl")).and_then(|n| n.split('-').next()) else { continue };
        // Retirée par ses auteurs : `true`, ou la raison.
        let yanked = !matches!(&f["yanked"], Value::Null | Value::Bool(false));
        if yanked || !newer(v, current) {
            continue;
        }
        let slot = if fits(f["requires-python"].as_str().unwrap_or_default(), PYTHON_VERSION) { &mut best } else { &mut later };
        if slot.as_deref().is_none_or(|s| newer(v, s)) {
            *slot = Some(v.to_string());
        }
    }
    let later = later.filter(|l| best.as_deref().is_none_or(|b| newer(l, b)));
    Offer { version: best, later }
}

/// Regarde ce qui est publié (bloquant).
pub fn fetch(current: &str) -> Result<Offer> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(15))).timeout_global(Some(Duration::from_secs(60))).build().into();
    let mut res = agent.get(INDEX).header("Accept", "application/vnd.pypi.simple.v1+json").call().context("pypi.org ne répond pas")?;
    let body = res.body_mut().with_config().limit(INDEX_MAX).read_to_vec().context("réponse de pypi.org interrompue")?;
    let index: Value = serde_json::from_slice(&body).context("réponse de pypi.org illisible")?;
    anyhow::ensure!(index["files"].as_array().is_some_and(|f| !f.is_empty()), "réponse de pypi.org sans aucune version");
    Ok(pick(&index, current))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(v: &str, python: &str, yanked: Value) -> Value {
        json!({ "filename": format!("homeassistant-{v}-py3-none-any.whl"), "requires-python": python, "yanked": yanked })
    }

    #[test]
    fn only_a_stable_version_that_can_run_here_is_offered() {
        let index = json!({ "files": [
            file("2026.9.4", ">=3.14.2", json!(false)),
            file("2026.12.3", ">=3.14.2", json!(false)),
            file("2026.12.10", ">=3.14.2", json!(false)),
            { "filename": "homeassistant-2028.1.0.tar.gz", "requires-python": ">=3.14.2", "yanked": false },
            file("2027.1.0b3", ">=3.14.2", json!(false)),
            file("2027.1.0", ">=3.14.2", json!("base de données abîmée")),
            file("2027.2.1", ">=3.15.0", json!(false)),
        ] });
        // 12.10 après 12.3 : des nombres, pas du texte.
        assert_eq!(pick(&index, "2026.12.3"), Offer { version: Some("2026.12.10".into()), later: Some("2027.2.1".into()) });
        assert_eq!(pick(&index, "2026.12.10"), Offer { version: None, later: Some("2027.2.1".into()) });
        assert_eq!(pick(&index, "2027.3.0"), Offer::default(), "jamais un retour en arrière");
        assert_eq!(pick(&json!({}), "2026.12.3"), Offer::default());
    }

    #[test]
    fn python_conditions_are_read_strictly() {
        for (c, ok) in [(">=3.14.2", true), (">=3.14", true), (">=3.14.2,<3.15", true), (">=3.15.0", false), ("<3.14", false), ("!=3.14.8", false), ("", true), ("==3.14.*", false), ("~=3.14", false)] {
            assert_eq!(fits(c, "3.14.8"), ok, "{c}");
        }
        assert!(is_stable("2026.12.3") && !is_stable("2026.12.3 --index-url x") && !is_stable("2026.12") && !is_stable("+1.2.3"));
        assert!(newer("2027.1.0", "2026.12.3") && !newer("2026.12.3", "2026.12.3") && !newer("dernière", "2026.12.3"));
    }

    #[test]
    #[ignore = "interroge pypi.org"]
    fn the_real_index_is_understood() {
        let o = fetch("2026.11.0").unwrap();
        println!("{o:?}");
        assert!(o.version.is_some_and(|v| newer(&v, "2026.11.0")));
    }
}
