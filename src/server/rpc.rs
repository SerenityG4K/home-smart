//! Répartiteur des appels du client : chaque méthode du hub dont l'interface a besoin, avec le
//! droit qu'elle exige. Tout ce qui est fait au nom d'un client est journalisé avec son auteur
//! (`journal::ACTOR` : compte, adresse, client).
//!
//! Les secrets (clé locale Tuya, mots de passe des caméras et des aspirateurs, secret
//! d'appairage, empreintes du mot de passe TP-Link) ne quittent jamais le serveur : ils sont
//! remplacés par `REDACTED` à la lecture, et `REDACTED` renvoyé par le client veut dire
//! « inchangé ».

use super::media::{self, Conn};
pub use crate::server_types::{CloudChoice, CloudStep, JournalDelta};
use super::Server;
use crate::api::{GetKey, GotValue, Perm, ServerMsg};
use crate::hub::{Level, Source};
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Local, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use crate::native::Protocol;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Ce que le client reçoit à la place d'un secret.
pub const REDACTED: &str = "••••••••";
/// Champs secrets des configurations envoyées au client.
const SECRET_FIELDS: [&str; 6] = ["key", "password", "token", "secret", "md5", "sha256"];

const U: Source = Source::User;

/// Lectures (permises par `Get`, et avec le seul droit « Voir »).
const READS: &[&str] = &[
    "alert_stats", "alerts", "alerts_after", "camera", "camera_analysis", "camera_config", "camera_listening", "camera_motion", "camera_motion_region", "devices_brief",
    "camera_playback", "camera_tamper", "camera_vision", "cameras", "config_of", "discovered", "ffmpeg_status", "house", "is_vacuum", "journal_len",
    "journal_path", "journal_sync", "known_faces", "list", "prefs", "presence_day", "problems", "recent_problems", "scenarios", "schedules", "vacuum",
    "vacuum_config", "vacuums", "view", "vision_armed", "vision_events", "vision_settings", "vision_status", "energy_store", "session", "cloud_state",
    "freebox", "freebox_paired", "freebox_devices", "freebox_calls", "ha", "ha_devices", "native", "recording",
];

/// Droit exigé par une méthode (`None` : méthode inconnue).
fn perm_of(method: &str) -> Option<Perm> {
    if READS.contains(&method) {
        return Some(Perm::View);
    }
    Some(match method {
        // Lectures lentes (caméra interrogée) : appels, mais « Voir ».
        "camera_agent" | "camera_alarm" | "camera_auto_track" | "camera_encoders" | "camera_imaging" | "camera_recording_days" | "camera_tapo_sd" | "camera_thumbnail"
        | "camera_scan_day" | "rec_days" | "rec_day" | "rec_thumbnail" | "download" | "change_credentials" | "sessions" | "revoke_session" | "logout_others" | "push_state" | "push_subscribe" | "push_remove" | "push_test" | "ha_catalog" | "ha_actions" => Perm::View,
        "power" | "set_dps" | "set_countdown" | "refresh" | "vacuum_command" | "dismiss_problem" | "log" | "freebox_calls_read" | "ha_set" | "ha_power" | "ha_refresh"
        | "ha_run" => Perm::Control,
        "camera_want" | "camera_move" | "camera_home" | "camera_goto_preset" | "camera_save_preset" | "camera_remove_preset" | "camera_snapshot" | "camera_stop" | "camera_retry"
        | "camera_play_recording" | "camera_pause_playback" | "camera_stop_playback" | "camera_export_recording" | "camera_cancel_export" | "camera_clear_export"
        | "rec_play" | "rec_export" | "camera_trigger_alarm" | "camera_set_auto_track" | "listen" | "set_vision_armed" | "enroll_face" | "enroll_face_photo" | "rename_face" | "remove_face" => Perm::Cameras,
        "add" | "update" | "remove" | "set_safety" | "save_schedule" | "delete_schedule" | "trigger_scan" | "set_house" | "set_prefs" | "add_scenario" | "remove_scenario"
        | "set_scenario_enabled" | "add_camera" | "update_camera" | "remove_camera" | "test_camera" | "scan_cameras" | "pair_camera" | "set_camera_vision"
        | "set_camera_motion" | "set_camera_record" | "set_recording" | "rec_delete" | "set_camera_tamper" | "set_camera_tapo_password" | "set_camera_agent_settings" | "camera_set_alarm" | "camera_set_encoder"
        | "camera_set_imaging" | "install_ffmpeg" | "refresh_ffmpeg" | "install_vision_models" | "install_listen_models" | "set_vision_accel" | "set_vision_person_model"
        | "add_vacuum" | "update_vacuum" | "remove_vacuum" | "test_vacuum_link" | "vacuum_scan" | "cloud_start" | "cloud_cancel" | "cloud_import" | "demo_action"
        | "freebox_pair" | "freebox_pair_cancel" | "freebox_remove" | "freebox_wifi" | "freebox_reboot" | "ha_install" | "ha_restart" | "ha_remove_module"
        | "ha_check_update" | "ha_update" | "ha_rollback"
        | "ha_open" | "ha_next" | "ha_abort" | "ha_show" | "ha_prefs" | "ha_remove_entry" | "ha_reload_entry" | "native_ports"
        | "native_start" | "native_remove" | "native_pair" | "native_free" | "native_answer" | "native_forget" | "native_reset" | "native_region"
        | "native_access" => Perm::Settings,
        "security_info" | "connections" | "restart_server" => Perm::Security,
        _ => return None,
    })
}

async fn thumbnail(frame: crate::camera::Frame) -> Result<Value> {
    let (jpeg, w, h) = tokio::task::spawn_blocking(move || media::encode_jpeg(&frame, 0)).await??;
    ok(json!({ "width": w, "height": h, "jpeg": B64.encode(jpeg) }))
}

fn args<T: DeserializeOwned>(a: Value) -> Result<T> {
    // Sans argument : `null` vaut une liste vide.
    let a = if a.is_null() { Value::Array(Vec::new()) } else { a };
    serde_json::from_value(a).map_err(|e| anyhow!("arguments invalides : {e}"))
}

/// Dates venues d'un client : aux limites du calendrier, le moindre calcul déborde et arrêterait le
/// serveur entier.
fn plausible<D: chrono::Datelike>(dates: &[D]) -> Result<()> {
    if dates.iter().any(|d| !(2000..=2100).contains(&d.year())) {
        bail!("date invalide");
    }
    Ok(())
}

