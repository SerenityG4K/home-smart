//! Serveur HTTPS et client `Remote` ensemble, sur les appareils simulés de la démo : connexion,
//! identifiants par défaut, actions journalisées avec leur auteur, images, son, téléchargement,
//! changement de mot de passe, refus du HTTP clair et des sites étrangers.

use homesmart::client::{LinkState, Profile, Remote};
use homesmart::server::{Server, ServerPaths, ServerSettings};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn until<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let t0 = Instant::now();
    loop {
        if let Some(x) = f() {
            return x;
        }
        if t0.elapsed() > Duration::from_secs(secs) {
            panic!("délai dépassé : {what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thin_client_drives_the_server() {
    let root = std::env::temp_dir().join(format!("hs-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::env::set_var("HOMESMART_CLIENT_DIR", root.join("client"));
    std::env::set_var("HOMESMART_RECORDINGS", root.join("recordings"));

    // Serveur : hub de démonstration, HTTPS sur un port libre de ce PC.
    let config = homesmart::demo::prepare_in(root.join("data")).await.unwrap();
    let hub = homesmart::hub::Hub::new(config).unwrap();
    hub.start(false);
    let paths = ServerPaths { data: root.join("srv"), settings: root.join("srv").join("server.json"), logs: root.join("srv") };
    let server = Server::new(hub.clone(), ServerSettings::default(), paths.clone(), true).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = server.clone();
    tokio::spawn(async move { srv.serve_on(vec![listener]).await });

    // HTTP en clair : coupé sans réponse, et noté.
    let mut plain = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    plain.write_all(b"GET /admin HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), plain.read(&mut buf)).await.unwrap().unwrap_or(0);
    assert_eq!(n, 0, "aucune réponse en clair : {:?}", String::from_utf8_lossy(&buf[..n]));
    until("HTTP clair noté", 5, || server.conns.query(&Default::default()).into_iter().find(|r| r.event == homesmart::server::connlog::ConnEvent::PlainHttp)).await;

    // Client : connexion admin / admin. Un serveur sur 127.0.0.1 dont le certificat n'est pas
    // celui d'un dossier de serveur de cette machine reste à confirmer (l'adresse ne prouve rien).
    let rt = tokio::runtime::Handle::current();
    let profile = Profile { server: format!("https://127.0.0.1:{port}"), ..Profile::default() };
    let remote = Remote::new(rt.clone(), profile);
    until("écran de connexion", 5, || matches!(remote.state(), LinkState::LoggedOut { .. }).then_some(())).await;
    remote.login(&format!("https://127.0.0.1:{port}"), "admin", "admin", false).unwrap();
    let fp = until("certificat à confirmer", 15, || match remote.state() {
        LinkState::Untrusted { fingerprint } => Some(fingerprint),
        _ => None,
    })
    .await;
    assert_eq!(remote.profile().pins.len(), 0, "rien de retenu sans confirmation");
    // Celui du dossier du serveur, lui, est accepté d'office.
    remote.allow_local_certificate(paths.data.join("tls").join("cert.pem"));
    assert_eq!(homesmart::client::fingerprint_of_pem_file(&paths.data.join("tls").join("cert.pem")).as_deref(), Some(fp.as_str()));
    remote.cancel();
    remote.login(&format!("https://127.0.0.1:{port}"), "admin", "admin", false).unwrap();
    until("connecté", 15, || (remote.state() == LinkState::Online).then_some(())).await;
    let w = remote.welcome().unwrap();
    assert!(w.default_credentials, "admin/admin signalé");
    assert!(w.server.demo);
    assert_eq!(remote.profile().pins.len(), 1, "empreinte retenue");

    // Lectures par le cache.
    let devices = until("appareils", 10, || Some(remote.list()).filter(|l| !l.is_empty())).await;
    let plug = devices.iter().find(|d| d.id == "bf5a1c0de000000plug01").expect("prise TV simulée").clone();
    let cfg = until("configuration", 5, || remote.config_of(&plug.id)).await;
    assert_eq!(cfg.key, "••••••••", "la clé locale ne quitte pas le serveur");

    // Action : allumée, journalisée avec son auteur.
    remote.power(&plug.id, true, None, homesmart::hub::Source::User).await.unwrap();
    until("prise allumée", 10, || remote.list().into_iter().find(|d| d.id == plug.id).filter(|d| d.dps.get("1") == Some(&serde_json::json!(true)))).await;
    let entry = until("action au journal", 10, || remote.alerts(50).into_iter().find(|e| e.device == plug.id && e.by.contains("admin · 127.0.0.1"))).await;
    assert!(entry.by.contains("HomeSmart"), "{}", entry.by);

    // Freebox simulée : lue par le cache, Wi-Fi coupé puis rallumé, inscrit au nom de l'auteur.
    until("Freebox associée", 10, || remote.freebox_paired().then_some(())).await;
    let fb = until("Freebox lue", 15, || remote.freebox().filter(|v| v.online && v.connection.is_some() && v.wifi.is_some() && v.devices_active > 0)).await;
    assert!(fb.rights.settings && fb.connection.unwrap().up);
    assert_eq!(until("appareils du réseau", 10, || Some(remote.freebox_devices()).filter(|l| !l.is_empty())).await.len(), fb.devices_known);
    assert!(!until("appels", 10, || Some(remote.freebox_calls()).filter(|l| !l.is_empty())).await.is_empty());
    remote.freebox_wifi(false).await.unwrap();
    until("Wi-Fi coupé", 10, || remote.freebox().filter(|v| v.wifi.as_ref().is_some_and(|w| !w.enabled))).await;
    remote.freebox_wifi(true).await.unwrap();
    until("Wi-Fi au journal", 10, || remote.alerts(50).into_iter().find(|e| e.device_name == "Freebox" && e.message == "Wi-Fi coupé" && e.by.contains("admin · 127.0.0.1"))).await;

    // Intégrations Home Assistant simulées : lues par le cache, commandées, formulaire compris.
    let ruban = until("appareils des intégrations", 15, || remote.ha_devices().into_iter().find(|d| d.name == "Ruban LED")).await;
    assert_eq!(remote.ha_set(&ruban.id, "light.ruban_led", "brightness", &serde_json::json!(35), false).await.unwrap(), None);
    until("luminosité", 10, || remote.ha_devices().into_iter().find(|d| d.id == ruban.id && d.summary == "35 %")).await;
    until("commande au journal", 10, || remote.alerts(50).into_iter().find(|e| e.device == ruban.id && e.message == "Luminosité : 35 %" && e.by.contains("admin · 127.0.0.1"))).await;
    // Un chauffage : le serveur pose la question au lieu d'agir, et la commande générale est refusée.
    let radiateur = remote.ha_devices().into_iter().find(|d| d.name == "Radiateur de la chambre").unwrap();
    assert!(remote.ha_power(&radiateur.id, true, false).await.unwrap().is_some());
    assert!(remote.power(&radiateur.id, true, None, homesmart::hub::Source::User).await.is_err());
    assert_eq!(remote.ha_devices().into_iter().find(|d| d.id == radiateur.id).unwrap().on, Some(false));
    let form = remote.ha_open(&homesmart::ha::HaOpen::Add { domain: "hue".into() }).await.unwrap();
    assert_eq!((form.kind.as_str(), form.fields[0].key.as_str()), ("form", "host"));
    let form = remote.ha_next(&form.flow, Some(&serde_json::json!({ "host": "192.168.1.23" }))).await.unwrap();
    let form = if form.kind == "progress" { remote.ha_next(&form.flow, None).await.unwrap() } else { form };
    assert_eq!(form.kind, "done", "{}", form.text);
    let entry = form.entry.unwrap();
    until("pont ajouté", 10, || remote.ha_devices().into_iter().find(|d| d.entry == entry)).await;
    remote.ha_remove_entry(&entry).await.unwrap();
    until("pont retiré", 10, || remote.ha_devices().iter().all(|d| d.entry != entry).then_some(())).await;

    // Images de la caméra simulée (JPEG décodé ici).
    let cam = until("caméras", 10, || remote.cameras().into_iter().find(|c| c.name == "Salon")).await;
    let frame = until("image", 30, || {
        remote.camera_want(&cam.id, homesmart::camera::Quality::Sub);
        remote.camera_frame(&cam.id)
    })
    .await;
    assert!(frame.width > 0 && frame.rgba.len() == frame.width * frame.height * 4);
    // L'ouverture du flux, faite par la tâche de la caméra, est notée au nom de celui qui regarde.
    until("ouverture du flux attribuée", 10, || remote.alerts(200).into_iter().find(|e| e.device == cam.id && e.message.starts_with("Vidéo en direct ouverte") && e.by.starts_with("admin · 127.0.0.1"))).await;

    // Son : la caméra simulée envoie du son quand on écoute.
    let heard = Arc::new(AtomicUsize::new(0));
    let h = heard.clone();
    let sink: homesmart::camera::stream::AudioSink = Arc::new(move |s: &[f32], _rate: u32| {
        h.fetch_add(s.len(), Ordering::Relaxed);
    });
    remote.set_camera_audio(&cam.id, Some(sink), homesmart::hub::Source::User).unwrap();
    let audio_ok = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            remote.camera_want(&cam.id, homesmart::camera::Quality::Sub);
            let _ = remote.camera_frame(&cam.id);
            if heard.load(Ordering::Relaxed) > 1000 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    remote.set_camera_audio(&cam.id, None, homesmart::hub::Source::User).unwrap();
    assert!(audio_ok.is_ok(), "son reçu : {} échantillons", heard.load(Ordering::Relaxed));

    // Capture : prise par le serveur, téléchargée ici.
    remote.always_download();
    let shot = remote.camera_snapshot(&cam.id, homesmart::hub::Source::User).await.unwrap();
    let bytes = std::fs::read(&shot).unwrap();
    assert!(bytes.starts_with(b"\x89PNG"), "capture téléchargée : {}", shot.display());

    // Derrière le proxy de cette machine, un client d'Internet reste d'Internet, quoi qu'il écrive
    // dans X-Forwarded-For : admin/admin refusé. Ici, sans proxy, il est encore accepté.
    let pin = remote.profile().pin_for(&format!("https://127.0.0.1:{port}"));
    // (Quatre cas : au-delà, les essais en série sont freinés. Les autres : `server::http`.)
    for (value, want) in [(&b"\xff, 203.0.113.7"[..], "203.0.113.7"), (b"192.168.1.50, 203.0.113.8:4455", "203.0.113.8"), (b"192.168.77.50, 127.0.0.1", ""), (b"203.0.113.9, 192.168.77.10", "192.168.77.10")] {
        let (status, said) = web_login(port, pin.clone(), Some(value)).await;
        assert!((400..500).contains(&status) && !said.to_lowercase().contains("set-cookie"), "{} : {said}", String::from_utf8_lossy(value));
        let seen = server.conns.query(&Default::default()).into_iter().next().expect("refus noté");
        assert_eq!((seen.event, seen.ip.as_str(), seen.via.as_str()), (homesmart::server::connlog::ConnEvent::DefaultRefused, want, "127.0.0.1"), "{}", String::from_utf8_lossy(value));
    }
    assert!(server.outside_notes().iter().any(|n| n.why == homesmart::server::lan::Outside::SilentProxy), "proxy qui ne nomme pas son client signalé");
    let (status, said) = web_login(port, pin, None).await;
    assert_eq!(status, 200, "à la maison : {said}");

    // Changement des identifiants : plus d'avertissement ; l'ancien mot de passe est refusé.
    let e = remote.change_credentials("admin", "admin", "court").await.unwrap_err();
    assert!(format!("{e:#}").contains("10 caractères"));
    assert_eq!(remote.change_credentials("admin", "maison", "Cheval-Batterie-42").await.unwrap(), "maison");
    until("avertissement levé", 10, || (!remote.default_credentials()).then_some(())).await;
    let ep = homesmart::client::profile::endpoint(&format!("https://127.0.0.1:{port}")).unwrap();
    let pin = remote.profile().pin_for(&format!("https://127.0.0.1:{port}"));
    let (mut ws, _) = homesmart::client::conn::open(&ep, pin.clone()).await.unwrap();
    let old = homesmart::client::conn::authenticate(&mut ws, &homesmart::client::conn::Credentials::Password { user: "admin".into(), password: "admin".into(), remember: false, code: None }).await;
    assert!(old.is_err(), "ancien mot de passe refusé");

    // Un autre certificat que celui retenu : refusé.
    let other = homesmart::client::conn::open(&ep, Some("00:11".into())).await;
    assert!(matches!(other, Err(homesmart::client::conn::Failure::Changed { .. })), "{other:?}");

    // Page web d'un autre site qui tente le canal temps réel : refusée.
    let mut req = tokio_tungstenite_request(port);
    req.headers_mut().insert("origin", "https://pirate.example".parse().unwrap());
    let refused = connect_with(req, pin.clone()).await;
    assert!(refused.is_err(), "origine étrangère refusée");
    until("origine refusée notée", 5, || server.conns.query(&Default::default()).into_iter().find(|r| r.event == homesmart::server::connlog::ConnEvent::OriginRefused)).await;

    // Sessions : la mienne est là ; déconnexion.
    let sessions = remote.sessions().await.unwrap();
    assert!(sessions.iter().any(|s| s.current));
    let conns = remote.connections(Default::default()).await.unwrap();
    assert!(conns.iter().any(|r| r.event == homesmart::server::connlog::ConnEvent::LoginOk && r.user == "admin"));
    assert!(std::fs::read_to_string(paths.connections_log()).unwrap().contains(" LOGIN_OK ip=127.0.0.1 "));
    remote.logout();
    until("déconnecté", 5, || matches!(remote.state(), LinkState::LoggedOut { .. }).then_some(())).await;

    // Double authentification activée (comme depuis la page web) : le client demande le code.
    use homesmart::server::totp;
    let g = server.auth.login("maison", "Cheval-Batterie-42", None, &homesmart::server::auth::Origin::local("page web"), false, true).await.unwrap();
    let (secret, _) = server.auth.mfa_start("maison", "Cheval-Batterie-42", &g.session_hash, &homesmart::server::auth::Origin::local("page web")).await.unwrap();
    let code = |delta: u64| totp::code_at(&totp::base32_decode(&secret).unwrap(), totp::step_of(chrono::Utc::now().timestamp() as u64) + delta);
    server.auth.mfa_confirm("maison", &g.session_hash, &code(0), &homesmart::server::auth::Origin::local("page web")).unwrap();
    remote.login(&format!("https://127.0.0.1:{port}"), "maison", "Cheval-Batterie-42", false).unwrap();
    until("code demandé", 15, || (remote.state() == LinkState::NeedCode { reason: None }).then_some(())).await;
    remote.submit_code("000000");
    until("code faux signalé", 15, || matches!(remote.state(), LinkState::NeedCode { reason: Some(_) }).then_some(())).await;
    remote.submit_code(&code(1));
    until("connecté avec le code", 15, || (remote.state() == LinkState::Online).then_some(())).await;
    assert!(remote.mfa_enabled());
    assert!(server.conns.query(&Default::default()).iter().any(|r| r.event == homesmart::server::connlog::ConnEvent::MfaFailed));
    remote.logout();
    until("déconnecté", 5, || matches!(remote.state(), LinkState::LoggedOut { .. }).then_some(())).await;

    hub.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

fn tokio_tungstenite_request(port: u16) -> tokio_tungstenite::tungstenite::http::Request<()> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    format!("wss://127.0.0.1:{port}/api/ws").into_client_request().unwrap()
}

/// Ouvre le canal avec une requête choisie (en-têtes), certificat épinglé.
async fn connect_with(req: tokio_tungstenite::tungstenite::http::Request<()>, pin: Option<String>) -> Result<(), String> {
    tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(tokio_tungstenite::Connector::Rustls(pinned(pin)))).await.map(|_| ()).map_err(|e| e.to_string())
}

/// Connexion admin/admin à la page web, écrite octet par octet comme par un proxy : aucune
/// bibliothèque ne refuse d'envoyer l'en-tête. Rend le code HTTP et la réponse.
async fn web_login(port: u16, pin: Option<String>, forwarded_for: Option<&[u8]>) -> (u16, String) {
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut s = tokio_rustls::TlsConnector::from(pinned(pin)).connect(name, tcp).await.unwrap();
    let body = r#"{"user":"admin","password":"admin"}"#;
    let mut req = format!("POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-HomeSmart: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len()).into_bytes();
    if let Some(v) = forwarded_for {
        req.extend([b"X-Forwarded-For: ", v, b"\r\n"].concat());
    }
    req.extend(b"\r\n");
    req.extend(body.as_bytes());
    s.write_all(&req).await.unwrap();
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut answer)).await.expect("réponse");
    let answer = String::from_utf8_lossy(&answer).into_owned();
    (answer.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0), answer)
}

/// TLS qui n'accepte que le certificat épinglé.
fn pinned(pin: Option<String>) -> Arc<rustls::ClientConfig> {
    #[derive(Debug)]
    struct Pin(String, Arc<rustls::crypto::CryptoProvider>);
    impl rustls::client::danger::ServerCertVerifier for Pin {
        fn verify_server_cert(&self, ee: &rustls::pki_types::CertificateDer<'_>, _: &[rustls::pki_types::CertificateDer<'_>], _: &rustls::pki_types::ServerName<'_>, _: &[u8], _: rustls::pki_types::UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            if homesmart::client::fingerprint(ee.as_ref()) == self.0 {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("empreinte".into()))
            }
        }
        fn verify_tls12_signature(&self, m: &[u8], c: &rustls::pki_types::CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(m, c, d, &self.1.signature_verification_algorithms)
        }
        fn verify_tls13_signature(&self, m: &[u8], c: &rustls::pki_types::CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(m, c, d, &self.1.signature_verification_algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.1.signature_verification_algorithms.supported_schemes()
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pin(pin.unwrap_or_default(), provider)))
        .with_no_client_auth();
    Arc::new(cfg)
}
