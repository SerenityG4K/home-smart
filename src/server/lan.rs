//! Réseau de la maison : d'où vient vraiment une connexion.
//!
//! Être « à la maison » ouvre deux portes : admin/admin, et les comptes sans double
//! authentification. Une adresse privée ne suffit donc pas, car Internet arrive souvent avec une
//! adresse privée :
//! - une box qui réécrit l'adresse des connexions qu'elle redirige (ou qui « reboucle ») : elles
//!   arrivent toutes de la box ; Docker (`-p`) fait de même avec sa passerelle ;
//! - un proxy sur une autre machine (NAS, routeur) qui n'est pas déclaré dans les proxys de
//!   confiance : toutes les connexions arrivent de lui.
//!
//! Sont donc traitées comme venant d'Internet : la passerelle par défaut de la machine (la box, la
//! passerelle de Docker : jamais un client de la maison), et toute connexion qui porte des en-têtes
//! de proxy (`X-Forwarded-For`, `Forwarded`, `X-Real-IP`…) sans venir d'un proxy de confiance (son
//! vrai client est inconnu), ou qui vient d'un proxy de confiance sans que son `X-Forwarded-For` dise
//! lisiblement qui est le client (`http::client_of`).
//!
//! Reste un cas indétectable : un tunnel ou un relais, sur la machine elle-même ou sur une autre de la
//! maison, qui ne nomme pas son visiteur (connexions venues de 127.0.0.1 ou de cette machine). La
//! documentation le signale.

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Pourquoi une adresse privée est tout de même traitée comme Internet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outside {
    /// La passerelle par défaut (la box qui réécrit les adresses, Docker).
    Gateway,
    /// Un proxy qui n'est pas dans les proxys de confiance.
    UndeclaredProxy,
    /// Un proxy de confiance qui ne nomme pas son client.
    SilentProxy,
    /// La passerelle, déclarée proxy de confiance : ce qu'elle dit de son client ne prouve rien.
    GatewayProxy,
}

impl Outside {
    pub fn describe(self) -> &'static str {
        match self {
            Outside::Gateway => "la passerelle de ce réseau (box qui réécrit les adresses venues d'Internet, ou Docker)",
            Outside::UndeclaredProxy => "un proxy non déclaré (son vrai client est inconnu)",
            Outside::GatewayProxy => "la passerelle de ce réseau, déclarée proxy de confiance : un visiteur d'Internet peut arriver avec son adresse",
            Outside::SilentProxy => "un proxy de confiance qui ne donne pas l'adresse de son client (X-Forwarded-For absent ou illisible)",
        }
    }
}

/// Le réseau de la maison ? `relayed` : la connexion porte des en-têtes de proxy sans venir d'un
/// proxy de confiance. `Err` : adresse privée, mais traitée comme Internet (et pourquoi).
pub fn classify(ip: IpAddr, relayed: bool) -> Result<bool, Outside> {
    let ip = canonical(ip);
    if !super::auth::is_local(ip) {
        return Ok(false);
    }
    // La box d'abord : un visiteur qu'elle amène peut ajouter un en-tête de proxy, et la page
    // conseillerait alors de lui faire confiance.
    if !ip.is_loopback() && gateways().contains(&ip) {
        return Err(Outside::Gateway);
    }
    if relayed {
        return Err(Outside::UndeclaredProxy);
    }
    Ok(true)
}

/// Comme `classify`, en oui / non.
pub fn is_home(ip: IpAddr, relayed: bool) -> bool {
    classify(ip, relayed) == Ok(true)
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// Passerelles par défaut de la machine (IPv4 et IPv6), relues au plus toutes les 30 s (DHCP,
/// changement de réseau).
pub fn gateways() -> Vec<IpAddr> {
    static CACHE: Mutex<Option<(Instant, Vec<IpAddr>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((at, list)) = c.as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return list.clone();
        }
    }
    let list = read_gateways();
    *c = Some((Instant::now(), list.clone()));
    list
}

