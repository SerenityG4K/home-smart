//! Liaison avec une clé radio : port série (USB) ou pont réseau (`tcp://adresse:port`).

use super::Protocol;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

/// Un flux d'octets avec la clé, quel que soit le branchement.
pub trait Port: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Port for T {}

/// Une clé branchée au serveur.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PortInfo {
    pub path: String,
    /// Nom donné par le fabricant, quand le système le connaît.
    #[serde(default)]
    pub name: String,
    /// Ce qu'elle est sans doute, d'après son nom.
    #[serde(default)]
    pub guess: Option<Protocol>,
}

/// Réglages d'ouverture à essayer : vitesse, et lignes DTR/RTS levées ou non. Selon la clé, ces
/// lignes ne servent à rien, commandent son redémarrage, ou l'autorisent à parler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub baud: u32,
    pub raised: bool,
}

pub fn is_network(path: &str) -> bool {
    path.starts_with("tcp://")
}

/// Vérifie ce que la personne a saisi, et le remet en forme.
pub fn clean(path: &str) -> Result<String> {
    let path = path.trim();
    if path.is_empty() {
        bail!("choisis la clé, ou écris son adresse");
    }
    if let Some(rest) = path.strip_prefix("tcp://").or_else(|| path.strip_prefix("socket://")) {
        let Some((host, port)) = rest.trim_end_matches('/').rsplit_once(':') else { bail!("il manque le port : tcp://adresse:6638 par exemple") };
        if host.is_empty() || port.parse::<u16>().map_or(true, |p| p == 0) {
            bail!("adresse illisible : tcp://192.168.1.20:6638 par exemple");
        }
        return Ok(format!("tcp://{host}:{port}"));
    }
    // Un port série, et rien d'autre : pas un fichier quelconque du serveur.
    let com = path.len() > 3 && path.is_char_boundary(3) && path[..3].eq_ignore_ascii_case("com") && path[3..].bytes().all(|b| b.is_ascii_digit());
    if cfg!(windows) && com {
        return Ok(path.to_ascii_uppercase());
    }
    if cfg!(not(windows)) && path.starts_with("/dev/") && !path.contains("..") {
        return Ok(path.to_string());
    }
    bail!("« {path} » n'est ni un port série ni une adresse tcp://")
}

pub async fn open(path: &str, line: Line) -> Result<Box<dyn Port>> {
    if let Some(addr) = path.strip_prefix("tcp://") {
        let s = tokio::time::timeout(Duration::from_secs(8), tokio::net::TcpStream::connect(addr)).await.context("le pont réseau ne répond pas")?.context("le pont réseau refuse la connexion")?;
        s.set_nodelay(true)?;
        return Ok(Box::new(s));
    }
    let port = serial2_tokio::SerialPort::open(path, line.baud).map_err(|e| {
        let why = match e.kind() {
            std::io::ErrorKind::NotFound => "la clé n'est pas branchée".to_string(),
            std::io::ErrorKind::PermissionDenied if cfg!(windows) => "la clé est déjà utilisée par un autre logiciel".into(),
            std::io::ErrorKind::PermissionDenied => "le serveur n'a pas le droit d'utiliser ce port (groupe « dialout »)".into(),
            _ => e.to_string(),
        };
        anyhow::anyhow!("{path} : {why}")
    })?;
    port.set_dtr(line.raised).ok();
    port.set_rts(line.raised).ok();
    Ok(Box::new(port))
}

