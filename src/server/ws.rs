//! Canal temps réel d'un client (`/api/ws`) : authentification, appels, lectures groupées,
//! événements du hub, images et son des caméras.

use super::auth::{Granted, Origin};
use super::connlog::{ConnEvent, ConnRecord};
use super::media::Conn;
use super::Server;
use crate::api::{ClientMsg, ServerMsg, Welcome, PROTOCOL};
use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Délai pour s'authentifier après l'ouverture du canal.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// La session est revérifiée (expiration) à ce rythme ; une révocation, elle, est vue tout de suite.
const RECHECK: Duration = Duration::from_secs(30);
/// Messages en attente d'envoi vers un client lent.
const OUTBOX: usize = 512;

fn text(m: &ServerMsg) -> Message {
    Message::Text(serde_json::to_string(m).unwrap_or_default().into())
}

/// Une connexion, du premier message à la fermeture. `page_token` : session de l'app web (cookie),
/// reprise par un jeton vide.
pub async fn session(server: Arc<Server>, socket: WebSocket, mut from: Origin, preauth: super::http::PreAuth, page_token: Option<String>) {
    let (mut sink, mut stream) = socket.split();
    let mut changes = server.auth.changes();
    // 1. Authentification.
    let first = tokio::time::timeout(AUTH_TIMEOUT, stream.next()).await;
    let msg = match first {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<ClientMsg>(&t).ok(),
        _ => None,
    };
    let granted = match msg {
        Some(ClientMsg::Login { user, password, client, remember, protocol, code }) => {
            from.client = clean(&client);
            if protocol != PROTOCOL {
                let _ = sink.send(text(&ServerMsg::Denied { reason: version_mismatch(protocol), retry_after_s: None, need_code: false })).await;
                return;
            }
            server.auth.login(&user, &password, code.as_deref(), &from, remember, false).await
        }
        Some(ClientMsg::Resume { token, client, protocol }) => {
            from.client = clean(&client);
            if protocol != PROTOCOL {
                let _ = sink.send(text(&ServerMsg::Denied { reason: version_mismatch(protocol), retry_after_s: None, need_code: false })).await;
                return;
            }
            match (token.is_empty(), page_token) {
                (false, _) => server.auth.resume(&token, &from),
                (true, Some(t)) => server.auth.resume(&t, &from),
                // Cookie effacé par le navigateur : pas un essai de jeton.
                (true, None) => Err(super::auth::Denied::new("session fermée : reconnecte-toi")),
            }
        }
        _ => {
            let _ = sink.send(text(&ServerMsg::Denied { reason: "authentification attendue".into(), retry_after_s: None, need_code: false })).await;
            return;
        }
    };
    // Authentification terminée (acceptée ou non) : la place d'attente est rendue.
    drop(preauth);
    let granted = match granted {
        Ok(g) => g,
        Err(d) => {
            let _ = sink.send(text(&ServerMsg::Denied { reason: d.reason, retry_after_s: d.retry_after.map(|d| d.as_secs().max(1)), need_code: d.need_code })).await;
            let _ = sink.close().await;
            return;
        }
    };
    let welcome = Welcome {
        user: granted.user.clone(),
        token: granted.token.clone(),
        perms: granted.perms.clone(),
        default_credentials: granted.default_credentials,
        mfa: granted.mfa,
        server: server.server_info(),
        session: granted.short(),
    };
    if sink.send(text(&ServerMsg::Welcome(welcome))).await.is_err() {
        return;
    }
    let started = Instant::now();
    server.conns.record(ConnRecord::new(ConnEvent::WsOpen, from.ip).via(from.via).user(&granted.user).client(&from.client).session(&granted.short()));

    // 2. Envois : une seule tâche écrit sur la socket.
    let (tx, mut rx) = mpsc::channel::<Message>(OUTBOX);
    let mut writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let id = server.next_conn.fetch_add(1, Ordering::Relaxed);
    let conn = Arc::new(Conn::new(id, tx.clone(), granted, from.clone()));

    // Événements du hub.
    let events = {
        let mut rx = server.hub.events.subscribe();
        let tx = tx.clone();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let Ok(event) = serde_json::to_value(&ev) else { continue };
                        if tx.send(text(&ServerMsg::Event { event })).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
        })
    };
    // Images des caméras regardées.
    let pump = tokio::spawn(super::media::frame_pump(server.clone(), conn.clone()));

    // 3. Réception.
    let mut recheck = tokio::time::interval(RECHECK);
    recheck.tick().await;
    let reason = loop {
        tokio::select! {
            m = stream.next() => {
                let m = match m {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => break format!("erreur : {e}"),
                    None => break "fermé par le client".into(),
                };
                match m {
                    Message::Text(t) => {
                        let Ok(msg) = serde_json::from_str::<ClientMsg>(&t) else { continue };
                        match msg {
                            ClientMsg::Logout => {
                                let g = conn.granted();
                                server.auth.logout(&g.session_hash, &from);
                                break "déconnexion".into();
                            }
                            other => handle(&server, &conn, other).await,
                        }
                    }
                    Message::Close(_) => break "fermé par le client".into(),
                    _ => {}
                }
            }
            _ = recheck.tick() => if let Some(why) = no_longer_welcome(&server, &conn, &from, &tx).await { break why },
            Ok(()) = changes.changed() => if let Some(why) = no_longer_welcome(&server, &conn, &from, &tx).await { break why },
        }
    };
    conn.close();
    events.abort();
    pump.abort();
    server.media.disconnect(&server.hub, &conn);
    drop(tx);
    // Le temps de dire pourquoi, puis plus rien ne part : un téléchargement en cours garde sinon le canal.
    if tokio::time::timeout(Duration::from_secs(2), &mut writer).await.is_err() {
        writer.abort();
    }
    let g = conn.granted();
    let secs = started.elapsed().as_secs();
    server.conns.record(ConnRecord::new(ConnEvent::WsClose, from.ip).via(from.via).user(&g.user).client(&from.client).session(&g.short()).detail(format!("{reason}, {} min {} s", secs / 60, secs % 60)));
}

