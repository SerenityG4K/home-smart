//! HTTPS : acceptation des connexions (TLS seul), routes, en-têtes de sécurité, page web.

use super::auth::{Granted, Origin, UNKNOWN};
use super::connlog::{ConnEvent, ConnFilter, ConnRecord};
use super::Server;
use axum::body::Body;
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

/// Délai pour commencer la poignée de main TLS.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Nom du cookie de session de la page web (`__Host-` : le navigateur ne l'accepte que sécurisé,
/// pour ce seul nom de machine et sans sous-domaine qui puisse l'écraser).
const COOKIE: &str = "__Host-hs_session";
/// Celui de l'app web (`/app/`) : une autre session que la page d'administration.
const APP_COOKIE: &str = "__Host-hs_app";
/// En-tête exigé sur toute requête qui modifie quelque chose (protection CSRF).
const CSRF_HEADER: &str = "x-homesmart";

/// Adresse de la connexion TCP.
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

/// Connexions en cours (de l'arrivée à la fin de la requête, ou au passage en WebSocket).
const MAX_CONNS: usize = 2048;
/// Dont venues d'Internet : le reste est gardé pour la maison, que personne ne peut ainsi mettre dehors.
const MAX_CONNS_OUTSIDE: usize = 1536;
/// Par adresse (sauf les proxys de confiance, par où passent tous leurs clients).
const MAX_CONNS_PER_IP: u32 = 64;
/// Canaux temps réel pas encore authentifiés (le premier message peut peser 16 Mo) : au total, et
/// par adresse réelle du client.
const MAX_PREAUTH: usize = 32;
const MAX_PREAUTH_OUTSIDE: usize = 24;
const MAX_PREAUTH_PER_IP: u32 = 4;
/// Corps d'une requête : de petits formulaires, envoyés d'un coup. Sans ce délai, un inconnu
/// occuperait des connexions en n'envoyant jamais la fin.
const MAX_BODY: usize = 64 * 1024;
const BODY_TIME: Duration = Duration::from_secs(10);
/// Durée d'une connexion (hors WebSocket) ; la requête en cours a encore `LAST_REQUEST` pour finir.
const CONN_LIFE: Duration = Duration::from_secs(300);
const LAST_REQUEST: Duration = Duration::from_secs(60);

/// Plafonds de connexions : sans compte, personne ne doit pouvoir épuiser la mémoire ni les
/// descripteurs de fichiers du serveur.
pub struct Limits {
    conns: Arc<tokio::sync::Semaphore>,
    conns_outside: Arc<tokio::sync::Semaphore>,
    conns_by_ip: Arc<Counter>,
    preauth: Arc<tokio::sync::Semaphore>,
    preauth_outside: Arc<tokio::sync::Semaphore>,
    preauth_by_ip: Arc<Counter>,
    /// Dernière fois qu'un dépassement a été noté, par adresse (une ligne par minute au plus).
    noted: std::sync::Mutex<std::collections::HashMap<IpAddr, std::time::Instant>>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            conns: Arc::new(tokio::sync::Semaphore::new(MAX_CONNS)),
            conns_outside: Arc::new(tokio::sync::Semaphore::new(MAX_CONNS_OUTSIDE)),
            conns_by_ip: Arc::default(),
            preauth: Arc::new(tokio::sync::Semaphore::new(MAX_PREAUTH)),
            preauth_outside: Arc::new(tokio::sync::Semaphore::new(MAX_PREAUTH_OUTSIDE)),
            preauth_by_ip: Arc::default(),
            noted: Default::default(),
        }
    }
}

impl Limits {
    /// Dépassement noté dans le journal des connexions (`THROTTLED` : fail2ban bannit l'adresse
    /// qui insiste), une fois par minute et par adresse.
    fn note(&self, server: &Server, ip: IpAddr, what: &str) {
        let now = std::time::Instant::now();
        {
            let ip = super::auth::subscriber(canonical(ip));
            let mut noted = self.noted.lock().unwrap();
            if noted.get(&ip).is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60)) {
                return;
            }
            if noted.len() > 4096 {
                noted.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
            }
            noted.insert(ip, now);
        }
        server.conns.record(ConnRecord::new(ConnEvent::Throttled, ip).detail(what.to_string()));
    }
}

/// Places occupées par adresse.
#[derive(Default)]
struct Counter(std::sync::Mutex<std::collections::HashMap<IpAddr, u32>>);

/// Une place, rendue à sa fin.
pub struct Slot(Arc<Counter>, IpAddr);