#[cfg(target_os = "linux")]
fn read_gateways() -> Vec<IpAddr> {
    let v4 = std::fs::read_to_string("/proc/net/route").map(|t| parse_route_v4(&t)).unwrap_or_default();
    let v6 = std::fs::read_to_string("/proc/net/ipv6_route").map(|t| parse_route_v6(&t)).unwrap_or_default();
    v4.into_iter().chain(v6).collect()
}

/// `/proc/net/route` : routes par défaut (destination et masque nuls, drapeau passerelle).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_route_v4(text: &str) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 8 || f[1] != "00000000" || f[7] != "00000000" {
            continue;
        }
        let (Ok(gw), Ok(flags)) = (u32::from_str_radix(f[2], 16), u16::from_str_radix(f[3], 16)) else { continue };
        // Le noyau écrit l'adresse (ordre réseau) comme un entier de la machine.
        let ip = IpAddr::from(gw.to_ne_bytes());
        if flags & 0x2 != 0 && gw != 0 && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// `/proc/net/ipv6_route` : routes par défaut (`::/0`) et leur routeur.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_route_v6(text: &str) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 || f[0].len() != 32 || f[0].chars().any(|c| c != '0') || f[1] != "00" {
            continue;
        }
        let Ok(bytes) = hex::decode(f[4]) else { continue };
        let Ok(b) = <[u8; 16]>::try_from(bytes) else { continue };
        let ip = IpAddr::from(b);
        if !ip.is_unspecified() && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

#[cfg(windows)]
fn read_gateways() -> Vec<IpAddr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIpForwardTable2, MIB_IPFORWARD_TABLE2};
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
    let mut out = Vec::new();
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY : la table est allouée par Windows, lue dans ses bornes, puis rendue par FreeMibTable.
    unsafe {
        if GetIpForwardTable2(AF_UNSPEC, &mut table) != 0 || table.is_null() {
            return out;
        }
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for row in rows {
            if row.DestinationPrefix.PrefixLength != 0 {
                continue;
            }
            let hop = &row.NextHop;
            let ip = match hop.si_family {
                AF_INET => IpAddr::from(hop.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()),
                AF_INET6 => IpAddr::from(hop.Ipv6.sin6_addr.u.Byte),
                _ => continue,
            };
            if !ip.is_unspecified() && !out.contains(&ip) {
                out.push(ip);
            }
        }
        FreeMibTable(table.cast());
    }
    out
}

#[cfg(not(any(target_os = "linux", windows)))]
fn read_gateways() -> Vec<IpAddr> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_route_tables() {
        let v4 = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                  eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                  eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n\
                  docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        let want: IpAddr = if cfg!(target_endian = "little") { "192.168.1.1".parse().unwrap() } else { "1.1.168.192".parse().unwrap() };
        assert_eq!(parse_route_v4(v4), vec![want]);
        let v6 = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 eth0\n\
                  fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001 eth0\n";
        assert_eq!(parse_route_v6(v6), vec!["fe80::1".parse::<IpAddr>().unwrap()]);
    }

    #[test]
    fn home_or_outside() {
        assert_eq!(classify("203.0.113.5".parse().unwrap(), false), Ok(false));
        assert_eq!(classify("127.0.0.1".parse().unwrap(), false), Ok(true));
        assert_eq!(classify("192.168.1.20".parse().unwrap(), true), Err(Outside::UndeclaredProxy));
        assert_eq!(classify("::ffff:192.168.1.20".parse().unwrap(), true), Err(Outside::UndeclaredProxy));
        // La passerelle de cette machine (s'il y en a une) n'est jamais la maison.
        for gw in gateways() {
            if super::super::auth::is_local(gw) {
                assert_eq!(classify(gw, false), Err(Outside::Gateway), "{gw}");
            }
        }
    }
}