/// La session tient-elle toujours ? Sinon, le client en est averti, et le canal se ferme pour cette
/// raison.
async fn no_longer_welcome(server: &Arc<Server>, conn: &Arc<Conn>, from: &Origin, tx: &mpsc::Sender<Message>) -> Option<String> {
    let g = conn.granted();
    let record = |ev: ConnEvent, why: &str| server.conns.record(ConnRecord::new(ev, from.ip).via(from.via).user(&g.user).client(&from.client).session(&g.short()).detail(why));
    // Un client qui ne lit plus ne retarde pas la fermeture.
    let tell = |reason: &str| {
        let _ = tx.try_send(text(&ServerMsg::Closed { reason: reason.into() }));
    };
    if !server.auth.still_valid(&g.session_hash) {
        tell("session révoquée ou expirée : reconnecte-toi");
        record(ConnEvent::SessionRevoked, "canal fermé");
        return Some("session révoquée".into());
    }
    // Droits et avertissement à jour (identifiants changés depuis une autre session).
    let fresh = server.auth.refresh(&g.session_hash)?;
    // Double authentification désactivée (ou admin/admin remis) pendant la connexion : depuis Internet,
    // le canal se ferme, comme une nouvelle connexion serait refusée.
    if !fresh.allowed_outside() && !from.home {
        tell("depuis Internet, ce compte doit d'abord activer la double authentification et ne plus être admin/admin");
        record(ConnEvent::MfaRequired, "canal fermé : double authentification désactivée");
        return Some("double authentification désactivée".into());
    }
    conn.set_granted(fresh);
    None
}

pub(super) fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}

pub(super) fn version_mismatch(theirs: u32) -> String {
    format!("version du client incompatible (protocole {theirs}, serveur {PROTOCOL}) : mets à jour HomeSmart")
}

/// Un message après l'authentification.
async fn handle(server: &Arc<Server>, conn: &Arc<Conn>, msg: ClientMsg) {
    match msg {
        ClientMsg::Call { id, method, args } => {
            let (server, conn) = (server.clone(), conn.clone());
            // Chaque appel dans sa tâche : un appel lent (caméra) ne bloque pas les autres.
            tokio::spawn(async move {
                let reply = super::rpc::call(&server, &conn, id, &method, args).await;
                let msg = match reply {
                    Ok(v) => ServerMsg::Reply { id, ok: Some(v), err: None },
                    Err(e) => ServerMsg::Reply { id, ok: None, err: Some(format!("{e:#}")) },
                };
                conn.send(text(&msg)).await;
            });
        }
        ClientMsg::Get { id, keys } => {
            let (server, conn) = (server.clone(), conn.clone());
            tokio::spawn(async move {
                let values = super::rpc::get(&server, &conn, keys).await;
                conn.send(text(&ServerMsg::Values { id, values })).await;
            });
        }
        ClientMsg::Watch { cams } => conn.set_watch(cams),
        ClientMsg::FrameAck { cam, playback } => conn.ack(&cam, playback),
        ClientMsg::Login { .. } | ClientMsg::Resume { .. } | ClientMsg::Logout => {}
    }
}

/// Pour `rpc` : envoi d'un message texte.
pub(super) fn text_msg(m: &ServerMsg) -> Message {
    text(m)
}

/// Pour les essais et `rpc` : la session courante.
#[allow(dead_code)]
pub(super) fn granted_of(conn: &Conn) -> Granted {
    conn.granted()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Premier message d'un inconnu, avant tout mot de passe : imbriqué à l'excès, il est refusé, sans
    /// arrêter le serveur (RUSTSEC-2026-0650 : la limite de profondeur se contournait).
    #[test]
    fn a_deeply_nested_first_message_is_refused() {
        let mut nested = "1".to_string();
        for _ in 0..400 {
            let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120)).replace('\\', "\\u005c").replace('"', "\\u0022");
            nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
        }
        let m = format!(r#"{{"t":"call","id":1,"method":"x","args":{nested}}}"#);
        assert!(serde_json::from_str::<ClientMsg>(&m).is_err());
        let deep = format!(r#"{{"t":"call","id":1,"method":"x","args":{}1{}}}"#, "[".repeat(5000), "]".repeat(5000));
        assert!(serde_json::from_str::<ClientMsg>(&deep).is_err());
    }
}
