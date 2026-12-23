//! Freebox simulée (démo et essais) : un petit serveur HTTP sur `127.0.0.1` qui parle l'API de
//! Freebox OS, avec les mêmes refus que la vraie (demande à accepter, défi HMAC, permissions).

use super::answer_to;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Port de la Freebox de la démo (0 : aucune). L'association lancée depuis la démo lui parle à elle,
/// jamais à la vraie box.
static DEMO_PORT: AtomicU16 = AtomicU16::new(0);

pub fn demo_port() -> Option<u16> {
    Some(DEMO_PORT.load(Ordering::Relaxed)).filter(|p| *p != 0)
}

#[derive(Clone, Copy)]
pub struct Options {
    /// La demande est acceptée d'elle-même après ce délai (`None` : il faut appeler `press`).
    pub grant_after: Option<Duration>,
    /// Permission de modifier les réglages, donnée d'avance.
    pub settings_right: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { grant_after: Some(Duration::from_secs(4)), settings_right: false }
    }
}

struct App {
    token: String,
    track: i64,
    asked: Instant,
    status: &'static str,
}

pub struct State {
    apps: Vec<App>,
    pub sessions: HashSet<String>,
    challenge: String,
    serial: u64,
    pub settings_right: bool,
    grant_after: Option<Duration>,
    pub wifi: bool,
    pub reboots: u32,
    /// Mode bridge : la box ne connaît plus les appareils.
    pub bridge: bool,
    /// Ne répond plus (débranchée, en plein redémarrage).
    pub down: bool,
    /// Connexion à Internet établie.
    pub internet: bool,
    started: Instant,
    calls_read: bool,
    /// Appareils arrivés pendant l'essai : (adresse MAC, nom).
    pub newcomers: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct Sim {
    pub port: u16,
    state: Arc<Mutex<State>>,
}

impl Sim {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Réponse donnée sur l'écran de la box, à toutes les demandes en attente.
    pub fn press(&self, accept: bool) {
        for a in self.state().apps.iter_mut().filter(|a| a.status == "pending") {
            a.status = if accept { "granted" } else { "denied" };
        }
    }

    /// Jeton déjà accepté.
    pub fn grant(&self) -> String {
        self.state().ask("granted").0
    }

    /// Toutes les applications retirées dans Freebox OS.
    pub fn revoke(&self) {
        let mut s = self.state();
        s.apps.clear();
        s.sessions.clear();
    }
}

impl State {
    fn random(&mut self) -> String {
        self.serial += 1;
        // Imprévisible sans importance ici ; seulement différent à chaque fois.
        hex::encode(ring::digest::digest(&ring::digest::SHA256, format!("{:?}{}", self.started, self.serial).as_bytes()).as_ref())[..32].to_string()
    }

    fn ask(&mut self, status: &'static str) -> (String, i64) {
        let (token, track) = (self.random(), self.serial as i64);
        self.apps.push(App { token: token.clone(), track, asked: Instant::now(), status });
        (token, track)
    }
}

pub async fn start(o: Options) -> Result<Sim> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let state = State {
        apps: Vec::new(),
        sessions: HashSet::new(),
        challenge: String::new(),
        serial: port as u64 * 1000,
        settings_right: o.settings_right,
        grant_after: o.grant_after,
        wifi: true,
        reboots: 0,
        bridge: false,
        down: false,
        internet: true,
        started: Instant::now(),
        calls_read: false,
        newcomers: Vec::new(),
    };
    let sim = Sim { port, state: Arc::new(Mutex::new(state)) };
    let s = sim.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let s = s.clone();
            tokio::spawn(async move {
                let _ = serve(sock, s).await;
            });
        }
    });
    Ok(sim)
}

/// Freebox de la démo : déjà associée, tous les droits donnés. Renvoie sa configuration.
pub async fn start_demo() -> Result<super::FreeboxConfig> {
    let sim = start(Options { settings_right: true, ..Default::default() }).await?;
    DEMO_PORT.store(sim.port, Ordering::Relaxed);
    Ok(super::FreeboxConfig { model: None, sim_port: Some(sim.port), token: sim.grant() })
}

async fn serve(sock: TcpStream, sim: Sim) -> Result<()> {
    let (rd, mut wr) = sock.into_split();
    let mut rd = BufReader::new(rd);
    loop {
        let mut line = String::new();
        if rd.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let mut parts = line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
        let (mut len, mut session) = (0usize, String::new());
        loop {
            let mut h = String::new();
            rd.read_line(&mut h).await?;
            if h.trim_end().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                match k.trim().to_lowercase().as_str() {
                    "content-length" => len = v.trim().parse().unwrap_or(0),
                    "x-fbx-app-auth" => session = v.trim().to_string(),
                    _ => {}
                }
            }
        }
        let mut body = vec![0u8; len.min(1 << 16)];
        rd.read_exact(&mut body).await?;
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if sim.state().down {
            return Ok(());
        }
        let answer = if path == "/api_version" {
            json!({ "box_model_name": "Freebox v9 (r1)", "api_base_url": "/api/", "https_port": 0, "device_name": "Freebox Server", "https_available": true, "box_model": "fbxgw9-r1/full", "api_domain": "exemple.fbxos.fr", "uid": "0", "api_version": "16.1", "device_type": "FreeboxServer9,1" })
        } else {
            match route(&mut sim.state(), &method, path.strip_prefix("/api/v16").unwrap_or("?"), &body, &session) {
                Ok(r) => json!({ "success": true, "result": r }),
                Err(code) => json!({ "success": false, "error_code": code, "msg": "Refusé par la Freebox simulée" }),
            }
        };
        let status = match answer["error_code"].as_str() {
            None => "200 OK",
            Some("noent") => "404 Not Found",
            Some(_) => "403 Forbidden",
        };
        let text = answer.to_string();
        wr.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{text}", text.len()).as_bytes()).await?;
    }
}

