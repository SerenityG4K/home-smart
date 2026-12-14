//! HTTPS : acceptation des connexions (TLS seul), routes, en-têtes de sécurité, page web.

use super::auth::{Granted, Origin};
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
/// Nom du cookie de session de la page web.
const COOKIE: &str = "hs_session";
/// En-tête exigé sur toute requête qui modifie quelque chose (protection CSRF).
const CSRF_HEADER: &str = "x-homesmart";

/// Adresse de la connexion TCP.
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

/// Accepte les connexions : TLS obligatoire.
pub async fn accept_loop(server: Arc<Server>, listener: TcpListener, tls: Arc<rustls::ServerConfig>) -> anyhow::Result<()> {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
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
        let (server, acceptor, app) = (server.clone(), acceptor.clone(), app.clone());
        tokio::spawn(async move {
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
            if let Err(e) = conn.await {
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
        .route("/api/setup", post(web_setup))
        .route("/api/security", get(web_security))
        .route("/api/connections", get(web_connections))
        .route("/", get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/admin")]) }))
        .route("/admin", get(|| async { page("text/html; charset=utf-8", include_str!("web/index.html")) }))
        .route("/admin/app.js", get(|| async { page("text/javascript; charset=utf-8", include_str!("web/app.js")) }))
        .route("/admin/app.css", get(|| async { page("text/css; charset=utf-8", include_str!("web/app.css")) }))
        .fallback(|| async { (StatusCode::NOT_FOUND, "introuvable") })
        .layer(middleware::from_fn_with_state(server.clone(), security_headers))
        .with_state(server)
}

fn page(kind: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

/// En-têtes de sécurité sur toutes les réponses ; CSRF : toute modification exige notre en-tête
/// et, si le navigateur en donne une, une origine qui est la nôtre.
async fn security_headers(State(server): State<Arc<Server>>, req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if req.method() != Method::GET && req.method() != Method::HEAD && path.starts_with("/api/") {
        let has_csrf = req.headers().get(CSRF_HEADER).is_some();
        let origin_ok = req.headers().get(header::ORIGIN).and_then(|o| o.to_str().ok()).is_none_or(|o| same_origin(&server, req.headers(), o));
        if !has_csrf || !origin_ok {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": "requête refusée (protection contre les sites étrangers)" }))).into_response();
        }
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
    set(h, "content-security-policy", "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'");
    if path.starts_with("/api/") {
        set(h, "cache-control", "no-store");
    }
    res
}

/// Origine demandée par le navigateur = la nôtre (adresse demandée, ou adresse publique réglée).
fn same_origin(server: &Server, headers: &HeaderMap, origin: &str) -> bool {
    let origin = origin.trim_end_matches('/');
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    let ours = format!("https://{host}");
    origin.eq_ignore_ascii_case(&ours) || server.access().public_url.as_deref().is_some_and(|p| p.trim_end_matches('/').eq_ignore_ascii_case(origin))
}

/// Adresse réelle du client : celle de la connexion, ou celle donnée par un proxy de confiance
/// (`X-Forwarded-For`, lu de droite à gauche en sautant les proxys de confiance).
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpAddr]) -> (IpAddr, Option<IpAddr>) {
    let peer = canonical(peer);
    if !trusted.iter().any(|t| canonical(*t) == peer) {
        return (peer, None);
    }
    let forwarded: Vec<IpAddr> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .map(canonical)
        .collect();
    match forwarded.iter().rev().find(|ip| !trusted.iter().any(|t| canonical(*t) == **ip)) {
        Some(ip) => (*ip, Some(peer)),
        None => (peer, None),
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

pub fn origin_of(server: &Server, peer: SocketAddr, headers: &HeaderMap, client: &str) -> Origin {
    let (ip, via) = client_ip(peer.ip(), headers, &server.access().trusted_proxies);
    Origin { ip, via, client: client.chars().filter(|c| !c.is_control()).take(80).collect() }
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
    if let Some(o) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        if !same_origin(&server, &headers, o) {
            server.conns.record(ConnRecord::new(ConnEvent::OriginRefused, from.ip).via(from.via).detail(format!("origine {o}")));
            return (StatusCode::FORBIDDEN, "origine refusée").into_response();
        }
    }
    ws.max_message_size(16 << 20).max_frame_size(16 << 20).on_upgrade(move |socket| super::ws::session(server, socket, from))
}

// ---------- Page web ----------

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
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
    let token = cookie_token(headers).ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "non connecté"))?;
    server.auth.by_token(&token).ok_or_else(|| denied(StatusCode::UNAUTHORIZED, "session expirée"))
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
        Err(d) => {
            let mut res = (StatusCode::UNAUTHORIZED, Json(json!({ "error": d.reason, "need_code": d.need_code }))).into_response();
            if let Some(s) = d.retry_after {
                res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(s.as_secs().max(1)));
            }
            res
        }
    }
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

/// Nouveau secret et son QR code (image SVG en `data:`, permise par la CSP).
async fn web_mfa_start(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let g = match web_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let started = server.auth.mfa_start(&g.user, &g.session_hash).and_then(|(secret, uri)| Ok((super::totp::qr_svg(&uri)?, secret, uri)));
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
    let loopback_only = server.settings.listen.iter().all(|a| a.parse::<SocketAddr>().is_ok_and(|s| s.ip().is_loopback()));
    Json(json!({
        "public_url": access.public_url,
        "trusted_proxies": access.trusted_proxies.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
        "listen": server.settings.listen,
        "tls_mode": server.certs.mode(),
        "fingerprint": server.certs.fingerprint(),
        "loopback_only": loopback_only,
        "via_proxy": from.via.is_some(),
        "client_ip": from.ip.to_string(),
        "client_local": super::auth::is_local(from.ip),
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

#[derive(Deserialize)]
struct AccessForm {
    #[serde(default)]
    public_url: String,
    #[serde(default)]
    trusted_proxies: Vec<String>,
}

async fn web_set_access(State(server): State<Arc<Server>>, headers: HeaderMap, Json(f): Json<AccessForm>) -> Response {
    let g = match security_session(&server, &headers) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let url = match super::normalize_public_url(&f.public_url) {
        Ok(u) => u,
        Err(e) => return denied(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    let mut proxies = Vec::new();
    for p in f.trusted_proxies.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        match p.parse::<IpAddr>() {
            Ok(ip) => proxies.push(ip),
            Err(_) => return denied(StatusCode::BAD_REQUEST, format!("« {p} » n'est pas une adresse IP")),
        }
    }
    match server.set_access(url, proxies, &g.user) {
        Ok(a) => Json(json!({ "public_url": a.public_url, "trusted_proxies": a.trusted_proxies.iter().map(|p| p.to_string()).collect::<Vec<_>>() })).into_response(),
        Err(e) => denied(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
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

    #[test]
    fn cookie_is_read() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; hs_session=abc; b=2"));
        assert_eq!(cookie_token(&h).as_deref(), Some("abc"));
        let c = session_cookie("abc", 60);
        let c = c.to_str().unwrap();
        assert!(c.contains("Secure") && c.contains("HttpOnly") && c.contains("SameSite=Strict"), "{c}");
    }
}
