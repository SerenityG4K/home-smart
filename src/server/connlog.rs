//! Journal des connexions au serveur : connexions réussies ou refusées, déconnexions, sessions
//! révoquées, tentatives en HTTP clair…
//!
//! Une ligne par événement dans `connections.log` (rotation par logrotate sous Linux), aussi
//! envoyée à journald (via `tracing`), et les dernières gardées en mémoire pour la page Sécurité
//! du client et la page web. Format pensé pour fail2ban, l'adresse juste après l'événement :
//!
//! ```text
//! 2026-12-01T10:22:33+01:00 LOGIN_FAILED ip=203.0.113.5 user="admin" client="HomeSmart (Bureau)" via=127.0.0.1 session=- detail="mot de passe incorrect"
//! ```

pub use crate::server_types::{ConnEvent, ConnFilter, ConnRecord};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Lignes gardées en mémoire.
const MEMORY: usize = 5000;
/// Lignes relues au démarrage.
const RELOAD: usize = 2000;

/// Ouvre le fichier en ajout, le crée au besoin.
fn append_to(p: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o640);
    options.open(p)
}

pub struct ConnLog {
    file: Option<PathBuf>,
    recent: Mutex<VecDeque<ConnRecord>>,
}

impl ConnLog {
    /// `file` : `None` pour ne rien écrire (essais).
    pub fn open(file: Option<PathBuf>) -> ConnLog {
        let mut recent = VecDeque::new();
        if let Some(p) = &file {
            for r in read_tail(p, RELOAD) {
                recent.push_back(r);
            }
            // Créé dès le démarrage : fail2ban refuse de démarrer (toutes ses prisons, ssh
            // compris) si le fichier d'une prison n'existe pas encore.
            if let Err(e) = append_to(p) {
                tracing::error!("journal des connexions ({}) : {e}", p.display());
            }
        }
        ConnLog { file, recent: Mutex::new(recent) }
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    pub fn record(&self, r: ConnRecord) {
        let line = r.line();
        if r.event.is_failure() {
            tracing::warn!(target: "homesmart::connexions", "{line}");
        } else {
            tracing::info!(target: "homesmart::connexions", "{line}");
        }
        if let Some(p) = &self.file {
            match append_to(p).and_then(|mut f| f.write_all(format!("{line}\n").as_bytes())) {
                Ok(()) => {}
                Err(e) => tracing::error!("journal des connexions ({}) : {e}", p.display()),
            }
        }
        let mut recent = self.recent.lock().unwrap();
        recent.push_back(r);
        while recent.len() > MEMORY {
            recent.pop_front();
        }
    }

    /// Les plus récents d'abord.
    pub fn query(&self, f: &ConnFilter) -> Vec<ConnRecord> {
        let limit = if f.limit == 0 { 500 } else { f.limit.min(MEMORY) };
        let user = f.user.trim().to_lowercase();
        let ip = f.ip.trim();
        self.recent
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter(|r| !f.failures_only || r.event.is_failure())
            .filter(|r| user.is_empty() || r.user.to_lowercase().contains(&user))
            .filter(|r| ip.is_empty() || r.ip.contains(ip))
            .take(limit)
            .cloned()
            .collect()
    }
}

/// Dernières lignes lisibles d'un fichier (le reste est ignoré).
fn read_tail(path: &Path, n: usize) -> Vec<ConnRecord> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].iter().filter_map(|l| ConnRecord::parse(l)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_round_trip_and_no_injection() {
        let r = ConnRecord::new(ConnEvent::LoginFailed, "203.0.113.5".parse().unwrap())
            .user("ad\"min\nLOGIN_OK ip=1.2.3.4")
            .client("HomeSmart (Bureau)")
            .via(Some("127.0.0.1".parse().unwrap()))
            .detail("mot de passe incorrect");
        let line = r.line();
        assert!(!line.contains('\n'), "{line}");
        assert!(line.contains(" LOGIN_FAILED ip=203.0.113.5 user=\"ad'min LOGIN_OK ip=1.2.3.4\""), "{line}");
        let back = ConnRecord::parse(&line).unwrap();
        assert_eq!(back.event, ConnEvent::LoginFailed);
        assert_eq!(back.ip, "203.0.113.5");
        assert_eq!(back.client, "HomeSmart (Bureau)");
        assert_eq!(back.via, "127.0.0.1");
        assert_eq!(back.session, "");
        assert_eq!(back.detail, "mot de passe incorrect");
    }

    /// Le filtre fail2ban fourni (`deploy/linux/fail2ban/homesmart.conf`) attrape les échecs, et
    /// seulement eux.
    #[test]
    fn fail2ban_regex_matches_failures_only() {
        // Expression du filtre, <HOST> remplacé comme le fait fail2ban.
        let filter = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/linux/fail2ban/filter.d/homesmart.conf")).unwrap();
        let failregex = filter.lines().find_map(|l| l.trim().strip_prefix("failregex =")).unwrap().trim().to_string();
        let re = failregex.replace("<HOST>", r"(?P<host>[0-9a-fA-F:.]+)");
        let ok = ConnRecord::new(ConnEvent::LoginOk, "198.51.100.7".parse().unwrap()).user("admin").line();
        let bad = ConnRecord::new(ConnEvent::LoginFailed, "198.51.100.7".parse().unwrap()).user("admin").line();
        let blocked = ConnRecord::new(ConnEvent::Blocked, "2001:db8::1".parse().unwrap()).line();
        let throttled = ConnRecord::new(ConnEvent::Throttled, "203.0.113.9".parse().unwrap()).user("admin").line();
        let found = |line: &str| -> Option<String> { simple_match(&re, line) };
        assert_eq!(found(&bad).as_deref(), Some("198.51.100.7"));
        assert_eq!(found(&blocked).as_deref(), Some("2001:db8::1"));
        assert_eq!(found(&throttled).as_deref(), Some("203.0.113.9"), "un robot qui n'attend pas");
        assert_eq!(found(&ok), None);
    }

    /// Mini-interprète pour l'expression du filtre : `^\S+ (?:A|B|C) ip=(?P<host>…)\b`.
    fn simple_match(re: &str, line: &str) -> Option<String> {
        let alts = re.split("(?:").nth(1)?.split(')').next()?;
        let (_, rest) = line.split_once(' ')?;
        let (event, rest) = rest.split_once(' ')?;
        if !alts.split('|').any(|a| a == event) {
            return None;
        }
        let host = rest.strip_prefix("ip=")?.split(' ').next()?;
        Some(host.to_string())
    }

    #[test]
    fn query_filters_and_reloads() {
        let dir = std::env::temp_dir().join(format!("hs-connlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("connections.log");
        let log = ConnLog::open(Some(path.clone()));
        log.record(ConnRecord::new(ConnEvent::LoginOk, "192.168.1.20".parse().unwrap()).user("admin"));
        log.record(ConnRecord::new(ConnEvent::LoginFailed, "203.0.113.5".parse().unwrap()).user("bob"));
        assert_eq!(log.query(&ConnFilter::default()).len(), 2);
        let fails = log.query(&ConnFilter { failures_only: true, ..Default::default() });
        assert_eq!(fails.len(), 1);
        assert_eq!(fails[0].user, "bob");
        assert_eq!(log.query(&ConnFilter { ip: "192.168".into(), ..Default::default() })[0].user, "admin");
        let again = ConnLog::open(Some(path));
        assert_eq!(again.query(&ConnFilter::default()).len(), 2, "relu au démarrage");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
