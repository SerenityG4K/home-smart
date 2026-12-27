//! Essai à vide d'une nouvelle version, avant de la mettre en service.
//!
//! Elle démarre dans un dossier neuf, sans aucune donnée : ni mot de passe, ni appareil, ni écoute du
//! réseau. On y vérifie ce que HomeSmart attend d'elle (dont : les secrets passent toujours par le
//! serveur, qui les chiffre), puis on y installe et charge les intégrations déjà ajoutées. Leurs
//! bibliothèques sont alors prêtes pour la bascule, qui dure d'autant moins.

use super::install::{Env, TRIAL};
use super::link::Process;
use super::HaBroken;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Le premier démarrage compile tout le cœur.
const START: Duration = Duration::from_secs(300);
/// Une intégration peut télécharger beaucoup de bibliothèques.
const ONE: Duration = Duration::from_secs(600);

/// Essaie `env` avec ces intégrations (domaine et nom) ; rend celles qui ne marcheraient plus. Une
/// erreur : la version elle-même ne convient pas. `progress` reçoit le rang de l'intégration.
pub async fn run(dir: &Path, env: &Env, domains: &[(String, String)], progress: impl Fn(usize)) -> Result<Vec<HaBroken>> {
    let conf = dir.join(TRIAL);
    let _ = std::fs::remove_dir_all(&conf);
    std::fs::create_dir_all(&conf).with_context(|| format!("création de {}", conf.display()))?;
    let init = json!({ "conf": conf, "store": {}, "lang": "fr", "tz": "UTC", "discovery": false, "trial": true });
    let (p, mut heard) = Process::start(dir, &env.program(dir), &init)?;
    let r = async {
        ready(&mut heard, env).await?;
        // Le reste de ses événements ne nous apprend rien, mais ne doit pas s'accumuler.
        tokio::spawn(async move { while heard.recv().await.is_some() {} });
        p.call("trial", json!({}), Duration::from_secs(120)).await?;
        let mut broken = Vec::new();
        for (i, (domain, name)) in domains.iter().enumerate() {
            progress(i + 1);
            if let Some(why) = p.call("trial", json!({ "domain": domain }), ONE).await?.as_str() {
                broken.push(HaBroken { name: name.clone(), why: why.to_string() });
            }
        }
        Ok(broken)
    }
    .await;
    p.stop().await;
    let _ = std::fs::remove_dir_all(&conf);
    if r.is_err() {
        if let Some(e) = p.last_error() {
            tracing::warn!("intégrations, essai de {} : {e}", env.homeassistant);
        }
    }
    r
}

async fn ready(heard: &mut mpsc::UnboundedReceiver<Value>, env: &Env) -> Result<()> {
    let t0 = Instant::now();
    loop {
        match tokio::time::timeout(START.saturating_sub(t0.elapsed()), heard.recv()).await {
            Err(_) => bail!("elle ne finit pas de démarrer"),
            Ok(None) => bail!("elle s'arrête en démarrant"),
            Ok(Some(m)) => match m["event"].as_str() {
                Some("ready") if m["version"] == env.homeassistant.as_str() => return Ok(()),
                Some("ready") => bail!("ce n'est pas la version demandée ({})", m["version"]),
                Some("failed") => bail!("elle ne démarre pas ({})", m["error"].as_str().unwrap_or_default().chars().take(200).collect::<String>()),
                _ => {}
            },
        }
    }
}
