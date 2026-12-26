//! Une connexion à un serveur MQTT : adresse, chiffrement, mot de passe, messages dans les deux sens.

use super::wire::{Codec, Connect, Packet, Publish, MAX};
use crate::native::port::Port;
use anyhow::{anyhow, bail, Context, Result};
use futures::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::codec::Framed;

const KEEP_ALIVE: Duration = Duration::from_secs(30);
const HELLO: Duration = Duration::from_secs(10);

/// L'adresse d'un serveur.
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub tls: bool,
    pub host: String,
    pub port: u16,
}

impl Address {
    /// `192.168.1.20`, `mqtt://192.168.1.20:1883`, `mqtts://mqtt.exemple.fr`.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let text = if text.contains("://") { text.to_string() } else { format!("mqtt://{text}") };
        let u = url::Url::parse(&text).map_err(|_| anyhow!("adresse illisible : 192.168.1.20 par exemple"))?;
        let tls = match u.scheme() {
            "mqtt" | "tcp" => false,
            "mqtts" | "ssl" => true,
            s => bail!("« {s}:// » n'est pas une adresse MQTT : mqtt://192.168.1.20 ou mqtts://…"),
        };
        if !u.username().is_empty() || u.password().is_some() {
            bail!("écris l'utilisateur et le mot de passe dans leurs champs, pas dans l'adresse");
        }
        let host = u.host_str().filter(|h| !h.is_empty()).ok_or_else(|| anyhow!("il manque l'adresse du serveur"))?;
        Ok(Address { tls, host: host.trim_matches(['[', ']']).to_string(), port: u.port().unwrap_or(if tls { 8883 } else { 1883 }) })
    }

    pub fn text(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("mqtt{}://{host}:{}", if self.tls { "s" } else { "" }, self.port)
    }
}

/// Ouvre la connexion. Rend aussi l'empreinte du certificat, si elle est nouvelle : le premier
/// certificat vu est retenu (`pin`), un autre est ensuite refusé.
pub async fn dial(a: &Address, pin: Option<&str>) -> Result<(Box<dyn Port>, Option<String>)> {
    let s = tokio::time::timeout(Duration::from_secs(8), tokio::net::TcpStream::connect((a.host.as_str(), a.port)))
        .await
        .map_err(|_| anyhow!("le serveur MQTT ne répond pas"))?
        .context("le serveur MQTT est injoignable")?;
    s.set_nodelay(true)?;
    if !a.tls {
        return Ok((Box::new(s), None));
    }
    tls::wrap(s, &a.host, pin).await
}

#[cfg(feature = "server")]
mod tls {
    use super::*;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::client::WebPkiServerVerifier;
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use sha2::{Digest, Sha256};
    use std::sync::{Arc, Mutex};

    /// Autorité reconnue, ou certificat retenu la première fois (serveurs faits maison).
    #[derive(Debug)]
    struct Verifier {
        pin: Option<String>,
        webpki: Arc<WebPkiServerVerifier>,
        provider: Arc<CryptoProvider>,
        /// Empreinte vue, et si elle est à retenir.
        seen: Arc<Mutex<Option<String>>>,
    }

    impl ServerCertVerifier for Verifier {
        fn verify_server_cert(&self, cert: &CertificateDer<'_>, chain: &[CertificateDer<'_>], name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> std::result::Result<ServerCertVerified, rustls::Error> {
            if self.webpki.verify_server_cert(cert, chain, name, ocsp, now).is_ok() {
                return Ok(ServerCertVerified::assertion());
            }
            let fp = hex::encode(Sha256::digest(cert.as_ref()));
            match &self.pin {
                Some(p) if *p == fp => Ok(ServerCertVerified::assertion()),
                Some(_) => Err(rustls::Error::General("certificat différent".into())),
                None => {
                    *self.seen.lock().unwrap() = Some(fp);
                    Ok(ServerCertVerified::assertion())
                }
            }
        }

        fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
        }

        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.provider.signature_verification_algorithms.supported_schemes()
        }
    }

    pub async fn wrap(s: tokio::net::TcpStream, host: &str, pin: Option<&str>) -> Result<(Box<dyn Port>, Option<String>)> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build()?;
        let seen = Arc::new(Mutex::new(None));
        let verifier = Arc::new(Verifier { pin: pin.map(str::to_string), webpki, provider: provider.clone(), seen: seen.clone() });
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let name = ServerName::try_from(host.to_string()).context("adresse du serveur MQTT")?;
        let c = tokio_rustls::TlsConnector::from(Arc::new(cfg));
        let s = tokio::time::timeout(HELLO, c.connect(name, s)).await.map_err(|_| anyhow!("le serveur MQTT ne répond pas"))?.map_err(|e| {
            if e.to_string().contains("certificat différent") {
                anyhow!("le certificat du serveur MQTT a changé. Si c'est voulu, retire MQTT de HomeSmart puis ajoute-le de nouveau")
            } else {
                anyhow!("connexion chiffrée refusée : {e}")
            }
        })?;
        let new = seen.lock().unwrap().take();
        Ok((Box::new(s), new))
    }
}