impl Counter {
    fn take(self: &Arc<Self>, ip: IpAddr, cap: u32) -> Option<Slot> {
        let ip = super::auth::subscriber(ip);
        let mut m = self.0.lock().unwrap();
        let n = m.entry(ip).or_insert(0);
        if *n >= cap {
            return None;
        }
        *n += 1;
        Some(Slot(self.clone(), ip))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut m = self.0 .0.lock().unwrap();
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

/// Une place parmi celles de tous, et une parmi celles d'Internet si la connexion en vient.
pub struct Place(#[allow(dead_code)] tokio::sync::OwnedSemaphorePermit, #[allow(dead_code)] Option<tokio::sync::OwnedSemaphorePermit>);

fn place(all: &Arc<tokio::sync::Semaphore>, outside: &Arc<tokio::sync::Semaphore>, home: bool) -> Option<Place> {
    let from_outside = if home { None } else { Some(outside.clone().try_acquire_owned().ok()?) };
    Some(Place(all.clone().try_acquire_owned().ok()?, from_outside))
}

/// Place d'un canal temps réel en attente d'authentification.
pub struct PreAuth(#[allow(dead_code)] Place, #[allow(dead_code)] Slot);

/// Accepte les connexions : TLS obligatoire. `outside` : réglages TLS de celles venues d'Internet.
pub async fn accept_loop(server: Arc<Server>, listener: TcpListener, tls: Arc<rustls::ServerConfig>, outside: Arc<rustls::ServerConfig>) -> anyhow::Result<()> {
    let (inside, outside) = (tokio_rustls::TlsAcceptor::from(tls), tokio_rustls::TlsAcceptor::from(outside));
    let app = router(server.clone());
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("connexion refusée par le système : {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        // Plafonds : au-delà, la connexion est fermée tout de suite.
        let home = super::lan::is_home(peer.ip(), false);
        let Some(permit) = place(&server.limits.conns, &server.limits.conns_outside, home) else {
            server.limits.note(&server, peer.ip(), &format!("serveur saturé ({} connexions en cours) : connexion fermée", if home { MAX_CONNS } else { MAX_CONNS_OUTSIDE }));
            continue;
        };
        let trusted = server.access().trusted_proxies.iter().any(|t| canonical(*t) == canonical(peer.ip()));
        let slot = if trusted { None } else {
            match server.limits.conns_by_ip.take(canonical(peer.ip()), MAX_CONNS_PER_IP) {
                Some(s) => Some(s),
                None => {
                    server.limits.note(&server, peer.ip(), &format!("plus de {MAX_CONNS_PER_IP} connexions simultanées depuis cette adresse : connexion fermée"));
                    continue;
                }
            }
        };
        let (server, acceptor, app) = (server.clone(), if home { &inside } else { &outside }.clone(), app.clone());
        tokio::spawn(async move {
            let _held = (permit, slot);
            if !is_tls(&server, &tcp, peer).await {
                return;
            }
            let stream = match tokio::time::timeout(HANDSHAKE, acceptor.accept(tcp)).await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    tracing::debug!("poignée de main TLS ratée avec {peer} : {e}");
                    return;
                }
                Err(_) => return,
            };
            let service = hyper_util::service::TowerToHyperService::new(app.layer(Extension(Peer(peer))));
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(20))
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades();
            // Devenue un WebSocket, la connexion HTTP est finie : ce délai ne le concerne pas.
            let mut conn = std::pin::pin!(conn);
            let ended = match tokio::time::timeout(CONN_LIFE, conn.as_mut()).await {
                Ok(r) => r,
                Err(_) => {
                    conn.as_mut().graceful_shutdown();
                    tokio::time::timeout(LAST_REQUEST, conn).await.unwrap_or(Ok(()))
                }
            };
            if let Err(e) = ended {
                tracing::debug!("connexion HTTPS {peer} : {e}");
            }
        });
    }
}

/// Le premier octet d'une connexion TLS est 0x16 (poignée de main). Autre chose : HTTP en clair
/// (ou n'importe quoi) : coupé sans réponse, et noté.
async fn is_tls(server: &Server, tcp: &TcpStream, peer: SocketAddr) -> bool {
    let mut first = [0u8; 8];
    let n = match tokio::time::timeout(HANDSHAKE, tcp.peek(&mut first)).await {
        Ok(Ok(n)) => n,
        _ => return false,
    };
    if n > 0 && first[0] == 0x16 {
        return true;
    }
    if n > 0 {
        let start = String::from_utf8_lossy(&first[..n]).split_whitespace().next().unwrap_or_default().chars().filter(|c| c.is_ascii_alphabetic()).collect::<String>();
        let what = if start.is_empty() { "données non TLS".to_string() } else { format!("requête {start} en clair") };
        server.conns.record(ConnRecord::new(ConnEvent::PlainHttp, peer.ip()).detail(format!("{what} : HTTPS seulement")));
    }
    false
}

fn router(server: Arc<Server>) -> Router {
    Router::new()
        .route(crate::api::WS_PATH, get(ws_upgrade))
        .route("/api/auth/login", post(web_login))
        .route("/api/auth/logout", post(web_logout))
        .route("/api/auth/me", get(web_me))
        .route("/api/auth/credentials", post(web_change_credentials))
        .route("/api/auth/sessions", get(web_sessions))
        .route("/api/auth/sessions/revoke", post(web_revoke))
        .route("/api/auth/mfa/start", post(web_mfa_start))
        .route("/api/auth/mfa/confirm", post(web_mfa_confirm))
        .route("/api/auth/mfa/recovery", post(web_mfa_recovery))
        .route("/api/auth/mfa/disable", post(web_mfa_disable))
        .route("/api/settings/access", get(web_access).post(web_set_access))
        .route("/api/settings/network", post(web_set_network))
        .route("/api/setup", post(web_setup))
        .route("/api/security", get(web_security))
        .route("/api/connections", get(web_connections))
        .route("/api/update", get(web_update))
        .route("/api/update/check", post(web_update_check))
        .route("/api/update/install", post(web_update_install))
        .route("/api/update/auto", post(web_update_auto))
        .route("/api/app/login", post(app_login))
        .route("/api/app/logout", post(app_logout))
        .route("/", get(home))
        .route("/app", get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/app/")]) }))
        .route("/app/", get(super::webapp::index))
        .route("/app/{*path}", get(super::webapp::file))
        .route("/admin", get(|| async { page("text/html; charset=utf-8", include_str!("web/index.html")) }))
        .route("/admin/app.js", get(|| async { page("text/javascript; charset=utf-8", include_str!("web/app.js")) }))
        .route("/admin/app.css", get(|| async { page("text/css; charset=utf-8", include_str!("web/app.css")) }))
        .fallback(|| async { (StatusCode::NOT_FOUND, "introuvable") })
        .layer(middleware::from_fn_with_state(server.clone(), security_headers))
        .with_state(server)
}

/// L'adresse seule mène à l'app ; à la page d'administration tant que le serveur n'est pas réglé.
async fn home(State(server): State<Arc<Server>>) -> Response {
    let to = if super::webapp::embedded() && server.setup_done() { "/app/" } else { "/admin" };
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

/// Fichiers de la page, jamais gardés tels quels par le navigateur : après une mise à jour du
/// serveur, la nouvelle page est servie tout de suite.
fn page(kind: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache")], body).into_response()
}

/// En-têtes de sécurité sur toutes les réponses ; CSRF : toute modification exige notre en-tête
/// et, si le navigateur en donne une, une origine qui est la nôtre.
async fn security_headers(State(server): State<Arc<Server>>, mut req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let changes = req.method() != Method::GET && req.method() != Method::HEAD && path.starts_with("/api/");
    if changes {
        let has_csrf = req.headers().get(CSRF_HEADER).is_some();
        let origin_ok = origin_header(req.headers()).is_none_or(|o| same_origin(&server, req.headers(), o));
        if !has_csrf || !origin_ok {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": "requête refusée (protection contre les sites étrangers)" }))).into_response();
        }
    }
    // Comme à la connexion : sans double authentification (ou avec admin/admin), une session de
    // la page n'est pas utilisable depuis Internet (même ouverte à la maison avant).
    if path.starts_with("/api/") && !["/api/auth/login", "/api/auth/logout", "/api/app/login", "/api/app/logout"].contains(&path.as_str()) {
        if let (Some(token), Some(Peer(peer))) = (cookie_token(req.headers(), COOKIE), req.extensions().get::<Peer>().copied()) {
            if let Some(g) = server.auth.by_token(&token, true) {
                let from = origin_of(&server, peer, req.headers(), "");
                if !g.allowed_outside() && !from.home {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "error": "depuis Internet, ce compte doit d'abord activer la double authentification et ne plus être admin/admin (page d'administration, depuis le réseau local)" })),
                    )
                        .into_response();
                }
            }
        }
    }
    if changes {
        let (head, body) = req.into_parts();
        req = match tokio::time::timeout(BODY_TIME, axum::body::to_bytes(body, MAX_BODY)).await {
            Ok(Ok(b)) => Request::from_parts(head, Body::from(b)),
            Ok(Err(_)) => return denied(StatusCode::PAYLOAD_TOO_LARGE, "requête trop longue, ou coupée"),
            Err(_) => return denied(StatusCode::REQUEST_TIMEOUT, "requête trop lente"),
        };
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(h, "strict-transport-security", "max-age=31536000");
    set(h, "x-content-type-options", "nosniff");
    set(h, "x-frame-options", "DENY");
    set(h, "referrer-policy", "no-referrer");
    set(h, "permissions-policy", "camera=(), microphone=(), geolocation=()");
    // L'app web a la sienne (`webapp::policy`).
    let own = !h.contains_key("content-security-policy");
    if own {
        set(h, "content-security-policy", "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'");
    }
    if path.starts_with("/api/") {
        set(h, "cache-control", "no-store");
    }
    res
}

/// En-tête `Origin` ; illisible, il est là quand même, et n'est pas le nôtre.
fn origin_header(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::ORIGIN).map(|o| o.to_str().unwrap_or("illisible"))
}

