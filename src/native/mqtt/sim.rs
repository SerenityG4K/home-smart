//! La maison MQTT de la démo et des essais : une lampe et une station météo ESPHome, une prise
//! Tasmota, une porte de garage, et une vanne qui s'annonce quand on cherche des appareils.

use super::broker::{Broker, From};
use super::link::Link;
use super::wire::Publish;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::Notify;
use tokio::task::JoinSet;

const STEP: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 900 });

/// Les appareils vivent le temps de cet objet.
pub struct House {
    _all: JoinSet<()>,
    wanted: Arc<Notify>,
}

fn say(l: &Link, topic: &str, v: &Value) {
    let text = v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let _ = l.publish(topic, text, 0, true);
}

fn announce(l: &Link, kind: &str, node: &str, id: &str, mut cfg: Value, device: &Value) {
    (cfg["device"], cfg["unique_id"]) = (device.clone(), json!(format!("{node}_{id}")));
    cfg["availability_topic"] = json!(format!("{node}/status"));
    say(l, &format!("homeassistant/{kind}/{node}/{id}/config"), &cfg);
}

async fn plug(b: &Broker, name: &str, topics: &[&str]) -> Option<(Link, UnboundedReceiver<Publish>)> {
    let (l, rx) = Link::open(b.inside(From::Inside), name, "", "").await.ok()?;
    l.subscribe(topics.iter().map(|t| t.to_string())).ok()?;
    Some((l, rx))
}

fn json_of(p: &Publish) -> Value {
    serde_json::from_slice(&p.payload).unwrap_or(Value::Null)
}

impl House {
    pub fn new(b: &Broker) -> Self {
        let mut all = JoinSet::new();
        all.spawn(lamp(b.clone()));
        all.spawn(weather(b.clone()));
        all.spawn(socket(b.clone()));
        all.spawn(garage(b.clone()));
        let wanted = Arc::new(Notify::new());
        all.spawn(valve(b.clone(), wanted.clone()));
        House { _all: all, wanted }
    }

    /// On cherche des appareils : la vanne vient d'être branchée.
    pub fn search(&self) {
        self.wanted.notify_one();
    }
}

fn esphome(id: &str, name: &str, model: &str) -> Value {
    json!({ "identifiers": id, "name": name, "manufacturer": "ESPHome", "model": model, "sw_version": "2026.12.0" })
}

async fn lamp(b: Broker) {
    let Some((l, mut rx)) = plug(&b, "ruban", &["ruban/light/set"]).await else { return };
    announce(
        &l,
        "light",
        "ruban",
        "light",
        json!({ "name": null, "schema": "json", "command_topic": "ruban/light/set", "state_topic": "ruban/light/state", "brightness": true, "supported_color_modes": ["rgb", "color_temp"], "min_mireds": 153, "max_mireds": 500, "effect": true, "effect_list": ["None", "Rainbow", "Strobe"] }),
        &esphome("a0b1c2000001", "Ruban de l'étagère", "ESP32"),
    );
    say(&l, "ruban/status", &json!("online"));
    let mut s = json!({ "state": "ON", "brightness": 140, "color_mode": "rgb", "color": { "r": 255, "g": 122, "b": 40 }, "effect": "None" });
    say(&l, "ruban/light/state", &s);
    while let Some(p) = rx.recv().await {
        if let Value::Object(o) = json_of(&p) {
            for (k, v) in o {
                match k.as_str() {
                    "color" => s["color_mode"] = json!("rgb"),
                    "color_temp" => s["color_mode"] = json!("color_temp"),
                    _ => {}
                }
                s[k] = v;
            }
            say(&l, "ruban/light/state", &s);
        }
    }
}

async fn weather(b: Broker) {
    let Some((l, _rx)) = plug(&b, "meteo", &[]).await else { return };
    let d = esphome("a0b1c2000002", "Station météo", "ESP8266");
    for (id, class, unit, v) in [("temperature", "temperature", "°C", "7.4"), ("humidity", "humidity", "%", "81"), ("wind", "wind_speed", "km/h", "18"), ("rain", "precipitation", "mm", "2.6")] {
        let topic = format!("meteo/sensor/{id}/state");
        announce(&l, "sensor", "meteo", id, json!({ "device_class": class, "unit_of_measurement": unit, "state_class": "measurement", "state_topic": topic }), &d);
        say(&l, &topic, &json!(v));
    }
    announce(&l, "sensor", "meteo", "wifi", json!({ "name": "WiFi Signal", "device_class": "signal_strength", "unit_of_measurement": "dBm", "entity_category": "diagnostic", "state_topic": "meteo/sensor/wifi/state" }), &d);
    say(&l, "meteo/sensor/wifi/state", &json!("-61"));
    say(&l, "meteo/status", &json!("online"));
    std::future::pending::<()>().await;
}

