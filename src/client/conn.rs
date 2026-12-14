//! Connexion TLS au serveur et authentification.
//!
//! Le certificat est accepté s'il a l'empreinte retenue pour ce serveur, ou s'il est signé par une
//! autorité reconnue pour son nom (Let's Encrypt derrière nginx). Sinon, la connexion s'arrête et
//! son empreinte est remontée : l'utilisateur la compare à celle du serveur avant de l'accepter.

use super::profile::Endpoint;
use crate::api::{ClientMsg, ServerMsg, Welcome, PROTOCOL};
use anyhow::{anyhow, Result};
use futures::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

pub type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Pourquoi la connexion n'a pas abouti.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// Réseau : serveur éteint ou injoignable (on réessaie).
    Network(String),
    /// Certificat inconnu : son empreinte, à faire confirmer.
    Untrusted(String),
    /// Certificat différent de celui retenu : alerte (attaque possible, ou certificat refait).
    Changed { expected: String, seen: String },
    /// Le serveur refuse (identifiants, session expirée, trop d'essais…). `need_code` : mot de
    /// passe juste, il faut (encore) le code de double authentification.
    Denied { reason: String, retry_after_s: Option<u64>, need_code: bool },
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Network(e) => write!(f, "serveur injoignable : {e}"),
            Failure::Untrusted(fp) => write!(f, "certificat du serveur inconnu ({fp})"),
            Failure::Changed { .. } => write!(f, "le certificat du serveur a changé"),
            Failure::Denied { reason, .. } => f.write_str(reason),
        }
    }
}

/// Vérification du certificat : empreinte retenue, ou autorité reconnue.
#[derive(Debug)]
struct Verifier {
    pin: Option<String>,
    webpki: Arc<WebPkiServerVerifier>,
    provider: Arc<CryptoProvider>,
    seen: Arc<Mutex<Option<String>>>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(&self, end_entity: &CertificateDer<'_>, intermediates: &[CertificateDer<'_>], server_name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fp = crate::client::fingerprint(end_entity.as_ref());
        *self.seen.lock().unwrap() = Some(fp.clone());
        if self.pin.as_deref() == Some(fp.as_str()) {
            return Ok(ServerCertVerified::assertion());
        }
        self.webpki.verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_config(pin: Option<String>, seen: Arc<Mutex<Option<String>>>) -> Result<Arc<rustls::ClientConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build().map_err(|e| anyhow!("racines TLS : {e}"))?;
    let verifier = Arc::new(Verifier { pin, webpki, provider: provider.clone(), seen });
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Ouvre le canal (TLS + WebSocket). Renvoie aussi l'empreinte vue.
pub async fn open(ep: &Endpoint, pin: Option<String>) -> std::result::Result<(Ws, String), Failure> {
    let seen = Arc::new(Mutex::new(None));
    let tls = tls_config(pin.clone(), seen.clone()).map_err(|e| Failure::Network(format!("{e:#}")))?;
    let connector = tokio_tungstenite::Connector::Rustls(tls);
    let mut cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    cfg.max_message_size = Some(64 << 20);
    cfg.max_frame_size = Some(64 << 20);
    let fut = tokio_tungstenite::connect_async_tls_with_config(ep.ws_url(), Some(cfg), true, Some(connector));
    match tokio::time::timeout(Duration::from_secs(12), fut).await {
        Ok(Ok((ws, _))) => {
            let fp = seen.lock().unwrap().clone().unwrap_or_default();
            Ok((ws, fp))
        }
        Ok(Err(e)) => {
            let fp = seen.lock().unwrap().clone();
            let text = e.to_string();
            match (fp, pin) {
                // Certificat vu mais refusé : inconnu, ou différent de celui retenu.
                (Some(seen), Some(expected)) if seen != expected && text.to_lowercase().contains("certificate") => Err(Failure::Changed { expected, seen }),
                (Some(seen), None) if text.to_lowercase().contains("certificate") => Err(Failure::Untrusted(seen)),
                _ => Err(Failure::Network(text)),
            }
        }
        Err(_) => Err(Failure::Network("délai dépassé".into())),
    }
}

/// Nom de ce client dans les sessions du serveur.
pub fn client_name() -> String {
    let host = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).ok().or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string())).unwrap_or_default();
    if host.is_empty() {
        "HomeSmart".into()
    } else {
        format!("HomeSmart ({host})")
    }
}

/// Ce qu'on présente au serveur.
pub enum Credentials {
    /// `code` : code de double authentification, quand le serveur l'a demandé.
    Password { user: String, password: String, remember: bool, code: Option<String> },
    Token(String),
}

/// Authentification sur un canal ouvert.
pub async fn authenticate(ws: &mut Ws, creds: &Credentials) -> std::result::Result<Welcome, Failure> {
    let msg = match creds {
        Credentials::Password { user, password, remember, code } => ClientMsg::Login { user: user.clone(), password: password.clone(), client: client_name(), remember: *remember, protocol: PROTOCOL, code: code.clone() },
        Credentials::Token(t) => ClientMsg::Resume { token: t.clone(), client: client_name(), protocol: PROTOCOL },
    };
    let text = serde_json::to_string(&msg).map_err(|e| Failure::Network(e.to_string()))?;
    ws.send(Message::Text(text.into())).await.map_err(|e| Failure::Network(e.to_string()))?;
    let reply = tokio::time::timeout(Duration::from_secs(20), ws.next()).await.map_err(|_| Failure::Network("pas de réponse du serveur".into()))?;
    match reply {
        Some(Ok(Message::Text(t))) => match serde_json::from_str::<ServerMsg>(&t) {
            Ok(ServerMsg::Welcome(w)) => Ok(w),
            Ok(ServerMsg::Denied { reason, retry_after_s, need_code }) => Err(Failure::Denied { reason, retry_after_s, need_code }),
            _ => Err(Failure::Network("réponse inattendue du serveur".into())),
        },
        Some(Ok(_)) => Err(Failure::Network("réponse inattendue du serveur".into())),
        Some(Err(e)) => Err(Failure::Network(e.to_string())),
        None => Err(Failure::Network("connexion fermée par le serveur".into())),
    }
}