/// Origine demandée par le navigateur = la nôtre (adresse demandée, ou adresse publique réglée).
fn same_origin(server: &Server, headers: &HeaderMap, origin: &str) -> bool {
    let origin = origin.trim_end_matches('/');
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    let ours = format!("https://{host}");
    origin.eq_ignore_ascii_case(&ours) || server.access().public_url.as_deref().is_some_and(|p| p.trim_end_matches('/').eq_ignore_ascii_case(origin))
}

/// Le client derrière une connexion (`client_of`).
struct Client {
    /// Son adresse, ou `UNKNOWN`.
    ip: IpAddr,
    /// Proxy de confiance par lequel il est passé.
    via: Option<IpAddr>,
    /// Cette adresse relaie quelqu'un d'autre sans être un proxy déclaré : le vrai client est derrière.
    relays: bool,
    /// Tous les proxys de confiance traversés.
    chain: Vec<IpAddr>,
}

/// Adresse réelle du client : celle de la connexion, ou celle donnée par un proxy de confiance
/// (`X-Forwarded-For`, lu de droite à gauche en sautant les proxys de confiance).
///
/// Un proxy de confiance qui ne nomme pas son client donne `UNKNOWN`, jamais sa propre adresse ni
/// 127.0.0.1 : elles sont de la maison, et Internet y entrerait avec elles (un tunnel devant nginx,
/// sur la même machine, arrive de 127.0.0.1). La lecture s'arrête au premier élément illisible : ce
/// qui est plus à gauche a pu être écrit par le client lui-même.
///
/// Une adresse de la maison n'est donc crue que si le proxy l'a vue lui-même : rien avant elle, pas de
/// 127.0.0.1 entre elle et lui, et aucun autre en-tête qui nomme quelqu'un d'autre.
fn client_of(peer: IpAddr, headers: &HeaderMap, trusted: &[IpAddr]) -> Client {
    let peer = canonical(peer);
    let is_proxy = |ip: IpAddr| trusted.iter().any(|t| canonical(*t) == ip);
    if !is_proxy(peer) {
        return Client { ip: peer, via: None, relays: relayed(headers), chain: Vec::new() };
    }
    // Un programme de cette machine, sans aucun en-tête de proxy : elle-même.
    if peer.is_loopback() && !relayed(headers) {
        return Client { ip: peer, via: None, relays: false, chain: Vec::new() };
    }
    // En octets : un seul caractère non ASCII rendrait tout l'en-tête illisible en texte.
    let hops: Vec<&[u8]> = headers.get_all("x-forwarded-for").iter().flat_map(|v| v.as_bytes().split(|b| *b == b',')).collect();
    let mut through_loopback = false;
    let mut chain = vec![peer];
    for (i, hop) in hops.iter().enumerate().rev() {
        match forwarded_ip(hop) {
            Some(ip) if is_proxy(ip) => {
                through_loopback |= ip.is_loopback();
                if !chain.contains(&ip) {
                    chain.push(ip);
                }
            }
            Some(ip) if ip.is_loopback() => break,
            // Un tunnel qui relaie sans rien ajouter laisse passer ce que son visiteur a écrit.
            Some(ip) if through_loopback && super::auth::is_local(ip) => break,
            Some(ip) => return Client { ip, via: Some(peer), relays: i > 0 || names_another(headers, ip), chain },
            None => break,
        }
    }
    Client { ip: UNKNOWN, via: Some(peer), relays: false, chain }
}

/// Un élément de `X-Forwarded-For` : une adresse, avec ou sans port (`203.0.113.7:4455`,
/// `[2001:db8::7]:4455`), comme l'écrivent certains proxys.
fn forwarded_ip(hop: &[u8]) -> Option<IpAddr> {
    let s = std::str::from_utf8(hop).ok()?.trim();
    let ip = s
        .parse::<IpAddr>()
        .ok()
        .or_else(|| s.parse::<SocketAddr>().ok().map(|a| a.ip()))
        .or_else(|| s.strip_prefix('[')?.strip_suffix(']')?.parse::<std::net::Ipv6Addr>().ok().map(IpAddr::V6))?;
    Some(canonical(ip)).filter(|ip| !ip.is_unspecified())
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// En-têtes où un proxy (ou un hébergeur, comme Cloudflare) nomme son client par une adresse.
const NAMES_CLIENT: [&str; 5] = ["x-real-ip", "cf-connecting-ip", "true-client-ip", "x-client-ip", "x-cluster-client-ip"];

/// En-têtes qu'ajoute un proxy (le vrai client est derrière lui).
fn relayed(headers: &HeaderMap) -> bool {
    headers.keys().map(|k| k.as_str()).any(|k| k.starts_with("x-forwarded-") || k == "forwarded" || k == "via" || NAMES_CLIENT.contains(&k))
}

/// Un autre en-tête que `X-Forwarded-For` nomme un autre client que `ip` : un proxy non déclaré l'a
/// écrit avant le nôtre. `Forwarded` n'est pas lu : sa présence suffit.
fn names_another(headers: &HeaderMap, ip: IpAddr) -> bool {
    headers.contains_key("forwarded") || NAMES_CLIENT.iter().flat_map(|h| headers.get_all(*h)).any(|v| forwarded_ip(v.as_bytes()) != Some(ip))
}

/// D'où vient une demande : adresse réelle, proxy de confiance, et maison ou Internet (`lan`).
pub fn origin_of(server: &Server, peer: SocketAddr, headers: &HeaderMap, client: &str) -> Origin {
    let trusted = server.access().trusted_proxies;
    let Client { ip, via, relays, chain } = client_of(peer.ip(), headers, &trusted);
    let verdict = if ip == UNKNOWN { Err(super::lan::Outside::SilentProxy) } else { super::lan::classify(ip, relays) };
    let boxed = through_the_box(&chain, verdict, &super::lan::gateways());
    let home = match boxed.map_err(|(why, _)| why) {
        Ok(home) => home,
        Err(why) => {
            let at = match boxed {
                Err((_, Some(gateway))) => gateway,
                _ if ip == UNKNOWN => canonical(peer.ip()),
                _ => ip,
            };
            server.note_outside(at, why);
            false
        }
    };
    Origin { ip, via, client: client.chars().filter(|c| !c.is_control()).take(80).collect(), home }
}

/// La box déclarée proxy de confiance : si elle réécrit l'adresse des connexions qu'elle redirige, un
/// visiteur d'Internet arrive comme elle, avec l'en-tête `X-Forwarded-For` de son choix. Personne n'est
/// donc « à la maison » à travers elle, même avec notre nginx entre elle et nous. Rend aussi son adresse.
fn through_the_box(chain: &[IpAddr], verdict: Result<bool, super::lan::Outside>, gateways: &[IpAddr]) -> Result<bool, (super::lan::Outside, Option<IpAddr>)> {
    let gateway = chain.iter().find(|v| !v.is_loopback() && gateways.contains(v));
    match (verdict, gateway) {
        (Ok(true), Some(g)) => Err((super::lan::Outside::GatewayProxy, Some(*g))),
        (v, _) => v.map_err(|why| (why, None)),
    }
}

fn user_agent(headers: &HeaderMap) -> String {
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("navigateur");
    let short = ["Firefox", "Edg", "Chrome", "Safari"].iter().find(|b| ua.contains(**b)).map(|b| if *b == "Edg" { "Edge" } else { b }).unwrap_or("navigateur");
    format!("Page web ({short})")
}

/// WebSocket du client : l'origine d'un navigateur doit être la nôtre (un client natif n'en
/// envoie pas).
async fn ws_upgrade(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let from = origin_of(&server, peer, &headers, "");
    // Session de l'app web : son cookie, seulement pour une page de ce serveur.
    let mut page_token = None;
    if let Some(o) = origin_header(&headers) {
        if same_origin(&server, &headers, o) {
            page_token = cookie_token(&headers, APP_COOKIE);
        } else {
            server.conns.record(ConnRecord::new(ConnEvent::OriginRefused, from.ip).via(from.via).detail(format!("origine {o}")));
            return (StatusCode::FORBIDDEN, "origine refusée").into_response();
        }
    }
    // Avant l'authentification, un message peut peser 16 Mo (photo d'un visage) : peu de canaux
    // en attente à la fois, par adresse réelle et au total.
    let busy = || (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "5")], "trop de connexions en attente : réessaie dans quelques secondes").into_response();
    let Some(slot) = server.limits.preauth_by_ip.take(from.ip, MAX_PREAUTH_PER_IP) else {
        server.limits.note(&server, from.ip, &format!("plus de {MAX_PREAUTH_PER_IP} canaux non authentifiés depuis cette adresse"));
        return busy();
    };
    let Some(permit) = place(&server.limits.preauth, &server.limits.preauth_outside, from.home) else {
        server.limits.note(&server, from.ip, &format!("{MAX_PREAUTH} canaux non authentifiés en cours : refusé"));
        return busy();
    };
    let preauth = PreAuth(permit, slot);
    ws.max_message_size(16 << 20).max_frame_size(16 << 20).on_upgrade(move |socket| super::ws::session(server, socket, from, preauth, page_token))
}