/// Clés branchées au serveur.
pub fn list() -> Vec<PortInfo> {
    let mut out: Vec<PortInfo> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        // Ces noms-là ne changent pas quand on rebranche la clé, et disent ce qu'elle est.
        for e in std::fs::read_dir("/dev/serial/by-id").into_iter().flatten().flatten() {
            let path = e.path().to_string_lossy().into_owned();
            let name = e.file_name().to_string_lossy().trim_start_matches("usb-").replace('_', " ");
            out.push(PortInfo { guess: guess(&name), path, name });
        }
    }
    #[cfg(windows)]
    let names = windows_names();
    if out.is_empty() {
        for p in serial2_tokio::SerialPort::available_ports().unwrap_or_default() {
            let path = p.to_string_lossy().into_owned();
            // Ports de la carte mère et consoles : jamais une clé radio.
            if path.starts_with("/dev/ttyS") || path.starts_with("/dev/tty.") {
                continue;
            }
            #[cfg(windows)]
            let name = match names.iter().find(|(p, _)| p.eq_ignore_ascii_case(&path)) {
                Some((_, None)) => continue,
                Some((_, Some(n))) => n.clone(),
                None => String::new(),
            };
            #[cfg(not(windows))]
            let name = String::new();
            out.push(PortInfo { guess: guess(&name), path, name });
        }
    }
    out.sort_by_key(|p| (p.guess.is_none(), p.path.clone()));
    out
}

/// Ports série et nom de leur périphérique, d'après Windows ; sans nom : celui de la carte mère.
#[cfg(windows)]
fn windows_names() -> Vec<(String, Option<String>)> {
    use std::os::windows::process::CommandExt;
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_PnPEntity -Filter \"PNPClass='Ports'\" | ForEach-Object { $_.Name + '|' + $_.PNPDeviceID }";
    let Ok(o) = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script]).creation_flags(0x0800_0000).output() else { return Vec::new() };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let (name, id) = l.trim().split_once('|')?;
            let port = name.rsplit_once('(')?.1.trim_end_matches(')').to_string();
            Some((port, name.rsplit_once(" (").map(|n| n.0.to_string()).filter(|_| !id.starts_with("ACPI"))))
        })
        .collect()
}

/// Devine à quoi sert une clé d'après son nom.
fn guess(name: &str) -> Option<Protocol> {
    let n = name.to_lowercase();
    const ZIGBEE: [&str; 13] =
        ["zigbee", "skyconnect", "connect zbt", "slzb", "zbdongle", "cc2652", "cc1352", "cc2531", "ezsp", "zig-a-zig", "zzh", "sonoff", "itead"];
    // « ZST39 », « ZW090 » : noms des clés Zooz et Aeotec.
    const ZWAVE: [&str; 11] = ["z-wave", "zwave", "z-stick", "zst10", "zst39", "zw090", "zwa-2", "zwa002", "uzb", "zmeeuzb", "razberry"];
    if ZWAVE.iter().any(|w| n.contains(w)) {
        return Some(Protocol::Zwave);
    }
    ZIGBEE.iter().any(|w| n.contains(w)).then_some(Protocol::Zigbee)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ports_and_network_links_are_accepted() {
        assert_eq!(clean(" tcp://192.168.1.20:6638/ ").unwrap(), "tcp://192.168.1.20:6638");
        assert_eq!(clean("socket://pont.local:7638").unwrap(), "tcp://pont.local:7638");
        for bad in ["", "tcp://192.168.1.20", "tcp://:80", "tcp://a:0", "C:\\Windows\\win.ini", "/etc/passwd", "/dev/../etc/passwd", "COM", "comète"] {
            assert!(clean(bad).is_err(), "{bad}");
        }
        #[cfg(windows)]
        assert_eq!(clean("com12").unwrap(), "COM12");
        #[cfg(not(windows))]
        assert_eq!(clean("/dev/ttyUSB0").unwrap(), "/dev/ttyUSB0");
    }

    #[test]
    fn a_stick_is_recognised_by_its_name() {
        assert_eq!(guess("ITEAD SONOFF Zigbee 3.0 USB Dongle Plus V2"), Some(Protocol::Zigbee));
        assert_eq!(guess("Nabu Casa SkyConnect v1.0"), Some(Protocol::Zigbee));
        assert_eq!(guess("Nabu Casa ZWA-2"), Some(Protocol::Zwave));
        assert_eq!(guess("800 Z-Wave Stick"), Some(Protocol::Zwave));
        assert_eq!(guess("Silicon Labs CP210x USB to UART Bridge"), None);
    }
}