fn ok<T: Serialize>(v: T) -> Result<Value> {
    Ok(serde_json::to_value(v)?)
}

/// Un appel, droit vérifié, auteur noté.
pub async fn call(server: &Arc<Server>, conn: &Arc<Conn>, id: u64, method: &str, a: Value) -> Result<Value> {
    let perm = perm_of(method).ok_or_else(|| anyhow!("méthode inconnue : {method}"))?;
    let g = conn.granted();
    if conn.is_closed() {
        bail!("session fermée");
    }
    if !g.can(perm) {
        bail!("droit « {} » nécessaire", perm.label());
    }
    crate::journal::ACTOR.scope(conn.actor(), dispatch(server, conn, id, method, a)).await
}

/// Lectures groupées : seules les valeurs changées reviennent.
pub async fn get(server: &Arc<Server>, conn: &Arc<Conn>, keys: Vec<GetKey>) -> Vec<GotValue> {
    let mut out = Vec::new();
    let can_view = conn.granted().can(Perm::View);
    for (index, k) in keys.into_iter().enumerate().take(256) {
        if !can_view || !READS.contains(&k.method.as_str()) {
            continue;
        }
        let v = crate::journal::ACTOR.scope(conn.actor(), dispatch(server, conn, 0, &k.method, k.args)).await;
        let value = match v {
            Ok(v) => v,
            Err(e) => json!({ "__error": format!("{e:#}") }),
        };
        let text = serde_json::to_string(&value).unwrap_or_default();
        let hash = crate::api::value_hash(&text);
        if hash != k.hash {
            out.push(GotValue { index, hash, value });
        }
    }
    out
}

/// Remplace les secrets d'une configuration par `REDACTED`.
pub fn redact(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if SECRET_FIELDS.contains(&k.as_str()) {
                    if x.as_str().is_some_and(|s| !s.is_empty()) {
                        *x = Value::String(REDACTED.into());
                    }
                } else if k != "schema" {
                    redact(x);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact),
        _ => {}
    }
}

/// Remet les secrets à la place des `REDACTED` renvoyés par le client (valeur rangée au même
/// endroit dans `stored`), ou retire le champ s'il n'y en a pas.
pub fn restore(v: &mut Value, stored: &Value) {
    match v {
        Value::Object(m) => {
            let keys: Vec<String> = m.keys().cloned().collect();
            for k in keys {
                let s = stored.get(&k).unwrap_or(&Value::Null);
                let x = m.get_mut(&k).unwrap();
                if x.as_str() == Some(REDACTED) {
                    match s.as_str() {
                        Some(real) => *x = Value::String(real.to_string()),
                        None => {
                            m.remove(&k);
                        }
                    }
                } else {
                    restore(x, s);
                }
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter_mut().enumerate() {
                restore(x, stored.get(i).unwrap_or(&Value::Null));
            }
        }
        _ => {}
    }
}

fn redacted<T: Serialize>(x: T) -> Result<Value> {
    let mut v = serde_json::to_value(x)?;
    redact(&mut v);
    Ok(v)
}

/// Destination d'un appareil, d'une caméra ou d'un aspirateur : un secret masqué n'y est remis que
/// si elle n'a pas changé (sinon un client enverrait le vrai mot de passe à l'adresse de son choix).
const DEVICE_TARGET: &[&str] = &["ip", "port"];
const CAMERA_TARGET: &[&str] = &["host", "rtsp_port", "onvif_port"];
const VACUUM_TARGET: &[&str] = &["link/host", "link/port", "link/family"];
const LINK_TARGET: &[&str] = &["host", "port", "family"];

fn has_redacted(v: &Value) -> bool {
    match v {
        Value::String(s) => s == REDACTED,
        Value::Object(m) => m.values().any(has_redacted),
        Value::Array(a) => a.iter().any(has_redacted),
        _ => false,
    }
}

fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('/').try_fold(v, |x, k| x.get(k)).filter(|x| !x.is_null())
}

/// Refuse un secret masqué renvoyé avec une autre destination que celle rangée.
fn same_target(incoming: &Value, stored: &Value, target: &[&str]) -> Result<()> {
    if !has_redacted(incoming) {
        return Ok(());
    }
    for path in target {
        let new = at(incoming, path);
        // Absent (correctif partiel) ou vide (redécouverte automatique) : destination inchangée.
        let Some(new) = new.filter(|x| x.as_str() != Some("")) else { continue };
        if at(stored, path) != Some(new) {
            bail!("adresse ou port changé : ressaisis le mot de passe (ou la clé) pour cette nouvelle destination");
        }
    }
    Ok(())
}

/// Argument n°`i` d'une liste, secrets remis depuis `stored` (si la destination `target` est
/// inchangée).
fn restored<T: DeserializeOwned, S: Serialize>(a: &mut Value, i: usize, stored: Option<S>, target: &[&str]) -> Result<T> {
    let arg = a.get_mut(i).ok_or_else(|| anyhow!("argument {i} manquant"))?;
    let stored = match stored {
        Some(s) => serde_json::to_value(s)?,
        None => Value::Null,
    };
    same_target(arg, &stored, target)?;
    restore(arg, &stored);
    serde_json::from_value(arg.take()).map_err(|e| anyhow!("argument {i} invalide : {e}"))
}

/// Argument n°`i` d'une liste. Jamais `a[i]` : une liste trop courte arrêterait le serveur.
fn arg<T: DeserializeOwned>(a: &Value, i: usize) -> Result<T> {
    let v = a.get(i).ok_or_else(|| anyhow!("argument {i} manquant"))?;
    T::deserialize(v).map_err(|e| anyhow!("argument {i} invalide : {e}"))
}