// ---------- Page web ----------

fn cookie_token(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

fn session_cookie(token: &str, max_age: i64) -> HeaderValue {
    HeaderValue::from_str(&format!("{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}")).unwrap_or(HeaderValue::from_static(""))
}

fn denied(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

/// Session de la page web, ou 401.
#[allow(clippy::result_large_err)]
fn web_session(server: &Server, headers: &HeaderMap) -> Result<Granted, Response> {
    let token = cookie_token(headers, COOKIE).ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "non connecté"))?;
    server.auth.by_token(&token, true).ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "session expirée"))
}

#[derive(Deserialize)]
struct LoginForm {
    user: String,
    password: String,
    /// Code de double authentification (ou code de secours), quand il est demandé.
    #[serde(default)]
    code: Option<String>,
}

async fn web_login(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<LoginForm>) -> Response {
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    match server.auth.login(&f.user, &f.password, f.code.as_deref(), &from, false, true).await {
        Ok(g) => {
            let mut res = Json(json!({ "user": g.user, "default_credentials": g.default_credentials, "perms": g.perms })).into_response();
            res.headers_mut().insert(header::SET_COOKIE, session_cookie(&g.token, 12 * 3600));
            res
        }
        Err(d) => login_refused(d),
    }
}

fn login_refused(d: super::auth::Denied) -> Response {
    let mut res = (StatusCode::UNAUTHORIZED, Json(json!({ "error": d.reason, "need_code": d.need_code }))).into_response();
    if let Some(s) = d.retry_after {
        res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(s.as_secs().max(1)));
    }
    res
}

/// Connexion de l'app web : mêmes règles que les autres clients, mais le jeton part dans un cookie que
/// le code de la page ne peut pas lire. Le canal (`ws_upgrade`) le reprend.
async fn app_login(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(msg): Json<crate::api::ClientMsg>) -> Response {
    let crate::api::ClientMsg::Login { user, password, client, remember, protocol, code } = msg else {
        return denied(StatusCode::BAD_REQUEST, "connexion attendue");
    };
    if protocol != crate::api::PROTOCOL {
        return denied(StatusCode::BAD_REQUEST, super::ws::version_mismatch(protocol));
    }
    let from = origin_of(&server, peer, &headers, &super::ws::clean(&client));
    match server.auth.login(&user, &password, code.as_deref(), &from, remember, false).await {
        Ok(g) => {
            let mut res = Json(json!({ "user": g.user, "session": g.short() })).into_response();
            res.headers_mut().insert(header::SET_COOKIE, app_cookie(&g.token, remember.then_some(super::auth::ABSOLUTE)));
            res
        }
        Err(d) => login_refused(d),
    }
}

#[derive(Deserialize, Default)]
struct LogoutForm {
    /// La session à fermer (abrégée) ; sans elle, celle du cookie.
    #[serde(default)]
    session: String,
}

/// Déconnexion, peut-être demandée il y a longtemps (serveur injoignable alors) : si une autre session
/// s'est ouverte depuis dans ce navigateur, elle reste, avec son cookie.
async fn app_logout(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let wanted = serde_json::from_slice::<LogoutForm>(&body).unwrap_or_default().session;
    let mut res = Json(json!({ "ok": true })).into_response();
    if let Some(g) = cookie_token(&headers, APP_COOKIE).and_then(|t| server.auth.by_token(&t, false)) {
        let from = origin_of(&server, peer, &headers, "HomeSmart Web");
        if !wanted.is_empty() && wanted != g.short() {
            // Déjà fermée : rien à faire.
            let _ = server.auth.revoke(&g.user, &wanted, &from);
            return res;
        }
        server.auth.logout(&g.session_hash, &from);
    }
    res.headers_mut().insert(header::SET_COOKIE, app_cookie("", Some(0)));
    res
}

/// Sans durée (« rester connecté » décoché) : effacé à la fermeture du navigateur.
fn app_cookie(token: &str, max_age: Option<i64>) -> HeaderValue {
    let age = max_age.map(|s| format!("; Max-Age={s}")).unwrap_or_default();
    HeaderValue::from_str(&format!("{APP_COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict{age}")).unwrap_or(HeaderValue::from_static(""))
}

async fn web_logout(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap) -> Response {
    if let Ok(g) = web_session(&server, &headers) {
        server.auth.logout(&g.session_hash, &origin_of(&server, peer, &headers, &user_agent(&headers)));
    }
    let mut res = Json(json!({ "ok": true })).into_response();
    res.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0));
    res
}