async fn socket(b: Broker) {
    let Some((l, mut rx)) = plug(&b, "tasmota", &["cmnd/tasmota_000002/+"]).await else { return };
    let config = json!({
        "ip": "192.168.1.60", "dn": "Prise du congélateur", "fn": ["Prise du congélateur", null], "hn": "tasmota-000002", "mac": "DC4F22000002", "md": "Sonoff S31", "ty": 0, "if": 0,
        "ofln": "Offline", "onln": "Online", "state": ["OFF", "ON", "TOGGLE", "HOLD"], "sw": "15.2.0", "t": "tasmota_000002", "ft": "%prefix%/%topic%/", "tp": ["cmnd", "stat", "tele"],
        "rl": [1, 0], "swc": [-1], "swn": [null], "btn": [0], "so": { "4": 0, "68": 0, "82": 0 }, "lk": 1, "lt_st": 0, "ver": 1,
    });
    let mut on = true;
    let sensors = |on: bool| json!({ "ENERGY": { "Total": 214.3, "Yesterday": 0.91, "Today": 0.42, "Power": if on { 83 } else { 0 }, "Voltage": 231, "Current": if on { 0.38 } else { 0.0 } }, "TempUnit": "C" });
    say(&l, "tele/tasmota_000002/LWT", &json!("Online"));
    say(&l, "tasmota/discovery/DC4F22000002/config", &config);
    say(&l, "tasmota/discovery/DC4F22000002/sensors", &json!({ "sn": sensors(true), "ver": 1 }));
    while let Some(p) = rx.recv().await {
        let word = if p.topic.ends_with("/POWER1") {
            on = p.payload.as_slice() != b"OFF";
            true
        } else {
            p.topic.ends_with("/STATE")
        };
        // Comme le vrai : la réponse part une fois, sans être retenue.
        let _ = if word { l.publish("stat/tasmota_000002/RESULT", json!({ "POWER": if on { "ON" } else { "OFF" } }).to_string(), 0, false) } else { Ok(()) };
        let _ = l.publish("stat/tasmota_000002/STATUS10", json!({ "StatusSNS": sensors(on) }).to_string(), 0, false);
    }
}

async fn garage(b: Broker) {
    let Some((l, mut rx)) = plug(&b, "garage", &["garage/set"]).await else { return };
    let d = esphome("a0b1c2000003", "Porte du garage", "Ratgdo");
    announce(&l, "cover", "garage", "door", json!({ "name": "Door", "device_class": "garage", "command_topic": "garage/set", "state_topic": "garage/state" }), &d);
    announce(&l, "binary_sensor", "garage", "obstruction", json!({ "name": "Obstacle", "device_class": "problem", "state_topic": "garage/obstruction" }), &d);
    say(&l, "garage/state", &json!("closed"));
    say(&l, "garage/obstruction", &json!("OFF"));
    say(&l, "garage/status", &json!("online"));
    while let Some(p) = rx.recv().await {
        let (during, after) = match p.payload.as_slice() {
            b"OPEN" => ("opening", "open"),
            b"CLOSE" => ("closing", "closed"),
            _ => continue,
        };
        say(&l, "garage/state", &json!(during));
        tokio::time::sleep(STEP * 4).await;
        say(&l, "garage/state", &json!(after));
    }
}

/// Elle attend qu'on cherche des appareils pour s'annoncer.
async fn valve(b: Broker, wanted: Arc<Notify>) {
    wanted.notified().await;
    let Some((l, mut rx)) = plug(&b, "vanne", &["vanne/set"]).await else { return };
    tokio::time::sleep(STEP * 2).await;
    announce(&l, "valve", "vanne", "valve", json!({ "name": null, "command_topic": "vanne/set", "state_topic": "vanne/state" }), &esphome("a0b1c2000004", "Vanne d'arrosage", "ESP32"));
    say(&l, "vanne/state", &json!("closed"));
    say(&l, "vanne/status", &json!("online"));
    while let Some(p) = rx.recv().await {
        say(&l, "vanne/state", &json!(if p.payload.as_slice() == b"OPEN" { "open" } else { "closed" }));
    }
}