fn id_of(a: &Value, i: usize) -> String {
    a.get(i).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

/// Champ `field` (texte) de l'argument n°`i`.
fn field_of(a: &Value, i: usize, field: &str) -> String {
    a.get(i).and_then(|x| x.get(field)).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

/// Entrées du journal avec leur numéro (que la sérialisation du journal omet).
fn numbered(list: Vec<crate::hub::Alert>) -> Vec<(u64, crate::hub::Alert)> {
    list.into_iter().map(|e| (e.id, e)).collect()
}

#[derive(Deserialize)]
struct JournalSync {
    after: u64,
    limit: usize,
}


async fn dispatch(server: &Arc<Server>, conn: &Arc<Conn>, call_id: u64, method: &str, a: Value) -> Result<Value> {
    let hub = &server.hub;
    let mut a = if a.is_null() { Value::Array(Vec::new()) } else { a };
    match method {
        // ----- Session et sécurité -----
        "session" => {
            let g = conn.granted();
            ok(json!({ "user": g.user, "perms": g.perms, "default_credentials": g.default_credentials, "session": g.short() }))
        }
        "sessions" => {
            let g = conn.granted();
            ok(server.auth.sessions(&g.user, &g.session_hash))
        }
        "revoke_session" => {
            let (sid,): (String,) = args(a)?;
            let g = conn.granted();
            server.auth.revoke(&g.user, &sid, &conn.origin)?;
            ok(())
        }
        "change_credentials" => {
            let (current, name, password): (String, String, String) = args(a)?;
            let g = conn.granted();
            let name = server.auth.change_credentials(&g.user, &current, &name, &password, &g.session_hash, &conn.origin).await?;
            if let Some(fresh) = server.auth.refresh(&g.session_hash) {
                conn.set_granted(fresh);
            }
            ok(name)
        }
        // Alertes de l'app web, app fermée.
        "push_state" => {
            let (endpoint,): (Option<String>,) = args(a)?;
            super::push::state(server, &conn.granted(), endpoint.as_deref())
        }
        "push_subscribe" => {
            let (keys, level): (super::push::Keys, super::push::Wanted) = args(a)?;
            super::push::subscribe(server, &conn.granted(), &conn.origin.client, keys, level)
        }
        "push_remove" => {
            let (id,): (String,) = args(a)?;
            super::push::remove(server, &conn.granted(), &id)?;
            ok(())
        }
        "push_test" => {
            let (id,): (String,) = args(a)?;
            super::push::test(server, &conn.granted(), &id).await?;
            ok(())
        }
        "security_info" => ok(server.security_info()),
        // Après la mise à jour des programmes par le client de bureau (serveur sur ce PC).
        "restart_server" => {
            let (why,): (String,) = args(a)?;
            let why: String = why.chars().take(200).collect();
            hub.log(Level::Warning, Source::Security, "", format!("Redémarrage du serveur demandé par le client : {why}"));
            server.restart_soon();
            ok(true)
        }
        "connections" => {
            let (f,): (super::connlog::ConnFilter,) = args(a)?;
            ok(server.conns.query(&f))
        }

        // ----- Appareils -----
        "list" => ok(hub.list()),
        "devices_brief" => ok(hub.devices_brief()),
        "view" => {
            let (id,): (String,) = args(a)?;
            ok(hub.view(&id))
        }
        "config_of" => {
            let (id,): (String,) = args(a)?;
            redacted(hub.config_of(&id))
        }
        "discovered" => ok(hub.discovered()),
        "trigger_scan" => {
            hub.trigger_scan();
            ok(())
        }
        "power" => {
            let (id, on, dp): (String, bool, Option<String>) = args(a)?;
            ok(hub.power(&id, on, dp, U).await?)
        }
        "set_dps" => {
            let (id, dps): (String, Map<String, Value>) = args(a)?;
            ok(hub.set_dps(&id, dps, U).await?)
        }
        "set_countdown" => {
            let (id, secs): (String, u64) = args(a)?;
            ok(hub.set_countdown(&id, secs, U).await?)
        }
        "refresh" => {
            let (id,): (String,) = args(a)?;
            ok(hub.refresh(&id)?)
        }
        "add" => {
            let stored = hub.config_of(&field_of(&a, 0, "id"));
            let cfg: crate::config::DeviceConfig = restored(&mut a, 0, stored, DEVICE_TARGET)?;
            redacted(hub.add(cfg)?)
        }
        "update" => {
            let id = id_of(&a, 0);
            let stored = hub.config_of(&id);
            let patch: crate::hub::DevicePatch = restored(&mut a, 1, stored, DEVICE_TARGET)?;
            ok(hub.update(&id, patch)?)
        }
        "remove" => {
            let (id,): (String,) = args(a)?;
            ok(hub.remove(&id)?)
        }
        "set_safety" => {
            let (id, safety): (String, crate::automation::Safety) = args(a)?;
            ok(hub.set_safety(&id, safety)?)
        }
        "schedules" => ok(hub.schedules()),
        "save_schedule" => {
            let (s,): (crate::automation::Schedule,) = args(a)?;
            ok(hub.save_schedule(s)?)
        }
        "delete_schedule" => {
            let (id,): (u64,) = args(a)?;
            hub.delete_schedule(id);
            ok(())
        }
        "energy_store" => ok(hub.energy(|e| e.to_json())),
        "house" => ok(hub.house()),
        "set_house" => {
            let (plan, what, key): (crate::house::HousePlan, String, String) = args(a)?;
            hub.set_house(plan, &what, &key);
            ok(())
        }
        "prefs" => ok(hub.prefs()),
        "set_prefs" => {
            let (p,): (crate::config::Prefs,) = args(a)?;
            hub.set_prefs(p);
            ok(())
        }

        // ----- Journal -----
        "log" => {
            let (level, device, message): (Level, String, String) = args(a)?;
            hub.log(level, U, &device, message);
            ok(())
        }
        "alerts" => {
            let (limit,): (usize,) = args(a)?;
            ok(numbered(hub.alerts(limit.min(20_000))))
        }
        "alerts_after" => {
            let (since,): (u64,) = args(a)?;
            ok(numbered(hub.alerts_after(since)))
        }
        "alert_stats" => {
            let (since,): (u64,) = args(a)?;
            ok(hub.alert_stats(since))
        }
        "journal_len" => ok(hub.journal_len()),
        "journal_path" => ok(hub.journal_path()),
        "journal_sync" => {
            let (s,): (JournalSync,) = args(a)?;
            let limit = s.limit.clamp(1, 20_000);
            let (last_id, _) = hub.alert_stats(0);
            let len = hub.journal_len();
            let reset = s.after == 0 || s.after > last_id || last_id - s.after > limit as u64;
            let mut entries = if reset { hub.alerts(limit) } else { hub.alerts_after(s.after) };
            if !reset {
                // Les dernières entrées peuvent encore changer (regroupement d'un réglage en rafale).
                for e in hub.alerts(3) {
                    if e.id <= s.after {
                        entries.push(e);
                    }
                }
            }
            ok(JournalDelta { reset, last_id, len, entries: numbered(entries) })
        }
        "recent_problems" => {
            let (limit, days): (usize, i64) = args(a)?;
            ok(numbered(hub.recent_problems(limit, days)))
        }
        "problems" => ok(hub.problems()),
        "dismiss_problem" => {
            let (id,): (u64,) = args(a)?;
            hub.dismiss_problem(id, U);
            ok(())
        }

        // ----- Scénarios -----
        "scenarios" => ok(hub.scenarios()),
        "add_scenario" => {
            let (s,): (crate::automation::Scenario,) = args(a)?;
            ok(hub.add_scenario(s, U)?)
        }
        "remove_scenario" => {
            let (id,): (u64,) = args(a)?;
            hub.remove_scenario(id, U);
            ok(())
        }
        "set_scenario_enabled" => {
            let (id, on): (u64, bool) = args(a)?;
            hub.set_scenario_enabled(id, on, U);
            ok(())
        }

        // ----- Caméras -----
        "cameras" => ok(hub.cameras()),
        "camera" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera(&id))
        }
        "camera_config" => {
            let (id,): (String,) = args(a)?;
            redacted(hub.camera_config(&id))
        }
        "camera_want" => {
            let (id, q): (String, crate::camera::Quality) = args(a)?;
            hub.camera_want(&id, q);
            ok(())
        }
        "add_camera" => {
            let stored = hub.camera_config(&field_of(&a, 0, "id"));
            let cfg: crate::camera::CameraConfig = restored(&mut a, 0, stored, CAMERA_TARGET)?;
            ok(hub.add_camera(cfg, U)?)
        }
        "test_camera" => {
            let stored = hub.camera_config(&field_of(&a, 0, "id"));
            let cfg: crate::camera::CameraConfig = restored(&mut a, 0, stored, CAMERA_TARGET)?;
            ok(hub.test_camera(&cfg, U).await)
        }
        "pair_camera" => {
            let stored = hub.camera_config(&field_of(&a, 0, "id"));
            let cfg: crate::camera::CameraConfig = restored(&mut a, 0, stored, CAMERA_TARGET)?;
            let (port, code): (u16, String) = (arg(&a, 1)?, arg(&a, 2)?);
            ok(hub.pair_camera(cfg, port, code, U).await?)
        }
        "update_camera" => {
            let (id, mut patch): (String, crate::hub::CameraPatch) = args(a)?;
            // Renvoyé masqué, le mot de passe n'a pas été retapé : `update_camera` en tient compte.
            if patch.password.as_deref() == Some(REDACTED) {
                patch.password = None;
            }
            ok(hub.update_camera(&id, patch, U)?)
        }
        "remove_camera" => {
            let (id,): (String,) = args(a)?;
            ok(hub.remove_camera(&id, U)?)
        }
        "scan_cameras" => ok(hub.scan_cameras(U).await),
        "camera_stop" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_stop(&id, U).await?)
        }
        "camera_retry" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_retry(&id, U)?)
        }
        "camera_move" => {
            let (id, pan, tilt): (String, f32, f32) = args(a)?;
            ok(hub.camera_move(&id, pan, tilt, U).await?)
        }
        "camera_home" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_home(&id, U).await?)
        }
        "camera_goto_preset" => {
            let (id, token): (String, String) = args(a)?;
            ok(hub.camera_goto_preset(&id, &token, U).await?)
        }
        "camera_save_preset" => {
            let (id, name): (String, String) = args(a)?;
            ok(hub.camera_save_preset(&id, &name, U).await?)
        }
        "camera_remove_preset" => {
            let (id, token): (String, String) = args(a)?;
            ok(hub.camera_remove_preset(&id, &token, U).await?)
        }
        "camera_snapshot" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_snapshot(&id, U).await?)
        }
        "listen" => {
            let (id, playback, on): (String, bool, bool) = args(a)?;
            server.media.listen(hub, conn, &id, playback, on)?;
            ok(())
        }
        "camera_encoders" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_encoders(&id).await?)
        }
        "camera_set_encoder" => {
            let (id, q, new): (String, crate::camera::Quality, crate::hub::EncoderConfig) = args(a)?;
            ok(hub.camera_set_encoder(&id, q, new, U).await?)
        }
        "camera_imaging" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_imaging(&id).await?)
        }
        "camera_set_imaging" => {
            let (id, before, after): (String, crate::camera::onvif::ImagingSettings, crate::camera::onvif::ImagingSettings) = args(a)?;
            ok(hub.camera_set_imaging(&id, before, after, U).await?)
        }
        "camera_agent" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_agent(&id).await?)
        }
        "set_camera_agent_settings" => {
            let (id, before, after): (String, homesmart_cam_proto::Settings, homesmart_cam_proto::Settings) = args(a)?;
            ok(hub.set_camera_agent_settings(&id, before, after, U).await?)
        }
        "camera_motion" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_motion(&id))
        }
        "set_camera_motion" => {
            let (id, m): (String, crate::camera::MotionConfig) = args(a)?;
            ok(hub.set_camera_motion(&id, m, U)?)
        }
        "camera_motion_region" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_motion_region(&id))
        }
        "camera_tamper" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_tamper(&id))
        }
        "set_camera_tamper" => {
            let (id, t): (String, crate::camera::TamperConfig) = args(a)?;
            ok(hub.set_camera_tamper(&id, t, U).await?)
        }
        "set_camera_tapo_password" => {
            let (id, password): (String, String) = args(a)?;
            ok(hub.set_camera_tapo_password(&id, &password, U).await?)
        }
        "camera_alarm" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_alarm(&id).await?)
        }
        "camera_set_alarm" => {
            let (id, al): (String, crate::tplink::camera::AlarmConfig) = args(a)?;
            ok(hub.camera_set_alarm(&id, al, U).await?)
        }
        "camera_trigger_alarm" => {
            let (id, on): (String, bool) = args(a)?;
            ok(hub.camera_trigger_alarm(&id, on, U).await?)
        }
        "camera_tapo_sd" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_tapo_sd(&id).await?)
        }
        "camera_auto_track" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_auto_track(&id).await?)
        }
        "camera_set_auto_track" => {
            let (id, on): (String, bool) = args(a)?;
            ok(hub.camera_set_auto_track(&id, on, U).await?)
        }
        "ffmpeg_status" => ok(hub.ffmpeg_status()),
        "install_ffmpeg" => {
            hub.install_ffmpeg(U);
            ok(())
        }
        "refresh_ffmpeg" => {
            hub.refresh_ffmpeg(U);
            ok(())
        }

        // ----- Enregistrements -----
        "camera_recording_days" => {
            let (id, dates): (String, Vec<NaiveDate>) = args(a)?;
            plausible(&dates)?;
            ok(hub.camera_recording_days(&id, dates).await?)
        }
        "camera_scan_day" => {
            let (id, date, prev): (String, NaiveDate, Option<crate::camera::playback::DayFootage>) = args(a)?;
            plausible(&[date])?;
            if let Some(p) = &prev {
                plausible(&[p.date])?;
                plausible(p.scanned_at.as_slice())?;
                plausible(&p.clips.iter().flat_map(|c| [c.start, c.end]).collect::<Vec<_>>())?;
            }
            let c = conn.clone();
            let progress = move |d: &crate::camera::playback::DayFootage| {
                if let Ok(value) = serde_json::to_value(d) {
                    let msg = super::ws::text_msg(&ServerMsg::Progress { id: call_id, value });
                    let c = c.clone();
                    tokio::spawn(async move { c.send(msg).await });
                }
            };
            ok(hub.camera_scan_day(&id, date, prev, progress).await?)
        }
        "camera_thumbnail" => {
            let (id, at, w, h): (String, DateTime<Utc>, u32, u32) = args(a)?;
            plausible(&[at])?;
            thumbnail(hub.camera_thumbnail(&id, at, w, h).await?).await
        }
        // Enregistrements gardés par HomeSmart sur son disque.
        "recording" => ok(hub.recording().await),
        "set_recording" => {
            let (s,): (crate::camera::footage::RecordingSettings,) = args(a)?;
            ok(hub.set_recording(s, U).await?)
        }
        "set_camera_record" => {
            let (id, c): (String, crate::camera::footage::RecordConfig) = args(a)?;
            ok(hub.set_camera_record(&id, c, U)?)
        }
        "rec_days" => {
            let (id, dates): (String, Vec<NaiveDate>) = args(a)?;
            plausible(&dates)?;
            ok(hub.footage_days(&id, dates).await?)
        }
        "rec_day" => {
            let (id, date): (String, NaiveDate) = args(a)?;
            plausible(&[date])?;
            ok(hub.footage_day(&id, date).await?)
        }
        "rec_thumbnail" => {
            let (id, at, w, h): (String, DateTime<Utc>, u32, u32) = args(a)?;
            plausible(&[at])?;
            thumbnail(hub.footage_thumbnail(&id, at, w, h).await?).await
        }
        "rec_play" => {
            let (id, start, end): (String, DateTime<Local>, DateTime<Local>) = args(a)?;
            plausible(&[start, end])?;
            ok(hub.play_footage(&id, start, end, U).await?)
        }
        "rec_export" => {
            let (id, start, end): (String, DateTime<Local>, DateTime<Local>) = args(a)?;
            plausible(&[start, end])?;
            ok(hub.export_footage(&id, start, end, U).await?)
        }
        "rec_delete" => {
            let (folder, day): (String, Option<NaiveDate>) = args(a)?;
            plausible(day.as_slice())?;
            ok(hub.delete_footage(&folder, day, U).await?)
        }
        "camera_playback" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_playback(&id))
        }
        "camera_play_recording" => {
            let (id, start, end, origin): (String, DateTime<Local>, DateTime<Local>, DateTime<Local>) = args(a)?;
            plausible(&[start, end, origin])?;
            ok(hub.camera_play_recording(&id, start, end, origin, U)?)
        }
        "camera_pause_playback" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_pause_playback(&id, U)?)
        }
        "camera_stop_playback" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_stop_playback(&id, U)?)
        }
        "camera_export_recording" => {
            let (id, start, end): (String, DateTime<Local>, DateTime<Local>) = args(a)?;
            plausible(&[start, end])?;
            ok(hub.camera_export_recording(&id, start, end, U)?)
        }
        "camera_cancel_export" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_cancel_export(&id, U)?)
        }
        "camera_clear_export" => {
            let (id,): (String,) = args(a)?;
            hub.camera_clear_export(&id);
            ok(())
        }
        "download" => {
            // Le client choisit le numéro du transfert : ses morceaux peuvent arriver avant la réponse.
            let (path, transfer): (std::path::PathBuf, u64) = args(a)?;
            let (size, name) = media::start_download(conn, &path, transfer)?;
            ok(json!({ "transfer": transfer, "size": size, "name": name }))
        }

        // ----- Vision -----
        "camera_vision" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_vision(&id))
        }
        "set_camera_vision" => {
            let (id, v): (String, crate::vision::CameraVision) = args(a)?;
            ok(hub.set_camera_vision(&id, v, U)?)
        }
        "camera_analysis" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_analysis(&id))
        }
        "camera_listening" => {
            let (id,): (String,) = args(a)?;
            ok(hub.camera_listening(&id))
        }
        "vision_status" => ok(hub.vision_status()),
        "vision_settings" => ok(hub.vision_settings()),
        "vision_armed" => ok(hub.vision_armed()),
        "set_vision_armed" => {
            let (on,): (bool,) = args(a)?;
            hub.set_vision_armed(on, U);
            ok(())
        }
        "set_vision_accel" => {
            let (accel,): (crate::vision::engine::Accel,) = args(a)?;
            hub.set_vision_accel(accel, U);
            ok(())
        }
        "set_vision_person_model" => {
            let (pm,): (crate::vision::PersonModel,) = args(a)?;
            hub.set_vision_person_model(pm, U);
            ok(())
        }
        "install_vision_models" => {
            hub.install_vision_models(U);
            ok(())
        }
        "install_listen_models" => {
            let (sounds, speech): (bool, bool) = args(a)?;
            hub.install_listen_models(sounds, speech, U);
            ok(())
        }
        "vision_events" => {
            let (cam, limit): (String, usize) = args(a)?;
            ok(hub.vision_events(&cam, limit))
        }
        "presence_day" => {
            let (cam, date): (String, NaiveDate) = args(a)?;
            plausible(&[date])?;
            ok(hub.presence_day(&cam, date).to_vec())
        }
        "known_faces" => ok(hub.known_faces()),
        "enroll_face" => {
            let (cam, track, name): (String, u32, String) = args(a)?;
            ok(hub.enroll_face(&cam, track, &name, U)?)
        }
        "enroll_face_photo" => {
            let (name, file_name, data): (String, String, String) = args(a)?;
            let bytes = B64.decode(data.as_bytes()).context("photo abîmée")?;
            if bytes.len() > 12 << 20 {
                bail!("photo trop lourde (12 Mo au plus)");
            }
            let ext = std::path::Path::new(&file_name).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).filter(|e| ["jpg", "jpeg", "png"].contains(&e.as_str())).unwrap_or_else(|| "jpg".into());
            let dir = server.paths.upload_dir();
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("visage-{}-{}.{ext}", conn.id, call_id));
            crate::protect::write_private(&path, &bytes)?;
            let r = hub.enroll_face_photo(&path, &name, U);
            let _ = std::fs::remove_file(&path);
            ok(r?)
        }
        "rename_face" => {
            let (id, name): (String, String) = args(a)?;
            ok(hub.rename_face(&id, &name, U)?)
        }
        "remove_face" => {
            let (id,): (String,) = args(a)?;
            ok(hub.remove_face(&id, U)?)
        }

        // ----- Aspirateurs -----
        "vacuums" => ok(hub.vacuums()),
        "vacuum" => {
            let (id,): (String,) = args(a)?;
            ok(hub.vacuum(&id))
        }
        "is_vacuum" => {
            let (id,): (String,) = args(a)?;
            ok(hub.is_vacuum(&id))
        }
        "vacuum_config" => {
            let (id,): (String,) = args(a)?;
            redacted(hub.vacuum_config(&id))
        }
        "vacuum_command" => {
            let (id, cmd): (String, crate::vacuum::Command) = args(a)?;
            ok(hub.vacuum_command(&id, cmd, U).await?)
        }
        "add_vacuum" => {
            let stored = hub.vacuum_config(&field_of(&a, 0, "id"));
            let cfg: crate::vacuum::VacuumConfig = restored(&mut a, 0, stored, VACUUM_TARGET)?;
            ok(hub.add_vacuum(cfg, U)?)
        }
        "update_vacuum" => {
            let id = id_of(&a, 0);
            let stored = hub.vacuum_config(&id);
            let patch: crate::hub::VacuumPatch = restored(&mut a, 1, stored, VACUUM_TARGET)?;
            ok(hub.update_vacuum(&id, patch, U)?)
        }
        "remove_vacuum" => {
            let (id,): (String,) = args(a)?;
            ok(hub.remove_vacuum(&id, U)?)
        }
        "test_vacuum_link" => {
            // Lien d'un aspirateur déjà connu (même adresse) : son secret est repris.
            let host = a.get(0).map(link_host).unwrap_or_default();
            let stored = hub.vacuums().into_iter().filter_map(|v| hub.vacuum_config(&v.id)).find(|c| link_host(&serde_json::to_value(&c.link).unwrap_or_default()) == host).map(|c| c.link);
            let link: crate::vacuum::Link = restored(&mut a, 0, stored, LINK_TARGET)?;
            ok(crate::hub::test_vacuum_link(&link).await?)
        }
        "vacuum_scan" => {
            let (secs,): (u64,) = args(a)?;
            ok(crate::vacuum::scan::scan(std::time::Duration::from_secs(secs.clamp(1, 15))).await)
        }

        // ----- Freebox (jeton gardé sur le serveur, jamais envoyé) -----
        "freebox" => ok(hub.freebox()),
        "freebox_paired" => ok(hub.freebox_paired()),
        "freebox_devices" => ok(hub.freebox_devices()),
        "freebox_calls" => ok(hub.freebox_calls()),
        "freebox_pair" => ok(hub.freebox_pair(U)?),
        "freebox_pair_cancel" => {
            hub.freebox_pair_cancel(U);
            Ok(Value::Null)
        }
        "freebox_remove" => ok(hub.freebox_remove(U)?),
        "freebox_wifi" => {
            let (on,): (bool,) = args(a)?;
            ok(hub.freebox_wifi(on, U).await?)
        }
        "freebox_reboot" => ok(hub.freebox_reboot(U).await?),
        "freebox_calls_read" => ok(hub.freebox_calls_read(U).await?),

        // ----- Intégrations Home Assistant (leurs mots de passe restent sur le serveur) -----
        "ha" => ok(hub.ha()),
        "ha_devices" => ok(hub.ha_devices()),
        "native" => ok(hub.native()),
        "native_ports" => ok(hub.native_ports().await?),
        "native_start" => {
            let (p, setup): (Protocol, crate::native::Setup) = args(a)?;
            ok(hub.native_start(p, setup, U).await?)
        }
        "native_remove" => {
            let (p,): (Protocol,) = args(a)?;
            ok(hub.native_remove(p, U).await?)
        }
        "native_access" => {
            let (p,): (Protocol,) = args(a)?;
            ok(hub.native_access(p, U).await?)
        }
        "native_pair" => {
            let (p, secs, code): (Protocol, u32, String) = args(a)?;
            ok(hub.native_pair(p, secs, code, U).await?)
        }
        "native_free" => {
            let (p, secs): (Protocol, u32) = args(a)?;
            ok(hub.native_free(p, secs, U).await?)
        }
        "native_answer" => {
            let (p, text): (Protocol, String) = args(a)?;
            ok(hub.native_answer(p, text, U).await?)
        }
        "native_forget" => {
            let (id, force): (String, bool) = args(a)?;
            ok(hub.native_forget(&id, force, U).await?)
        }
        "native_region" => {
            let (p, region): (Protocol, String) = args(a)?;
            ok(hub.native_region(p, region, U).await?)
        }
        "native_reset" => {
            let (p,): (Protocol,) = args(a)?;
            ok(hub.native_reset(p, U).await?)
        }
        "ha_catalog" => ok(hub.ha_catalog().await?),
        "ha_install" => ok(hub.ha_install(U)?),
        "ha_restart" => ok(hub.ha_restart(U).await?),
        "ha_remove_module" => ok(hub.ha_remove_module(U).await?),
        "ha_check_update" => ok(hub.ha_check_update(U).await?),
        "ha_update" => {
            let (version, force): (String, bool) = args(a)?;
            ok(hub.ha_update(&version, force, U)?)
        }
        "ha_rollback" => ok(hub.ha_rollback(U)?),
        "ha_set" => {
            let (id, entity, key, value, confirmed): (String, String, String, Value, bool) = args(a)?;
            ok(hub.ha_set(&id, &entity, &key, value, confirmed, U).await?)
        }
        "ha_power" => {
            let (id, on, confirmed): (String, bool, bool) = args(a)?;
            ok(hub.ha_power(&id, on, confirmed, U).await?)
        }
        "ha_refresh" => {
            let (id,): (String,) = args(a)?;
            ok(hub.ha_refresh(&id).await?)
        }
        "ha_show" => {
            let (id, entity, on): (String, String, bool) = args(a)?;
            ok(hub.ha_show(&id, &entity, on, U).await?)
        }
        "ha_prefs" => {
            let (id, p): (String, crate::ha::HaPrefs) = args(a)?;
            ok(hub.ha_prefs(&id, p, U)?)
        }
        "ha_actions" => {
            let (id,): (String,) = args(a)?;
            ok(hub.ha_actions(&id).await?)
        }
        "ha_run" => {
            let (id, service, data, confirmed): (String, String, Map<String, Value>, bool) = args(a)?;
            ok(hub.ha_run(&id, &service, data, confirmed, U).await?)
        }
        "ha_open" => {
            let (what,): (crate::ha::HaOpen,) = args(a)?;
            ok(hub.ha_open(what, U).await?)
        }
        "ha_next" => {
            let (flow, input): (String, Option<Value>) = args(a)?;
            ok(hub.ha_next(&flow, input, U).await?)
        }
        "ha_abort" => {
            let (flow,): (String,) = args(a)?;
            ok(hub.ha_abort(&flow).await?)
        }
        "ha_remove_entry" => {
            let (entry,): (String,) = args(a)?;
            ok(hub.ha_remove_entry(&entry, U).await?)
        }
        "ha_reload_entry" => {
            let (entry,): (String,) = args(a)?;
            ok(hub.ha_reload_entry(&entry, U).await?)
        }

        // ----- Import Smart Life (clés gardées sur le serveur) -----
        "cloud_start" => {
            let (user_code,): (String,) = args(a)?;
            let login = CloudLogin::start(hub.clone(), user_code);
            if let Some(old) = conn.cloud.lock().unwrap().replace(login) {
                old.cancel.store(true, Ordering::Relaxed);
            }
            ok(())
        }
        "cloud_state" => ok(conn.cloud.lock().unwrap().as_ref().map(|l| l.step.lock().unwrap().clone())),
        "cloud_cancel" => {
            if let Some(old) = conn.cloud.lock().unwrap().take() {
                old.cancel.store(true, Ordering::Relaxed);
            }
            ok(())
        }
        "cloud_import" => {
            let (ids,): (Vec<String>,) = args(a)?;
            let login = conn.cloud.lock().unwrap().clone().ok_or_else(|| anyhow!("aucune connexion Smart Life en cours"))?;
            let n = login.import(hub, &ids)?;
            ok(n)
        }

        // ----- Démonstration -----
        "demo_action" => {
            if !server.demo {
                bail!("seulement en démonstration");
            }
            let (what,): (String,) = args(a)?;
            crate::demo::action(hub, &what)?;
            ok(())
        }

        other => bail!("méthode inconnue : {other}"),
    }
}