async fn web_me(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    match web_session(&server, &headers) {
        Ok(g) => Json(json!({
            "user": g.user,
            "default_credentials": g.default_credentials,
            "perms": g.perms,
            "server": server.server_info(),
            "mfa": server.auth.mfa_status(&g.user),
            "setup_done": server.setup_done(),
        }))
        .into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct CredentialsForm {
    current: String,
    name: String,
    password: String,
}

async fn web_change_credentials(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<CredentialsForm>) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    match server.auth.change_credentials(&g.user, &f.current, &f.name, &f.password, &g.session_hash, &from).await {
        Ok(name) => Json(json!({ "user": name })).into_response(),
        Err(e) => denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn web_sessions(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    match web_session(&server, &headers) {
        Ok(g) => Json(server.auth.sessions(&g.user, &g.session_hash)).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct RevokeForm {
    id: String,
}

async fn web_revoke(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<RevokeForm>) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    match server.auth.revoke(&g.user, &f.id, &origin_of(&server, peer, &headers, &user_agent(&headers))) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

// ---------- Double authentification ----------

#[derive(Deserialize)]
struct CodeForm {
    code: String,
}

#[derive(Deserialize)]
struct DisableMfaForm {
    password: String,
    code: String,
}

#[derive(Deserialize)]
struct PasswordForm {
    password: String,
}

/// Nouveau secret et son QR code (image SVG en `data:`, permise par la CSP), sur le mot de passe.
async fn web_mfa_start(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<PasswordForm>) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    let started = server.auth.mfa_start(&g.user, &f.password, &g.session_hash, &from).await.and_then(|(secret, uri)| Ok((super::totp::qr_svg(&uri)?, secret, uri)));
    match started {
        Ok((svg, secret, uri)) => {
            use base64::Engine;
            let qr = format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(svg));
            Json(json!({ "secret": secret, "uri": uri, "qr": qr })).into_response()
        }
        Err(e) => denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn web_mfa_confirm(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<CodeForm>) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    match server.auth.mfa_confirm(&g.user, &g.session_hash, &f.code, &from) {
        Ok(codes) => Json(json!({ "recovery": codes })).into_response(),
        Err(e) => denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn web_mfa_recovery(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<CodeForm>) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    match server.auth.mfa_new_recovery(&g.user, &f.code, &from) {
        Ok(codes) => Json(json!({ "recovery": codes })).into_response(),
        Err(e) => denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn web_mfa_disable(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<DisableMfaForm>) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    match server.auth.mfa_disable(&g.user, &f.password, &f.code, &from).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

// ---------- Accès depuis Internet, guide de première configuration ----------

/// Session de la page avec le droit « Sécurité », ou 401 / 403.
#[allow(clippy::result_large_err)]
fn security_session(server: &Server, headers: &HeaderMap) -> Result<Granted, Response> {
    let g = web_session(server, headers)?;
    if g.can(crate::api::Perm::Security) {
        Ok(g)
    } else {
        Err(denied(StatusCode::FORBIDDEN, "droit « Sécurité » nécessaire"))
    }
}

/// fail2ban surveille-t-il le journal des connexions ? (`None` : on ne peut pas le savoir ici.)
fn fail2ban_jail() -> Option<bool> {
    cfg!(target_os = "linux").then(|| std::path::Path::new("/etc/fail2ban/jail.d/homesmart.local").exists())
}

async fn web_access(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap) -> Response {
    let g = match security_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let access = server.access();
    let from = origin_of(&server, peer, &headers, "");
    let listening = server.listening();
    let loopback_only = listening.iter().all(|a| a.parse::<SocketAddr>().is_ok_and(|s| s.ip().is_loopback()));
    let (page_listen, page_tls) = server.network_from_page();
    let base = super::ServerSettings::read(&server.paths.settings);
    let proxy = super::installed_proxy();
    Json(json!({
        "public_url": access.public_url,
        "trusted_proxies": access.trusted_proxies.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
        "listen": listening,
        "install_listen": base.listen,
        "tls": serde_json::to_value(&server.settings.tls).unwrap_or_default(),
        "install_tls": serde_json::to_value(&base.tls).unwrap_or_default(),
        "network_from_page": page_listen.is_some() || page_tls.is_some(),
        "proxy": proxy.map(|(name, port)| json!({ "name": name, "port": port })),
        "tls_mode": server.certs.mode(),
        "public_certificate": server.certs.public_status(access.public_url.as_deref()),
        "fingerprint": server.certs.fingerprint(),
        "loopback_only": loopback_only,
        "via_proxy": from.via.is_some(),
        "client_ip": from.known().then(|| from.ip.to_string()),
        "client_local": from.home,
        // Adresses privées traitées comme Internet (la box, un proxy non déclaré).
        "outside": server.outside_notes().iter().map(|n| json!({ "ip": n.ip.to_string(), "reason": n.why.describe(), "declare": n.why == super::lan::Outside::UndeclaredProxy, "last": n.last })).collect::<Vec<_>>(),
        "checks": {
            "default_credentials": server.auth.default_credentials(),
            "mfa": server.auth.mfa_status(&g.user).enabled,
            "fail2ban": fail2ban_jail(),
        },
        "settings_file": server.paths.settings.display().to_string(),
        "web_settings_file": server.paths.web_settings().display().to_string(),
    }))
    .into_response()
}

/// Mot de passe (et code) qui reconfirment un réglage critique.
#[derive(Deserialize, Default)]
struct Confirmation {
    #[serde(default)]
    password: String,
    #[serde(default)]
    code: Option<String>,
}

#[derive(Deserialize)]
struct AccessForm {
    #[serde(default)]
    public_url: String,
    #[serde(default)]
    trusted_proxies: Vec<String>,
    #[serde(flatten)]
    confirm: Confirmation,
}

/// Un proxy de confiance peut faire passer n'importe qui pour la maison : seulement sur cette
/// machine ou sur le réseau local (un proxy distant passe par un VPN, aux adresses privées).
fn parse_trusted_proxies(list: &[String]) -> Result<Vec<IpAddr>, String> {
    let mut proxies = Vec::new();
    for p in list.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let ip = p.parse::<IpAddr>().map_err(|_| format!("« {p} » n'est pas une adresse IP"))?;
        if !super::auth::is_local(ip) {
            return Err(format!("« {p} » n'est pas une adresse de cette machine ni du réseau local : un proxy de confiance doit y être (un proxy distant : à travers un VPN)"));
        }
        if !proxies.contains(&ip) {
            proxies.push(ip);
        }
    }
    Ok(proxies)
}

async fn web_set_access(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<AccessForm>) -> Response {
    let g = match security_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let url = match super::normalize_public_url(&f.public_url) {
        Ok(u) => u,
        Err(e) => return denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    let proxies = match parse_trusted_proxies(&f.trusted_proxies) {
        Ok(p) => p,
        Err(e) => return denied(StatusCode::BAD_REQUEST, e),
    };
    // Les proxys de confiance décident de qui est « à la maison » : les changer demande le mot de
    // passe (et le code), pas seulement une session ouverte.
    let current = server.access().trusted_proxies;
    if proxies.len() != current.len() || proxies.iter().any(|p| !current.contains(p)) {
        let from = origin_of(&server, peer, &headers, &user_agent(&headers));
        if let Err(e) = server.auth.confirm(&g.user, &f.confirm.password, f.confirm.code.as_deref(), "proxys de confiance", &from).await {
            return confirm_refused(e);
        }
    }
    match server.set_access(url, proxies, &g.user) {
        Ok(a) => Json(json!({ "public_url": a.public_url, "trusted_proxies": a.trusted_proxies.iter().map(|p| p.to_string()).collect::<Vec<_>>() })).into_response(),
        Err(e) => denied(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct NetworkForm {
    /// Revenir aux réglages de l'installation.
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    listen: Vec<String>,
    #[serde(default)]
    tls: Option<super::tls::TlsSettings>,
    #[serde(flatten)]
    confirm: Confirmation,
}

/// Reconfirmation refusée : 403 avec `need_confirm` (la page redemande), sans renvoyer à la
/// connexion.
fn confirm_refused(e: anyhow::Error) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": format!("{e:#}"), "need_confirm": true }))).into_response()
}

/// Écoute et certificat réglés depuis la page : vérifiés tout de suite (adresses libres, certificat
/// lisible), appliqués par un redémarrage du serveur. Mot de passe (et code) exigés.
async fn web_set_network(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<NetworkForm>) -> Response {
    let g = match security_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let bad = |m: String| denied(StatusCode::BAD_REQUEST, m);
    let (listen, tls) = if f.reset {
        (None, None)
    } else {
        let addrs = match super::parse_listen(&f.listen) {
            Ok(a) => a,
            Err(e) => return bad(format!("{e:#}")),
        };
        // Le proxy de l'installation envoie vers 127.0.0.1:port : il doit rester servi.
        if let Some((name, port)) = super::installed_proxy() {
            if !addrs.iter().any(|a| a.port() == port && (a.ip().is_unspecified() || a.ip().is_loopback())) {
                return bad(format!("{name} envoie vers 127.0.0.1:{port} : garde le port {port} sur 127.0.0.1 ou 0.0.0.0 (pour changer de port, relance install.sh)"));
            }
        }
        // Adresses nouvelles : libres et disponibles sur cette machine ?
        let current: Vec<u16> = server.listening().iter().filter_map(|a| a.parse::<SocketAddr>().ok()).map(|a| a.port()).collect();
        for a in addrs.iter().filter(|a| !current.contains(&a.port())) {
            if let Err(e) = std::net::TcpListener::bind(a) {
                return bad(format!("impossible d'écouter sur {a} : {e}"));
            }
        }
        let tls = f.tls.unwrap_or_default();
        if let Err(e) = super::tls::Certs::load(&tls, &server.paths.data) {
            return bad(format!("certificat inutilisable : {e:#}"));
        }
        let listen: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
        let base = super::ServerSettings::read(&server.paths.settings);
        (if listen == base.listen { None } else { Some(listen) }, if tls == base.tls { None } else { Some(tls) })
    };
    // Vérifié en dernier : un réglage refusé ne consomme pas le code à usage unique.
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    if let Err(e) = server.auth.confirm(&g.user, &f.confirm.password, f.confirm.code.as_deref(), "écoute et certificat", &from).await {
        return confirm_refused(e);
    }
    if let Err(e) = server.set_network(listen, tls, &g.user) {
        return denied(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    let effective = super::ServerSettings::effective(&server.paths).map(|s| s.listen).unwrap_or_default();
    server.restart_soon();
    Json(json!({ "restarting": true, "listen": effective })).into_response()
}

#[derive(Deserialize)]
struct SetupForm {
    done: bool,
}

async fn web_setup(State(server): State<Arc<Server>>, headers: HeaderMap, Json(f): Json<SetupForm>) -> Response {
    if let Err(r) = security_session(&server, &headers) {
        return r;
    }
    match server.set_setup_done(f.done) {
        Ok(()) => Json(json!({ "setup_done": f.done })).into_response(),
        Err(e) => denied(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

/// Mises à jour : version installée, dernière release, comment ce serveur se met à jour.
async fn web_update(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    if let Err(r) = security_session(&server, &headers) {
        return r;
    }
    Json(update_json(&server)).into_response()
}

fn update_json(server: &Server) -> serde_json::Value {
    // Un résultat d'installation pas encore noté (échec sans redémarrage) va au journal tout de suite.
    super::update::applied_result(server);
    let st = server.updates.status(server);
    let why = super::update::not_from_page(st.how);
    let mut v = serde_json::to_value(st).unwrap_or_default();
    v["not_from_page"] = json!(why);
    v
}

/// Vérifier tout de suite (au plus une fois par minute).
async fn web_update_check(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    if let Err(r) = security_session(&server, &headers) {
        return r;
    }
    server.updates.check(&server, true).await;
    Json(update_json(&server)).into_response()
}

#[derive(Deserialize)]
struct UpdateForm {
    #[serde(flatten)]
    confirm: Confirmation,
}

/// Installer la dernière release : le serveur redémarre sur une autre version. Mot de passe (et
/// code) exigés.
async fn web_update_install(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<UpdateForm>) -> Response {
    let g = match security_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let from = origin_of(&server, peer, &headers, &user_agent(&headers));
    if let Err(e) = server.auth.confirm(&g.user, &f.confirm.password, f.confirm.code.as_deref(), "mise à jour du serveur", &from).await {
        return confirm_refused(e);
    }
    match server.updates.request(&server, &g.user, false) {
        Ok(version) => {
            let mut v = update_json(&server);
            v["requested"] = json!(version);
            Json(v).into_response()
        }
        Err(e) => denied(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct AutoUpdateForm {
    enabled: bool,
    #[serde(flatten)]
    confirm: Confirmation,
}

/// Mises à jour automatiques : les activer (le serveur installera seul du code nouveau) demande le
/// mot de passe et le code ; les couper, non.
async fn web_update_auto(State(server): State<Arc<Server>>, Extension(Peer(peer)): Extension<Peer>, headers: HeaderMap, Json(f): Json<AutoUpdateForm>) -> Response {
    let g = match security_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    if f.enabled {
        let from = origin_of(&server, peer, &headers, &user_agent(&headers));
        if let Err(e) = server.auth.confirm(&g.user, &f.confirm.password, f.confirm.code.as_deref(), "mises à jour automatiques", &from).await {
            return confirm_refused(e);
        }
    }
    match server.set_auto_update(f.enabled, &g.user) {
        Ok(()) => Json(update_json(&server)).into_response(),
        Err(e) => denied(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn web_security(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    match web_session(&server, &headers) {
        Ok(g) if g.can(crate::api::Perm::Security) => Json(server.security_info()).into_response(),
        Ok(_) => denied(StatusCode::FORBIDDEN, "droit « Sécurité » nécessaire"),
        Err(r) => r,
    }
}

async fn web_connections(State(server): State<Arc<Server>>, headers: HeaderMap, Query(f): Query<ConnFilter>) -> Response {
    match web_session(&server, &headers) {
        Ok(g) if g.can(crate::api::Perm::Security) => Json(server.conns.query(&f)).into_response(),
        Ok(_) => denied(StatusCode::FORBIDDEN, "droit « Sécurité » nécessaire"),
        Err(r) => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpAddr]) -> (IpAddr, Option<IpAddr>) {
        let c = client_of(peer, headers, trusted);
        (c.ip, c.via)
    }

    #[test]
    fn forwarded_for_only_from_trusted_proxies() {
        let trusted: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("10.9.9.9, 203.0.113.7"));
        // Depuis le proxy local : l'adresse la plus à droite qui n'est pas un proxy.
        assert_eq!(client_ip("127.0.0.1".parse().unwrap(), &h, &trusted), ("203.0.113.7".parse().unwrap(), Some("127.0.0.1".parse().unwrap())));
        assert_eq!(client_ip("::ffff:127.0.0.1".parse().unwrap(), &h, &trusted).0, "203.0.113.7".parse::<IpAddr>().unwrap());
        // Depuis n'importe qui d'autre : l'en-tête est ignoré (falsifiable).
        assert_eq!(client_ip("198.51.100.4".parse().unwrap(), &h, &trusted), ("198.51.100.4".parse().unwrap(), None));
        // Sans en-tête : le proxy lui-même.
        assert_eq!(client_ip("127.0.0.1".parse().unwrap(), &HeaderMap::new(), &trusted), ("127.0.0.1".parse().unwrap(), None));
        // Chaîne de proxys de confiance : on les saute.
        h.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.8, 127.0.0.1"));
        assert_eq!(client_ip("127.0.0.1".parse().unwrap(), &h, &trusted).0, "203.0.113.8".parse::<IpAddr>().unwrap());
    }

    /// Un proxy de confiance dont on ne sait pas lire le client : jamais pris pour la maison.
    #[test]
    fn an_unreadable_client_is_never_home() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let trusted = [ip("127.0.0.1"), ip("::1"), ip("192.168.1.2")];
        let of = |peer: &str, lines: &[(&'static str, &[u8])]| {
            let mut h = HeaderMap::new();
            for (name, value) in lines {
                h.append(*name, HeaderValue::from_bytes(value).unwrap());
            }
            client_ip(ip(peer), &h, &trusted)
        };
        const XFF: &str = "x-forwarded-for";
        // L'adresse ajoutée par le proxy est lue, quoi que le client ait écrit avant elle.
        for (line, want) in [
            (&b"\xff, 203.0.113.7"[..], "203.0.113.7"),
            (b"203.0.113.7:4455", "203.0.113.7"),
            (b"192.168.1.50, 203.0.113.7:4455", "203.0.113.7"),
            (b"192.168.1.50,\t203.0.113.7 ", "203.0.113.7"),
            (b"192.168.1.50, [2001:db8::7]:4455", "2001:db8::7"),
            (b"192.168.1.50, [2001:db8::7]", "2001:db8::7"),
            (b"192.168.1.50, ::ffff:203.0.113.7", "203.0.113.7"),
            (b"n'importe quoi, 203.0.113.7, 192.168.1.2", "203.0.113.7"),
            (b"203.0.113.7, 192.168.1.50", "192.168.1.50"),
        ] {
            assert_eq!(of("127.0.0.1", &[(XFF, line)]), (ip(want), Some(ip("127.0.0.1"))), "{}", String::from_utf8_lossy(line));
        }
        // Illisible à l'endroit qu'écrit le proxy : inconnu, sans croire ce qui est plus à gauche.
        for line in [&b""[..], b" ", b",", b"unknown", b"192.168.1.50, unknown", b"192.168.1.50, \xff", b"192.168.1.50,", b"192.168.1.50, 203.0.113", b"127.0.0.1, 203.0.113.7:99999", b"0.0.0.0", b"192.168.1.50, _cache, 127.0.0.1", b"[192.168.1.50", b"192.168.1.50, 127.0.0.2"] {
            assert_eq!(of("127.0.0.1", &[(XFF, line)]), (UNKNOWN, Some(ip("127.0.0.1"))), "{}", String::from_utf8_lossy(line));
        }
        // En-tête répété : le dernier est celui du proxy.
        assert_eq!(of("127.0.0.1", &[(XFF, b"192.168.1.50"), (XFF, b"203.0.113.7")]).0, ip("203.0.113.7"));
        assert_eq!(of("127.0.0.1", &[(XFF, b"192.168.1.50"), (XFF, b"\xff")]).0, UNKNOWN);
        // D'autres en-têtes de proxy, mais pas celui qui nomme le client.
        assert_eq!(of("127.0.0.1", &[("forwarded", b"for=203.0.113.7")]).0, UNKNOWN);
        assert_eq!(of("127.0.0.1", &[("x-real-ip", b"192.168.1.50")]).0, UNKNOWN);
        // Un proxy sur une autre machine qui ne dit rien, ou au bout de la chaîne.
        assert_eq!(of("192.168.1.2", &[]), (UNKNOWN, Some(ip("192.168.1.2"))));
        assert_eq!(of("127.0.0.1", &[(XFF, b"192.168.1.2")]).0, UNKNOWN);
        assert_eq!(of("192.168.1.2", &[(XFF, b"203.0.113.7")]), (ip("203.0.113.7"), Some(ip("192.168.1.2"))));
        // Cette machine sans proxy : elle-même. À travers un proxy, 127.0.0.1 peut être un tunnel.
        assert_eq!(of("::1", &[]), (ip("::1"), None));
        for peer in ["127.0.0.1", "::1", "192.168.1.2"] {
            assert_eq!(of(peer, &[(XFF, b"127.0.0.1")]), (UNKNOWN, Some(ip(peer))), "{peer}");
        }
        // 127.0.0.1 retiré des proxys de confiance : nommé par un autre proxy, il ne vaut pas mieux.
        let mut h = HeaderMap::new();
        h.insert(XFF, HeaderValue::from_static("192.168.1.50, 127.0.0.1"));
        assert_eq!(client_ip(ip("192.168.1.2"), &h, &[ip("192.168.1.2")]).0, UNKNOWN);
        assert_eq!(super::super::lan::classify(UNKNOWN, false), Ok(false), "inconnu : jamais la maison");
    }

    /// Une machine de la maison qui relaie quelqu'un d'autre n'est pas le client : à travers nginx
    /// aussi, elle est traitée comme un proxy non déclaré.
    #[test]
    fn a_home_machine_that_relays_is_not_the_client() {
        let trusted = ["127.0.0.1".parse().unwrap()];
        let of = |peer: &str, line: Option<&'static str>| {
            let mut h = HeaderMap::new();
            if let Some(l) = line {
                h.insert("x-forwarded-for", HeaderValue::from_static(l));
            }
            let c = client_of(peer.parse().unwrap(), &h, &trusted);
            (c.ip.to_string(), c.relays)
        };
        assert_eq!(of("127.0.0.1", Some("192.168.1.50")), ("192.168.1.50".into(), false));
        // Écrite par le visiteur d'un tunnel qui n'ajoute rien, devant nginx : pas crue. Une adresse
        // d'Internet, elle, l'est (elle ne donne aucun droit).
        assert_eq!(of("127.0.0.1", Some("192.168.1.50, 127.0.0.1")), (UNKNOWN.to_string(), false));
        assert_eq!(of("127.0.0.1", Some("192.168.1.50, 127.0.0.1, 127.0.0.1")), (UNKNOWN.to_string(), false));
        assert_eq!(of("127.0.0.1", Some("203.0.113.7, 127.0.0.1")), ("203.0.113.7".into(), false));
        assert_eq!(of("192.168.1.50", None), ("192.168.1.50".into(), false));
        // Un tunnel sur une autre machine (ou par l'adresse de celle-ci sur le réseau), non déclaré.
        assert_eq!(of("127.0.0.1", Some("203.0.113.7, 192.168.1.10")), ("192.168.1.10".into(), true));
        assert_eq!(of("127.0.0.1", Some(", 192.168.1.10")), ("192.168.1.10".into(), true));
        assert_eq!(of("192.168.1.10", Some("203.0.113.7")), ("192.168.1.10".into(), true));

        // Un proxy non déclaré qui nomme son client ailleurs que dans X-Forwarded-For.
        let with = |name: &'static str, value: &'static str| {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-for", HeaderValue::from_static("192.168.1.10"));
            h.append(name, HeaderValue::from_static(value));
            let c = client_of("127.0.0.1".parse().unwrap(), &h, &trusted);
            assert_eq!(c.ip.to_string(), "192.168.1.10");
            c.relays
        };
        for name in NAMES_CLIENT {
            assert!(with(name, "203.0.113.7") && with(name, "illisible") && with(name, ""), "{name}");
            // Notre proxy qui répète l'adresse du client : rien de caché.
            assert!(!with(name, "192.168.1.10"), "{name}");
        }
        assert!(with("forwarded", "for=203.0.113.7"));
        assert!(!with("x-forwarded-proto", "https") && !with("via", "1.1 Caddy"), "en-têtes de notre proxy");
    }

    /// Toutes les chaînes courtes possibles : à travers un proxy, « maison » demande une seule adresse,
    /// de la maison, écrite par le proxy.
    #[test]
    fn only_a_lone_home_address_is_home() {
        let trusted: Vec<IpAddr> = ["127.0.0.1", "::1", "192.168.1.2"].iter().map(|s| s.parse().unwrap()).collect();
        const SEEN: [&str; 8] = ["192.168.77.50", "192.168.77.10", "203.0.113.7", "127.0.0.1", "::1", "192.168.1.2", "illisible", ""];
        let home = |peer: &str, line: &str| {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-for", HeaderValue::from_str(line).unwrap());
            let c = client_of(peer.parse().unwrap(), &h, &trusted);
            c.ip != UNKNOWN && super::super::lan::classify(c.ip, c.relays) == Ok(true)
        };
        // Seuls des proxys déclarés sur une autre machine peuvent se trouver entre l'adresse et nous.
        let lone = |line: &str| {
            let hops: Vec<&str> = line.split(", ").collect();
            hops[0].starts_with("192.168.77.") && hops[1..].iter().all(|h| *h == "192.168.1.2")
        };
        for peer in ["127.0.0.1", "::1", "192.168.1.2", "192.168.77.10", "203.0.113.7"] {
            for a in SEEN {
                for b in SEEN {
                    for c in SEEN {
                        for line in [a.to_string(), format!("{a}, {b}"), format!("{a}, {b}, {c}")] {
                            let want = !["192.168.77.10", "203.0.113.7"].contains(&peer) && lone(&line);
                            assert_eq!(home(peer, &line), want, "{peer} : {line}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_unreadable_origin_is_not_ours() {
        let mut h = HeaderMap::new();
        assert_eq!(origin_header(&h), None);
        h.insert(header::ORIGIN, HeaderValue::from_static("https://maison.example"));
        assert_eq!(origin_header(&h), Some("https://maison.example"));
        h.insert(header::ORIGIN, HeaderValue::from_bytes(b"https://pirate.example\xff").unwrap());
        assert_eq!(origin_header(&h), Some("illisible"));
    }

    #[test]
    fn cookie_is_read() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; __Host-hs_session=abc; b=2"));
        assert_eq!(cookie_token(&h, COOKIE).as_deref(), Some("abc"));
        assert_eq!(cookie_token(&h, APP_COOKIE), None, "la page d'administration n'ouvre pas l'app");
        for (age, end) in [(None, "SameSite=Strict"), (Some(60), "; Max-Age=60")] {
            let c = app_cookie("abc", age);
            let c = c.to_str().unwrap();
            assert!(c.starts_with("__Host-hs_app=abc; Path=/; Secure; HttpOnly;") && c.ends_with(end), "{c}");
        }
        let c = session_cookie("abc", 60);
        let c = c.to_str().unwrap();
        assert!(c.contains("Secure") && c.contains("HttpOnly") && c.contains("SameSite=Strict"), "{c}");
        assert!(c.starts_with("__Host-") && c.contains("Path=/") && !c.contains("Domain"), "{c}");
    }

    /// Un proxy de confiance fait passer ses clients pour la maison : jamais une adresse publique.
    #[test]
    fn trusted_proxies_stay_local() {
        let ok = parse_trusted_proxies(&["127.0.0.1".into(), " ::1 ".into(), "192.168.1.2".into(), "10.8.0.1".into(), "".into(), "127.0.0.1".into()]).unwrap();
        assert_eq!(ok.len(), 4);
        for bad in ["203.0.113.5", "0.0.0.0", "2001:db8::1", "maison"] {
            assert!(parse_trusted_proxies(&[bad.into()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn proxy_headers_are_seen() {
        assert!(!relayed(&HeaderMap::new()));
        for name in ["x-forwarded-for", "forwarded", "x-real-ip", "x-forwarded-proto", "x-forwarded-host", "via", "cf-connecting-ip", "true-client-ip"] {
            let mut h = HeaderMap::new();
            h.insert(name, HeaderValue::from_static("203.0.113.9"));
            assert!(relayed(&h), "{name}");
        }
    }

    /// Internet plein ne ferme pas la porte de la maison.
    #[test]
    fn places_are_kept_for_home() {
        let (all, outside) = (Arc::new(tokio::sync::Semaphore::new(5)), Arc::new(tokio::sync::Semaphore::new(3)));
        let held: Vec<Place> = (0..3).map(|_| place(&all, &outside, false).unwrap()).collect();
        assert!(place(&all, &outside, false).is_none());
        let home = (place(&all, &outside, true).unwrap(), place(&all, &outside, true).unwrap());
        assert!(place(&all, &outside, true).is_none());
        drop((held, home));
        assert_eq!((all.available_permits(), outside.available_permits()), (5, 3));
    }

    /// La box déclarée proxy : ce qu'elle dit de son client ne le met jamais à la maison.
    #[test]
    fn nobody_is_home_through_the_box() {
        use super::super::lan::Outside;
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let boxes = [ip("192.168.1.1")];
        let refused = Err((Outside::GatewayProxy, Some(boxes[0])));
        let trusted = [ip("127.0.0.1"), ip("192.168.1.1"), ip("192.168.1.2")];
        let of = |peer: &str, forwarded: &'static str| {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-for", HeaderValue::from_static(forwarded));
            let c = client_of(ip(peer), &h, &trusted);
            through_the_box(&c.chain, if c.ip == UNKNOWN { Err(Outside::SilentProxy) } else { Ok(super::super::auth::is_local(c.ip) && !c.relays) }, &boxes)
        };
        assert_eq!(of("192.168.1.1", "192.168.1.50"), refused);
        assert_eq!(of("::ffff:192.168.1.1", "192.168.1.50"), refused);
        assert_eq!(of("127.0.0.1", "192.168.1.50, 192.168.1.1"), refused, "notre nginx, derrière la box");
        assert_eq!(of("127.0.0.1", "192.168.1.50, 192.168.1.1, 192.168.1.2"), refused);
        assert_eq!(of("192.168.1.1", "203.0.113.7"), Ok(false));
        assert_eq!(of("127.0.0.1", "192.168.1.50"), Ok(true), "la maison, par notre nginx");
        assert_eq!(of("127.0.0.1", "192.168.1.50, 192.168.1.2"), Ok(true), "un vrai proxy de la maison");
        assert_eq!(through_the_box(&[ip("127.0.0.1")], Ok(true), &[ip("127.0.0.1")]), Ok(true));
        assert_eq!(through_the_box(&[], Ok(true), &boxes), Ok(true));
    }

    /// Plafonds par adresse : une place rendue se reprend.
    #[test]
    fn per_address_slots() {
        let c: Arc<Counter> = Arc::default();
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let held: Vec<Slot> = (0..3).map(|_| c.take(ip, 3).unwrap()).collect();
        assert!(c.take(ip, 3).is_none());
        assert!(c.take("203.0.113.10".parse().unwrap(), 3).is_some());
        drop(held);
        assert!(c.take(ip, 3).is_some());
        // Un abonné IPv6 change d'adresse à volonté dans son /64.
        let v6 = |s: &str| s.parse::<IpAddr>().unwrap();
        let _one = c.take(v6("2001:db8:1:2::1"), 1).unwrap();
        assert!(c.take(v6("2001:db8:1:2:ffff::9"), 1).is_none());
        assert!(c.take(v6("2001:db8:1:3::1"), 1).is_some());
        assert!(c.take(v6("fe80::1"), 1).is_some() && c.take(v6("fd00::1"), 1).is_some());
        drop(_one);
        assert!(c.0.lock().unwrap().is_empty(), "plus rien de compté une fois tout rendu");
    }
}