#[cfg(not(feature = "server"))]
mod tls {
    use super::*;

    pub async fn wrap(_: tokio::net::TcpStream, _: &str, _: Option<&str>) -> Result<(Box<dyn Port>, Option<String>)> {
        bail!("les connexions MQTT chiffrées passent par le serveur HomeSmart")
    }
}

/// Une connexion ouverte. `heard` se termine quand elle est perdue.
pub struct Link {
    tx: mpsc::UnboundedSender<Packet>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Link {
    pub async fn open(port: Box<dyn Port>, client: &str, user: &str, password: &str) -> Result<(Link, mpsc::UnboundedReceiver<Publish>)> {
        let mut io = Framed::new(port, Codec { max: MAX });
        let some = |s: &str| Some(s.to_string()).filter(|s| !s.is_empty());
        let hello = Connect { client: client.into(), level: 4, clean: true, keep_alive: KEEP_ALIVE.as_secs() as u16, user: some(user), password: some(password).map(String::into_bytes), will: None };
        io.send(Packet::Connect(Box::new(hello))).await?;
        match tokio::time::timeout(HELLO, io.next()).await {
            Ok(Some(Ok(Packet::ConnAck { code: 0, .. }))) => {}
            Ok(Some(Ok(Packet::ConnAck { code: 4 | 5, .. }))) => bail!("le serveur MQTT refuse l'utilisateur ou le mot de passe"),
            Ok(Some(Ok(Packet::ConnAck { code, .. }))) => bail!("le serveur MQTT refuse la connexion (code {code})"),
            Ok(_) => bail!("ce qui répond à cette adresse ne parle pas MQTT"),
            Err(_) => bail!("le serveur MQTT ne répond pas"),
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<Packet>();
        let (heard, out) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut beat = tokio::time::interval(KEEP_ALIVE / 2);
            beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut alive = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    p = rx.recv() => {
                        let Some(p) = p else { return };
                        let last = p == Packet::Disconnect;
                        if io.send(p).await.is_err() || last { return }
                    }
                    p = io.next() => {
                        let Some(Ok(p)) = p else { return };
                        alive = tokio::time::Instant::now();
                        let (qos, id) = match &p {
                            Packet::Publish(p) => (p.qos, p.id),
                            Packet::PubRel(id) => (3, *id),
                            _ => (0, 0),
                        };
                        if let Packet::Publish(p) = p {
                            if heard.send(p).is_err() { return }
                        }
                        let reply = match qos {
                            1 => Packet::PubAck(id),
                            2 => Packet::PubRec(id),
                            3 => Packet::PubComp(id),
                            _ => continue,
                        };
                        if io.send(reply).await.is_err() { return }
                    }
                    _ = beat.tick() => {
                        if alive.elapsed() > KEEP_ALIVE * 2 || io.send(Packet::PingReq).await.is_err() { return }
                    }
                }
            }
        });
        Ok((Link { tx, task }, out))
    }

    fn send(&self, p: Packet) -> Result<()> {
        self.tx.send(p).map_err(|_| anyhow!("la connexion au serveur MQTT est perdue"))
    }

    pub fn subscribe(&self, filters: impl IntoIterator<Item = String>) -> Result<()> {
        let filters: Vec<(String, u8)> = filters.into_iter().map(|f| (f, 1)).collect();
        for part in filters.chunks(50) {
            self.send(Packet::Subscribe { id: 1, filters: part.to_vec() })?;
        }
        Ok(())
    }

    pub fn publish(&self, topic: &str, payload: impl Into<Vec<u8>>, qos: u8, retain: bool) -> Result<()> {
        // Un accusé du serveur ne dit pas que l'appareil a obéi : « au moins une fois » suffit.
        let qos = qos.min(1);
        self.send(Packet::Publish(Publish { topic: topic.into(), payload: payload.into(), qos, retain, dup: false, id: u16::from(qos) }))
    }

    /// Prévient le serveur et ferme.
    pub async fn close(mut self) {
        let _ = self.send(Packet::Disconnect);
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.task).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_as_people_write_them() {
        for (text, want) in [("192.168.1.20", "mqtt://192.168.1.20:1883"), (" mqtts://mqtt.exemple.fr ", "mqtts://mqtt.exemple.fr:8883"), ("tcp://nas:1884", "mqtt://nas:1884"), ("mqtt://[fd00::1]", "mqtt://[fd00::1]:1883")] {
            assert_eq!(Address::parse(text).unwrap().text(), want);
        }
        for bad in ["", "http://nas", "mqtt://moi:secret@nas", "mqtt://"] {
            assert!(Address::parse(bad).is_err(), "{bad}");
        }
    }
}