/// Adresse d'un lien d'aspirateur (JSON `{"family": "valetudo", "host": …}`).
fn link_host(v: &Value) -> String {
    v.get("host").and_then(|h| h.as_str()).unwrap_or_default().to_string()
}



/// Connexion Smart Life en cours, côté serveur.
pub struct CloudLogin {
    pub step: Mutex<CloudStep>,
    pub cancel: AtomicBool,
    devices: Mutex<Vec<crate::cloud::CloudDevice>>,
}

const QR_LIFETIME: std::time::Duration = std::time::Duration::from_secs(4 * 60);

impl CloudLogin {
    fn start(hub: Arc<crate::hub::Hub>, user_code: String) -> Arc<CloudLogin> {
        let login = Arc::new(CloudLogin { step: Mutex::new(CloudStep::Starting), cancel: AtomicBool::new(false), devices: Mutex::default() });
        let l = login.clone();
        let actor = crate::journal::current_actor();
        tokio::task::spawn_blocking(move || {
            let set = |s: CloudStep| *l.step.lock().unwrap() = s;
            let q = match crate::cloud::start_login(&user_code) {
                Ok(q) => q,
                Err(e) => return set(CloudStep::Error(format!("{e:#}"))),
            };
            set(CloudStep::Qr(q.qr_content()));
            let t0 = std::time::Instant::now();
            let session = loop {
                if l.cancel.load(Ordering::Relaxed) {
                    return;
                }
                if t0.elapsed() > QR_LIFETIME {
                    return set(CloudStep::Error("Le QR code a expiré. Recommence pour en obtenir un nouveau.".into()));
                }
                match crate::cloud::poll_login(&q) {
                    Ok(Some(s)) => break s,
                    Ok(None) => {}
                    Err(e) => tracing::debug!("attente du scan : {e:#}"),
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            };
            set(CloudStep::Working("Connecté ! Récupération de tes appareils et de leurs clés…".into()));
            let result = session.fetch_devices();
            session.logout();
            match result {
                Ok(list) if list.is_empty() => set(CloudStep::Error("Aucun appareil dans ce compte Smart Life.".into())),
                Ok(list) => {
                    let choices = list
                        .iter()
                        .map(|d| CloudChoice { id: d.id.clone(), name: d.name.clone(), category: d.category.clone(), product_name: d.product_name.clone(), home: d.home.clone(), sub: d.sub, usable: d.local_key.len() == 16 })
                        .collect();
                    *l.devices.lock().unwrap() = list;
                    set(CloudStep::Choose(choices));
                }
                Err(e) => set(CloudStep::Error(format!("{e:#}"))),
            }
            let _ = (hub, actor);
        });
        login
    }

    /// Ajoute les appareils choisis (avec leurs clés, et l'adresse trouvée sur le réseau).
    fn import(&self, hub: &Arc<crate::hub::Hub>, ids: &[String]) -> Result<usize> {
        let devices = self.devices.lock().unwrap().clone();
        let discovered = hub.discovered();
        let mut n = 0;
        for d in devices.iter().filter(|d| ids.contains(&d.id) && d.local_key.len() == 16) {
            let lan = discovered.iter().find(|x| x.device.id == d.id);
            let cfg = d.to_config(lan.map(|x| x.device.ip.clone()), lan.map(|x| x.device.version.clone()));
            match hub.add(cfg) {
                Ok(_) => n += 1,
                Err(e) => hub.log(Level::Warning, U, &d.id, format!("Import Smart Life de « {} » impossible : {e:#}", d.name)),
            }
        }
        hub.log(Level::Info, U, "", format!("{n} appareil(s) importé(s) depuis Smart Life, avec leurs clés locales"));
        *self.step.lock().unwrap() = CloudStep::Done(n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_leave_and_come_back() {
        let cfg = json!({ "id": "cam-1", "host": "192.168.1.5", "username": "admin", "password": "s3cret", "agent": { "api_port": 8780, "client_id": "hs", "secret": "abcd" }, "tapo": { "md5": "AA", "sha256": "BB" }, "schema": { "1": { "key": "garde" } } });
        let mut out = cfg.clone();
        redact(&mut out);
        let text = out.to_string();
        assert!(!text.contains("s3cret") && !text.contains("abcd") && !text.contains("\"AA\""), "{text}");
        assert_eq!(out["schema"]["1"]["key"], "garde", "le schéma n'est pas un secret");
        assert_eq!(out["username"], "admin");
        // Retour du client, mot de passe inchangé et nom modifié : le secret est remis.
        let mut back = out.clone();
        back["username"] = json!("root");
        restore(&mut back, &cfg);
        assert_eq!(back["password"], "s3cret");
        assert_eq!(back["agent"]["secret"], "abcd");
        assert_eq!(back["username"], "root");
        // Sans valeur rangée : le champ disparaît (pas de « •••• » enregistré comme mot de passe).
        let mut patch = json!({ "password": REDACTED, "name": "x" });
        restore(&mut patch, &Value::Null);
        assert!(patch.get("password").is_none());
        // Un vrai nouveau mot de passe passe tel quel.
        let mut patch = json!({ "password": "nouveau" });
        restore(&mut patch, &cfg);
        assert_eq!(patch["password"], "nouveau");
    }

    /// Un secret masqué n'est jamais remis pour une autre destination que la sienne.
    #[test]
    fn masked_secret_only_for_the_same_target() {
        let stored = json!({ "id": "cam-1", "host": "192.168.1.5", "rtsp_port": 554, "password": "s3cret" });
        // Même caméra, nom changé : le mot de passe est remis.
        let mut a = json!([{ "id": "cam-1", "host": "192.168.1.5", "rtsp_port": 554, "password": REDACTED, "name": "Salon" }]);
        let v: Value = restored(&mut a, 0, Some(stored.clone()), CAMERA_TARGET).unwrap();
        assert_eq!(v["password"], "s3cret");
        // Autre adresse ou autre port avec le mot de passe masqué : refusé.
        for (host, port) in [("203.0.113.66", 554), ("192.168.1.5", 8554)] {
            let mut a = json!([{ "id": "cam-1", "host": host, "rtsp_port": port, "password": REDACTED }]);
            assert!(restored::<Value, Value>(&mut a, 0, Some(stored.clone()), CAMERA_TARGET).is_err(), "{host}:{port}");
        }
        // Autre adresse avec un mot de passe ressaisi : accepté tel quel.
        let mut a = json!([{ "id": "cam-1", "host": "203.0.113.66", "password": "nouveau" }]);
        let v: Value = restored(&mut a, 0, Some(stored.clone()), CAMERA_TARGET).unwrap();
        assert_eq!(v["password"], "nouveau");
        // Correctif partiel sans adresse : destination inchangée.
        let mut a = json!(["cam-1", { "password": REDACTED, "name": "x" }]);
        let v: Value = restored(&mut a, 1, Some(stored.clone()), CAMERA_TARGET).unwrap();
        assert_eq!(v["password"], "s3cret");
        // Aspirateur : lien vers une autre machine refusé.
        let vac = json!({ "link": { "family": "miio", "host": "192.168.1.59", "token": "tok" } });
        let mut a = json!(["vac", { "link": { "family": "miio", "host": "10.0.0.66", "token": REDACTED } }]);
        assert!(restored::<Value, Value>(&mut a, 1, Some(vac), VACUUM_TARGET).is_err());
    }

    /// Une liste trop courte, ou qui n'en est pas une, est refusée : `a[i]` arrêtait le serveur.
    #[test]
    fn a_missing_argument_is_an_error() {
        for a in [json!([]), json!([{}]), json!([{}, 80]), json!({}), json!("x"), Value::Null] {
            let e = format!("{}", arg::<String>(&a, 2).unwrap_err());
            assert_eq!(e, "argument 2 manquant");
        }
        let a = json!([{}, 80, "1234"]);
        assert_eq!((arg::<u16>(&a, 1).unwrap(), arg::<String>(&a, 2).unwrap()), (80, "1234".to_string()));
        assert!(format!("{}", arg::<u16>(&json!([0, 70000]), 1).unwrap_err()).starts_with("argument 1 invalide"));
    }

    #[test]
    fn dates_out_of_the_calendar_are_refused() {
        assert!(plausible(&[Utc::now(), Utc::now()]).is_ok() && plausible::<NaiveDate>(&[]).is_ok());
        for d in [NaiveDate::MIN, NaiveDate::MAX] {
            assert!(plausible(&[Local::now().date_naive(), d]).is_err());
        }
        for d in [DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC] {
            assert!(plausible(&[d]).is_err() && plausible(&[d.with_timezone(&Local)]).is_err());
        }
        // Telles qu'elles arrivent d'un client.
        for t in ["+262142-12-31T23:59:59Z", "-262143-01-01T00:00:00Z", "9999-12-31T23:59:59Z"] {
            if let Ok((start, at)) = args::<(DateTime<Local>, DateTime<Utc>)>(json!([t, t])) {
                assert!(plausible(&[start]).is_err() && plausible(&[at]).is_err(), "{t}");
            }
        }
    }

    #[test]
    fn every_read_is_known_and_view_only() {
        for m in READS {
            assert_eq!(perm_of(m), Some(Perm::View), "{m}");
        }
        assert_eq!(perm_of("power"), Some(Perm::Control));
        assert_eq!(perm_of("connections"), Some(Perm::Security));
        assert_eq!(perm_of("rm -rf"), None);
    }

    #[test]
    fn link_host_reads_both_kinds() {
        assert_eq!(link_host(&json!({ "family": "valetudo", "host": "1.2.3.4" })), "1.2.3.4");
        assert_eq!(link_host(&json!({ "family": "miio", "host": "5.6.7.8", "token": "x" })), "5.6.7.8");
    }
}
