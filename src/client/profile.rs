//! Profil du client : adresse du serveur, empreintes de certificat retenues, identifiant, et
//! jeton de session (chiffré au repos par `protect`). Rangé à part des données du serveur :
//! `%APPDATA%\HomeSmart\client\` (Windows), `~/.config/homesmart/client/` (Linux).

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

const TOKEN_AS: &str = "client-token";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Profile {
    /// Adresse du serveur (`https://192.168.1.10:8130`, `https://maison.exemple.fr`).
    #[serde(default = "default_server")]
    pub server: String,
    #[serde(default)]
    pub user: String,
    /// Empreinte du certificat acceptée pour chaque serveur (« hôte:port »).
    #[serde(default)]
    pub pins: BTreeMap<String, String>,
    /// Garder la session d'un lancement à l'autre.
    #[serde(default = "yes")]
    pub remember: bool,
    /// Taille du texte sur ce poste (1 = normale) : elle dépend de l'écran, pas du serveur.
    #[serde(default = "one")]
    pub text_scale: f32,
}

fn default_server() -> String {
    format!("https://127.0.0.1:{}", crate::api::DEFAULT_PORT)
}

fn yes() -> bool {
    true
}

fn one() -> f32 {
    1.0
}

impl Default for Profile {
    fn default() -> Self {
        Profile { server: default_server(), user: String::new(), pins: BTreeMap::new(), remember: true, text_scale: one() }
    }
}

/// Dossier du client : `HOMESMART_CLIENT_DIR`, sinon `client/` à côté de la configuration habituelle.
pub fn dir() -> PathBuf {
    if let Some(p) = std::env::var_os("HOMESMART_CLIENT_DIR").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    crate::config::default_path().parent().map(|p| p.join("client")).unwrap_or_else(|| PathBuf::from("client"))
}

impl Profile {
    pub fn load() -> Profile {
        std::fs::read_to_string(dir().join("profile.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let d = dir();
        std::fs::create_dir_all(&d)?;
        crate::protect::write_private(&d.join("profile.json"), serde_json::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }

    pub fn pin_for(&self, server: &str) -> Option<String> {
        endpoint(server).ok().and_then(|e| self.pins.get(&e.key()).cloned())
    }
}

/// Jeton de session gardé (chiffré), s'il y en a un.
pub fn load_token() -> Option<String> {
    crate::protect::read_file(&dir().join("session.json"), TOKEN_AS).ok().flatten().and_then(|(b, _)| String::from_utf8(b).ok()).filter(|t| !t.is_empty())
}

pub fn save_token(token: &str) {
    let path = dir().join("session.json");
    if token.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    if let Err(e) = crate::protect::write_file(&path, TOKEN_AS, token.as_bytes()) {
        tracing::warn!("jeton de session non gardé : {e:#}");
    }
}

/// Adresse du serveur décomposée.
#[derive(Clone, Debug, PartialEq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    pub fn key(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn ws_url(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("wss://{host}:{}{}", self.port, crate::api::WS_PATH)
    }

    /// Le serveur est sur cette machine.
    pub fn is_loopback(&self) -> bool {
        self.host == "localhost" || self.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

/// `https://hôte[:port][/…]`, `hôte[:port]` : HTTPS seulement (http:// refusé).
pub fn endpoint(server: &str) -> Result<Endpoint> {
    let s = server.trim();
    if s.starts_with("http://") || s.starts_with("ws://") {
        bail!("HTTPS seulement : le serveur HomeSmart refuse les connexions en clair");
    }
    let with_scheme = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let url = url::Url::parse(&with_scheme).map_err(|e| anyhow::anyhow!("adresse du serveur invalide : {e}"))?;
    if !matches!(url.scheme(), "https" | "wss") {
        bail!("HTTPS seulement");
    }
    let host = url.host_str().ok_or_else(|| anyhow::anyhow!("adresse du serveur sans nom d'hôte"))?.trim_matches(|c| c == '[' || c == ']').to_string();
    // Port donné, sinon 443 avec « https:// » (derrière un proxy), sinon celui du serveur HomeSmart.
    let port = url.port().unwrap_or(if s.contains("://") { 443 } else { crate::api::DEFAULT_PORT });
    Ok(Endpoint { host, port })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_profiles_still_load() {
        // Un profil écrit avant le réglage de la taille du texte : taille normale.
        let p: Profile = serde_json::from_str(r#"{"server":"https://192.168.1.10:8130","user":"admin","pins":{},"remember":false}"#).unwrap();
        assert_eq!((p.text_scale, p.remember), (1.0, false));
        let p = Profile { text_scale: 1.15, ..p };
        assert_eq!(serde_json::from_str::<Profile>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
    }

    #[test]
    fn server_addresses() {
        assert_eq!(endpoint("192.168.1.10").unwrap(), Endpoint { host: "192.168.1.10".into(), port: 8130 });
        assert_eq!(endpoint("https://maison.exemple.fr").unwrap(), Endpoint { host: "maison.exemple.fr".into(), port: 443 });
        assert_eq!(endpoint("https://maison.exemple.fr:8443/").unwrap().port, 8443);
        assert_eq!(endpoint("https://[::1]:8130").unwrap(), Endpoint { host: "::1".into(), port: 8130 });
        assert_eq!(endpoint("https://[::1]:8130").unwrap().ws_url(), "wss://[::1]:8130/api/ws");
        assert!(endpoint("http://192.168.1.10:8130").is_err());
        assert!(endpoint("https://127.0.0.1:8130").unwrap().is_loopback());
        assert!(!endpoint("192.168.1.10").unwrap().is_loopback());
    }
}
