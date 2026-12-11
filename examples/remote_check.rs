//! Vérification en lecture seule d'un serveur HomeSmart réel, par le client léger : connexion,
//! appareils, caméras (une image), aspirateurs, journal. Ne commande rien.
//!
//! `HOMESMART_SERVER=https://127.0.0.1:8130 HOMESMART_CHECK_USER=admin HOMESMART_CHECK_PASSWORD=… \
//!  cargo run --example remote_check --no-default-features --features client`

use homesmart::client::{LinkState, Profile, Remote};
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let server = std::env::var("HOMESMART_SERVER").unwrap_or_else(|_| "https://127.0.0.1:8130".into());
    let user = std::env::var("HOMESMART_CHECK_USER").unwrap_or_else(|_| "admin".into());
    let password = std::env::var("HOMESMART_CHECK_PASSWORD").unwrap_or_else(|_| "admin".into());
    // Profil à part : la session de cette vérification ne remplace pas celle du client.
    let dir = std::env::temp_dir().join("homesmart-remote-check");
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("HOMESMART_CLIENT_DIR", &dir);
    // Serveur distant : l'empreinte attendue (`homesmart-admin fingerprint` sur le serveur).
    let expected = std::env::var("HOMESMART_CHECK_FINGERPRINT").unwrap_or_default();
    let remote = Remote::new(tokio::runtime::Handle::current(), Profile { server: server.clone(), remember: false, ..Profile::default() });
    remote.login(&server, &user, &password, false)?;
    let t0 = Instant::now();
    let mut trusted = false;
    loop {
        match remote.state() {
            LinkState::Online => break,
            LinkState::Untrusted { fingerprint } if !trusted && !expected.is_empty() && fingerprint.eq_ignore_ascii_case(expected.trim()) => {
                println!("certificat {fingerprint} : identique à l'empreinte attendue, accepté");
                remote.trust(&fingerprint);
                trusted = true;
            }
            LinkState::Untrusted { fingerprint } => anyhow::bail!("certificat inconnu {fingerprint} (attendu : « {expected} », HOMESMART_CHECK_FINGERPRINT)"),
            LinkState::Denied { reason, .. } => anyhow::bail!("refusé : {reason}"),
            s if t0.elapsed() > Duration::from_secs(30) => anyhow::bail!("pas de connexion : {s:?}"),
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    let w = remote.welcome().unwrap_or_default();
    println!("connecté en {} ms : compte {} · serveur {} {} · identifiants par défaut : {}", t0.elapsed().as_millis(), w.user, w.server.host, w.server.version, w.default_credentials);
    let wait = |what: &str| println!("  (attente : {what})");
    let mut devices = remote.list();
    for _ in 0..50 {
        if !devices.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        devices = remote.list();
    }
    if devices.is_empty() {
        wait("appareils");
    }
    println!("{} appareil(s) :", devices.len());
    for d in &devices {
        let mut key = None;
        for _ in 0..30 {
            key = remote.config_of(&d.id).map(|c| c.key);
            if key.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let key = key.unwrap_or_else(|| "(pas reçue)".into());
        println!("  - {} [{}] {} · clé vue par le client : « {} »", d.name, if d.online { "en ligne" } else { "hors ligne" }, d.ip.clone().unwrap_or_default(), key);
    }
    let mut cams = remote.cameras();
    for _ in 0..30 {
        if !cams.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        cams = remote.cameras();
    }
    println!("{} caméra(s) :", cams.len());
    for c in &cams {
        let t = Instant::now();
        let mut frame = None;
        while t.elapsed() < Duration::from_secs(20) && frame.is_none() {
            remote.camera_want(&c.id, homesmart::camera::Quality::Sub);
            frame = remote.camera_frame(&c.id);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        match frame {
            Some(f) => println!("  - {} : image {}×{} reçue en {} ms", c.name, f.width, f.height, t.elapsed().as_millis()),
            None => println!("  - {} : pas d'image en 20 s ({})", c.name, c.error.clone().unwrap_or_default()),
        }
    }
    let _ = remote.vacuums();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let vacs = remote.vacuums();
    println!("{} aspirateur(s) hors Tuya", vacs.len());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let journal = remote.alerts(5);
    println!("journal : {} entrées (5 dernières) :", remote.journal_len());
    for e in journal {
        println!("  {} [{}] {} {}", e.at.format("%H:%M:%S"), if e.by.is_empty() { e.source.label().to_string() } else { e.by.clone() }, e.device_name, e.message);
    }
    remote.logout();
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(())
}