fn route(s: &mut State, method: &str, path: &str, body: &Value, session: &str) -> Result<Value, &'static str> {
    if let Some(d) = s.grant_after {
        for a in s.apps.iter_mut().filter(|a| a.status == "pending" && a.asked.elapsed() >= d) {
            a.status = "granted";
        }
    }
    // Sans session : association et ouverture de session.
    match (method, path) {
        ("POST", "/login/authorize/") => {
            let (app_token, track_id) = s.ask("pending");
            return Ok(json!({ "app_token": app_token, "track_id": track_id }));
        }
        ("GET", p) if p.starts_with("/login/authorize/") => {
            let track = p.trim_start_matches("/login/authorize/").parse::<i64>().unwrap_or(-1);
            let status = s.apps.iter().find(|a| a.track == track).map(|a| a.status).unwrap_or("unknown");
            return Ok(json!({ "status": status, "challenge": "" }));
        }
        ("GET", "/login/") => {
            s.challenge = s.random();
            return Ok(json!({ "logged_in": s.sessions.contains(session), "challenge": s.challenge }));
        }
        ("POST", "/login/session/") => {
            let answer = body["password"].as_str().unwrap_or("");
            let status = s.apps.iter().find(|a| answer_to(&a.token, &s.challenge) == answer).map(|a| a.status);
            return match status {
                Some("granted") => {
                    let t = s.random();
                    s.sessions.insert(t.clone());
                    Ok(json!({ "session_token": t, "challenge": s.challenge, "permissions": { "settings": s.settings_right, "calls": true, "contacts": true, "downloader": false } }))
                }
                Some("pending") => Err("pending_token"),
                _ => Err("invalid_token"),
            };
        }
        _ => {}
    }
    if !s.sessions.contains(session) {
        return Err("auth_required");
    }
    let settings = if s.settings_right { Ok(()) } else { Err("insufficient_rights") };
    let now = chrono::Utc::now().timestamp();
    match (method, path) {
        ("POST", "/login/logout/") => {
            s.sessions.remove(session);
            Ok(Value::Null)
        }
        ("GET", "/connection/") => Ok(connection(s)),
        ("GET", "/system/") => Ok(json!({
            "mac": "00:00:5E:00:53:01", "serial": "000000X000000000", "firmware_version": "4.9.3", "board_name": "fbxgw9r", "box_authenticated": true, "disk_status": "active",
            "uptime": "12 jours", "uptime_val": 12 * 86_400 + 3 * 3600 + s.started.elapsed().as_secs(),
            "model_info": { "name": "fbxgw9-r1/full", "pretty_name": "Freebox v9 (r1)", "has_home_automation": false },
            "sensors": [
                { "id": "cpu_ap", "name": "Température CPU", "value": 61 }, { "id": "t1", "name": "Température 1", "value": 47 }, { "id": "t2", "name": "Température 2", "value": 44 }
            ],
            "fans": [{ "id": "main", "name": "Ventilateur 1", "value": 1180 }]
        })),
        ("POST", "/system/reboot/") => {
            settings?;
            s.reboots += 1;
            Ok(Value::Null)
        }
        ("GET", "/wifi/config/") => Ok(json!({ "enabled": s.wifi, "mac_filter_state": "disabled" })),
        ("PUT", "/wifi/config/") => {
            settings?;
            s.wifi = body["enabled"].as_bool().ok_or("inval")?;
            Ok(json!({ "enabled": s.wifi, "mac_filter_state": "disabled" }))
        }
        ("GET", "/wifi/state/") => Ok(json!({ "state": if s.wifi { "enabled" } else { "disabled" }, "expected_phys": [] })),
        ("GET", "/storage/disk/") => Ok(json!([{
            "id": 0, "type": "nvme", "state": "enabled", "model": "SSD 1 To", "temp": 41, "total_bytes": 1_000_204_886_016u64,
            "partitions": [{ "id": 1, "label": "Freebox", "state": "mounted", "total_bytes": 984_373_075_968u64, "used_bytes": 412_316_860_416u64, "free_bytes": 572_056_215_552u64 }]
        }])),
        ("GET", "/lan/browser/interfaces/") if s.bridge => Err("nodev"),
        ("GET", "/lan/browser/interfaces/") => Ok(json!([{ "name": "pub", "host_count": 14 + s.newcomers.len() }, { "name": "wifiguest", "host_count": 0 }])),
        ("GET", "/lan/browser/pub/") => Ok(hosts(s, now)),
        ("GET", "/call/log/") => Ok(calls(s, now)),
        ("POST", "/call/log/mark_all_as_read/") => {
            s.calls_read = true;
            Ok(Value::Null)
        }
        _ => Err("noent"),
    }
}

/// Connexion fibre, au trafic d'une soirée ordinaire (vidéo par paquets, petits pics d'envoi).
fn connection(s: &State) -> Value {
    if !s.internet {
        return json!({ "state": "down", "type": "ethernet", "media": "ftth", "rate_down": 0, "rate_up": 0, "bandwidth_down": 0, "bandwidth_up": 0, "bytes_down": 0, "bytes_up": 0 });
    }
    let t = s.started.elapsed().as_secs_f64();
    let wave = |p: f64, k: f64| ((t / p + k).sin() * 0.5 + 0.5).powi(3);
    let down = 0.6e6 + 9.5e6 * wave(19.0, 0.4) + 3.2e6 * wave(7.3, 1.9);
    let up = 0.12e6 + 1.6e6 * wave(31.0, 2.2) + 0.3e6 * wave(5.1, 0.0);
    json!({
        "state": "up", "type": "ethernet", "media": "ftth", "ipv4": "203.0.113.24", "ipv6": "2001:db8:42::1", "ipv4_port_range": [0, 65535],
        "rate_down": down as u64, "rate_up": up as u64, "bandwidth_down": 8_000_000_000u64, "bandwidth_up": 8_000_000_000u64,
        "bytes_down": 318_000_000_000u64 + (t * 5e6) as u64, "bytes_up": 41_000_000_000u64 + (t * 4e5) as u64
    })
}

fn hosts(s: &State, now: i64) -> Value {
    // (nom, type, fabricant, connecté, absent depuis en heures). Adresses MAC et IP de documentation.
    let list = [
        ("PC du bureau", "workstation", "ASUSTek", true, 0),
        ("Freebox Player", "freebox_player", "Freebox SAS", true, 0),
        ("Téléphone de Léa", "smartphone", "Apple, Inc.", true, 0),
        ("Prise chauffage", "outlet", "Tuya Smart", true, 0),
        ("Prise TV", "outlet", "Tuya Smart", true, 0),
        ("Lampe du salon", "light", "Tuya Smart", true, 0),
        ("Caméra Salon", "ip_camera", "Imou", true, 0),
        ("Caméra Entrée", "ip_camera", "Imou", true, 0),
        ("Aspirateur", "appliances", "Dreame", true, 0),
        ("Imprimante", "printer", "Brother", false, 6),
        ("Tablette", "tablet", "Samsung", false, 20),
        ("Console de jeux", "videogame_console", "Nintendo", false, 52),
        ("Portable de Max", "laptop", "Lenovo", false, 96),
        ("", "other", "Espressif", false, 700),
    ];
    let one = |i: usize, name: &str, kind: &str, vendor: &str, active: bool, hours: i64, first: i64| {
        let mac = format!("00:00:5e:00:53:{i:02x}");
        json!({
            "id": format!("ether-{mac}"), "primary_name": name, "host_type": kind, "vendor_name": vendor, "active": active, "reachable": active, "persistent": true,
            "l2ident": { "id": mac, "type": "mac_address" }, "last_activity": now - hours * 3600, "last_time_reachable": now - hours * 3600, "first_activity": first,
            "l3connectivities": [{ "addr": format!("192.0.2.{}", 10 + i), "af": "ipv4", "active": active, "reachable": active, "last_activity": now - hours * 3600 }]
        })
    };
    let mut out: Vec<Value> = list.iter().enumerate().map(|(i, (n, k, v, a, h))| one(i + 2, n, k, v, *a, *h, if *n == "Aspirateur" { now - 5 * 3600 } else { now - 90 * 86_400 })).collect();
    out.extend(s.newcomers.iter().enumerate().map(|(i, (_, n))| one(i + 60, n, "smartphone", "Google", true, 0, now)));
    Value::Array(out)
}

fn calls(s: &State, now: i64) -> Value {
    let c = |id: i64, kind: &str, min_ago: i64, number: &str, name: &str, duration: i64, new: bool| json!({ "id": id, "type": kind, "datetime": now - min_ago * 60, "number": number, "name": name, "duration": duration, "new": new && !s.calls_read, "contact_id": 0, "line_id": 0 });
    // Numéros réservés à la fiction (Arcep).
    json!([
        c(6, "missed", 95, "0199001234", "0199001234", 0, true),
        c(5, "accepted", 60 * 22, "0199005678", "Mamie", 754, false),
        c(4, "outgoing", 60 * 30, "0465710042", "Garage", 121, false),
        c(3, "missed", 60 * 51, "0353011122", "0353011122", 0, false)
    ])
}
