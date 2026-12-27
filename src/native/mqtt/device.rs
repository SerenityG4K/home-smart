//! Un appareil MQTT : ce que ses messages apprennent, sa tuile, et les messages à lui envoyer.

use super::discovery::{Found, Item};
use super::template;
use super::words::{word, DETECTORS, MEASURES};
use crate::ha::{HaControl, HaDevice, HaEntity, HaOption};
use crate::native::entity::{self as e, Detector, Measure};
use crate::native::{info, Protocol};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Une valeur reçue, et quand (secondes Unix).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Kept {
    pub v: Value,
    pub at: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Dev {
    /// « key » ferait passer cet identifiant pour un secret (`ha::secrets_in`).
    #[serde(rename = "id")]
    pub key: String,
    pub label: String,
    pub maker: String,
    pub model: String,
    pub version: String,
    pub area: String,
    pub items: Vec<Item>,
    /// Messages qui lui demandent son état.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub polls: Vec<(String, String)>,
    /// Valeurs par fonction et par rôle : `light.x|brightness`.
    pub values: BTreeMap<String, Kept>,
    /// Sujets de disponibilité, et ce qu'ils ont dit en dernier.
    #[serde(skip)]
    pub present: HashMap<String, (bool, u64)>,
    #[serde(skip)]
    order: u64,
}

/// Un message à envoyer.
#[derive(Clone, Debug, PartialEq)]
pub struct Out {
    pub topic: String,
    pub payload: String,
    pub qos: u8,
    pub retain: bool,
}

/// Rôle d'une valeur, champ qui donne son sujet, champ qui donne son modèle.
type Read = (&'static str, &'static str, &'static str);

fn reads(kind: &str, schema: &str) -> &'static [Read] {
    match (kind, schema) {
        ("light", "json") => &[("json", "state_topic", "")],
        ("light", "template") => &[("state", "state_topic", "state_template"), ("brightness", "state_topic", "brightness_template"), ("color_temp", "state_topic", "color_temp_template")],
        ("light", _) => &[
            ("state", "state_topic", "state_value_template"),
            ("brightness", "brightness_state_topic", "brightness_value_template"),
            ("color_temp", "color_temp_state_topic", "color_temp_value_template"),
            ("hs", "hs_state_topic", "hs_value_template"),
            ("rgb", "rgb_state_topic", "rgb_value_template"),
            ("xy", "xy_state_topic", "xy_value_template"),
            ("color_mode", "color_mode_state_topic", "color_mode_value_template"),
            ("effect", "effect_state_topic", "effect_value_template"),
        ],
        ("cover", _) => &[("state", "state_topic", "value_template"), ("position", "position_topic", "position_template"), ("tilt", "tilt_status_topic", "tilt_status_template")],
        ("climate", _) => &[
            ("mode", "mode_state_topic", "mode_state_template"),
            ("target", "temperature_state_topic", "temperature_state_template"),
            ("low", "temperature_low_state_topic", "temperature_low_state_template"),
            ("high", "temperature_high_state_topic", "temperature_high_state_template"),
            ("current", "current_temperature_topic", "current_temperature_template"),
            ("action", "action_topic", "action_template"),
            ("fan_mode", "fan_mode_state_topic", "fan_mode_state_template"),
            ("preset", "preset_mode_state_topic", "preset_mode_value_template"),
        ],
        ("fan", _) => &[
            ("state", "state_topic", "state_value_template"),
            ("speed", "percentage_state_topic", "percentage_value_template"),
            ("preset", "preset_mode_state_topic", "preset_mode_value_template"),
            ("oscillate", "oscillation_state_topic", "oscillation_value_template"),
        ],
        ("humidifier", _) => &[("state", "state_topic", "state_value_template"), ("target", "target_humidity_state_topic", "target_humidity_state_template"), ("mode", "mode_state_topic", "mode_state_template")],
        ("device_automation", _) => &[("pressed", "topic", "value_template")],
        ("button" | "scene", _) => &[],
        _ => &[("state", "state_topic", "value_template")],
    }
}

fn topics_of(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => vec![s],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Un texte de configuration : `true` et `1` y sont écrits de plusieurs façons.
fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// Un nombre, écrit en chiffres ou en texte. « nan », « inf » et les démesurés ne comptent pas :
/// n'importe quel appareil du réseau peut les envoyer.
fn finite(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.abs() <= 1e12)
}

/// « Rien » : la valeur n'est pas connue de l'appareil.
fn nothing(s: &str) -> bool {
    matches!(s.to_ascii_lowercase().as_str(), "none" | "null" | "unknown" | "unavailable" | "nan")
}

impl Item {
    pub fn kind(&self) -> &str {
        self.id.split('.').next().unwrap_or_default()
    }

    fn has(&self, k: &str) -> bool {
        self.cfg.get(k).is_some_and(|v| !v.is_null())
    }

    fn text(&self, k: &str) -> Option<String> {
        self.cfg.get(k).filter(|v| !v.is_null()).map(plain)
    }

    fn or(&self, k: &str, default: &str) -> String {
        self.text(k).unwrap_or_else(|| default.into())
    }

    fn num(&self, k: &str) -> Option<f64> {
        finite(self.cfg.get(k)?)
    }

    /// Vitesses d'un ventilateur : de la plus lente à la plus rapide.
    fn speeds(&self) -> (f64, f64) {
        let min = self.num("speed_range_min").unwrap_or(1.0);
        (min, self.num("speed_range_max").unwrap_or(100.0).max(min))
    }

    fn list(&self, k: &str) -> Vec<String> {
        self.cfg.get(k).and_then(Value::as_array).map(|a| a.iter().map(plain).collect()).unwrap_or_default()
    }

    fn schema(&self) -> String {
        self.or("schema", "basic")
    }

    fn json_light(&self) -> bool {
        self.kind() == "light" && self.schema() == "json"
    }

    fn reads(&self) -> &'static [Read] {
        reads(self.kind(), &self.schema())
    }

    /// Façons de se dire présent : sujet, message « présent », message « absent », modèle.
    fn presence(&self) -> Vec<(String, String, String, Option<String>)> {
        if let Some(t) = self.text("availability_topic") {
            return vec![(t, self.or("payload_available", "online"), self.or("payload_not_available", "offline"), self.text("availability_template"))];
        }
        let list = match self.cfg.get("availability") {
            Some(Value::Array(a)) => a.clone(),
            Some(v @ Value::Object(_)) => vec![v.clone()],
            _ => Vec::new(),
        };
        let get = |a: &Value, long: &str, short: &str| a.get(long).or_else(|| a.get(short)).filter(|v| !v.is_null()).map(plain);
        list.iter()
            .filter_map(|a| {
                let yes = get(a, "payload_available", "pl_avail").unwrap_or_else(|| "online".into());
                let no = get(a, "payload_not_available", "pl_not_avail").unwrap_or_else(|| "offline".into());
                Some((get(a, "topic", "t")?, yes, no, get(a, "value_template", "val_tpl")))
            })
            .collect()
    }

    fn message(&self, topic: String, payload: String) -> Out {
        Out { topic, payload, qos: self.num("qos").unwrap_or(0.0) as u8, retain: self.cfg.get("retain") == Some(&Value::Bool(true)) }
    }

    /// Envoie `value` au sujet `topic`, mis en forme par le modèle `tpl` s'il y en a un.
    fn send(&self, topic: &str, tpl: &str, value: Value, more: &[(&str, Value)]) -> Result<Out> {
        let to = self.text(topic).ok_or_else(|| anyhow!("cet appareil ne se commande pas ainsi"))?;
        let payload = match self.text(tpl) {
            Some(t) => {
                let mut vars = Map::from_iter([("value".to_string(), value)]);
                vars.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
                template::write(&t, vars).ok_or_else(|| anyhow!("la commande annoncée par cet appareil est illisible"))?
            }
            None => plain(&value),
        };
        Ok(self.message(to, payload))
    }
}

/// Modes d'un thermostat ou d'un climatiseur.
fn mode_name(m: &str) -> String {
    match m {
        "off" => "Éteint".into(),
        "heat" => "Chauffage".into(),
        "cool" => "Climatisation".into(),
        "auto" => "Automatique".into(),
        "heat_cool" => "Chaud et froid".into(),
        "dry" => "Déshumidification".into(),
        "fan_only" => "Ventilation".into(),
        m => word(m),
    }
}

fn options(values: &[String], name: impl Fn(&str) -> String) -> Vec<HaOption> {
    values.iter().map(|v| HaOption { v: json!(v), l: name(v) }).collect()
}

fn choice(key: &str, label: &str, now: Option<&str>, options: Vec<HaOption>) -> HaControl {
    HaControl { options, ..e::control(key, "choice", label, now.map_or(Value::Null, Value::from)) }
}

fn numbers(v: &Value) -> Vec<f64> {
    match v {
        Value::Array(a) => a.iter().filter_map(Value::as_f64).collect(),
        Value::String(s) => s.split(',').filter_map(|p| p.trim().parse().ok()).collect(),
        _ => Vec::new(),
    }
}

impl Dev {
    pub fn new(f: &Found) -> Self {
        Dev { key: f.key.clone(), label: f.name.clone(), ..Default::default() }
    }

    pub fn id(&self) -> String {
        format!("{}{}", Protocol::Mqtt.prefix(), self.key)
    }

    /// Prend une annonce ; rend vrai si elle change quelque chose.
    pub fn announce(&mut self, f: Found) -> bool {
        let before = (self.items.clone(), self.label.clone(), self.version.clone());
        for (mine, new) in [(&mut self.label, f.name), (&mut self.maker, f.maker), (&mut self.model, f.model), (&mut self.version, f.version), (&mut self.area, f.area)] {
            if !new.is_empty() {
                *mine = new;
            }
        }
        if !f.polls.is_empty() {
            self.polls = f.polls;
        }
        // La même annonce, refaite, remplace ce qu'elle avait donné.
        let froms: BTreeSet<String> = f.items.iter().map(|i| i.from.clone()).collect();
        self.items.retain(|i| !froms.contains(&i.from));
        self.items.extend(f.items);
        self.items.sort_by(|a, b| a.id.cmp(&b.id));
        self.items.dedup_by(|a, b| a.id == b.id);
        before != (self.items.clone(), self.label.clone(), self.version.clone())
    }

    /// Retire ce qu'une annonce avait donné.
    pub fn withdraw(&mut self, from: &str) -> bool {
        let n = self.items.len();
        self.items.retain(|i| i.from != from);
        n != self.items.len()
    }

    /// Tous les sujets à écouter.
    pub fn topics(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for i in &self.items {
            for (_, t, _) in i.reads() {
                out.extend(topics_of(i.cfg.get(*t)).into_iter().map(str::to_string));
            }
            out.extend(i.presence().into_iter().map(|p| p.0));
        }
        out
    }

    // ---- Messages reçus ------------------------------------------------------------------------

    /// Un message d'un de ses sujets ; `kept` : il date d'avant notre arrivée. Rend ce qui est à
    /// noter au journal : un bouton pressé.
    pub fn hear(&mut self, topic: &str, payload: &[u8], kept: bool, now: u64) -> Option<String> {
        let payload = String::from_utf8_lossy(payload);
        let payload = payload.trim();
        self.order += 1;
        let mut pressed = None;
        for n in 0..self.items.len() {
            let i = self.items[n].clone();
            for (t, yes, no, tpl) in i.presence() {
                if t == topic {
                    let said = tpl.map_or(Some(payload.to_string()), |t| template::read(&t, payload)).unwrap_or_default();
                    if said.eq_ignore_ascii_case(&yes) || said.eq_ignore_ascii_case(&no) {
                        self.present.insert(t, (said.eq_ignore_ascii_case(&yes), self.order));
                    }
                }
            }
            for (role, t, tpl) in i.reads() {
                if !topics_of(i.cfg.get(*t)).contains(&topic) || payload.is_empty() {
                    continue;
                }
                // Un appui d'hier, gardé par le serveur, n'est pas un nouvel appui.
                if kept && matches!(i.kind(), "event" | "device_automation") {
                    continue;
                }
                let own = i.text(tpl).or_else(|| i.text("value_template").filter(|_| i.kind() == "climate"));
                let Some(text) = own.map_or(Some(payload.to_string()), |t| template::read(&t, payload)) else { continue };
                match (*role, i.kind()) {
                    ("json", _) => self.lamp(&i.id, &text, now),
                    ("pressed", _) => {
                        // Chaque geste a sa propre annonce ; seule celle du message reçu compte.
                        if i.text("payload").is_none_or(|p| p == text) {
                            let what = [i.or("subtype", ""), i.or("type", "")].into_iter().filter(|s| !s.is_empty() && s != "action").map(|s| word(&s)).collect::<Vec<_>>().join(", ");
                            pressed = Some(("event.action".to_string(), if what.is_empty() { word(&text) } else { what }));
                        }
                    }
                    (_, "event") => {
                        let kind = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("event_type").and_then(Value::as_str).map(str::to_string)).unwrap_or(text);
                        pressed = Some((i.id.clone(), word(&kind)));
                    }
                    (_, "siren") => {
                        let v = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("state").map(plain)).unwrap_or(text);
                        self.put(&i.id, role, json!(v), now);
                    }
                    _ if nothing(&text) => drop(self.values.remove(&format!("{}|{role}", i.id))),
                    _ => self.put(&i.id, role, json!(text), now),
                }
            }
        }
        let (id, what) = pressed?;
        self.put(&id, "pressed", json!(what), now);
        Some(format!("Bouton : {}", what.to_lowercase()))
    }

    fn put(&mut self, id: &str, role: &str, v: Value, at: u64) {
        self.values.insert(format!("{id}|{role}"), Kept { v, at });
    }

    /// L'état d'une lampe donné d'un bloc.
    fn lamp(&mut self, id: &str, text: &str, now: u64) {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(text) else { return };
        for (field, role) in [("state", "state"), ("brightness", "brightness"), ("color_temp", "color_temp"), ("color_mode", "color_mode"), ("effect", "effect")] {
            match o.get(field) {
                Some(Value::Null) => drop(self.values.remove(&format!("{id}|{role}"))),
                Some(v) => self.put(id, role, v.clone(), now),
                None => {}
            }
        }
        let Some(c) = o.get("color") else { return };
        let get = |k: &str| c.get(k).and_then(Value::as_f64);
        if let (Some(h), Some(s)) = (get("h").or(get("hue")), get("s").or(get("saturation"))) {
            self.put(id, "hs", json!([h, s]), now);
        } else if let (Some(x), Some(y)) = (get("x"), get("y")) {
            self.put(id, "xy", json!([x, y]), now);
        } else if let (Some(r), Some(g), Some(b)) = (get("r"), get("g"), get("b")) {
            self.put(id, "rgb", json!([r, g, b]), now);
        }
    }

    /// Oublie les mesures trop vieilles, quand l'appareil dit combien de temps elles valent.
    pub fn expire(&mut self, now: u64) -> bool {
        let n = self.values.len();
        for i in &self.items {
            if let Some(after) = i.num("expire_after").filter(|a| *a > 0.0) {
                let old = |k: &Kept| now.saturating_sub(k.at) as f64 > after;
                let key = format!("{}|state", i.id);
                if self.values.get(&key).is_some_and(old) {
                    self.values.remove(&key);
                }
            }
        }
        n != self.values.len()
    }

    // ---- Tuile ---------------------------------------------------------------------------------

    fn value(&self, i: &Item, role: &str) -> Option<&Value> {
        self.values.get(&format!("{}|{role}", i.id)).map(|k| &k.v)
    }

    fn said(&self, i: &Item, role: &str) -> Option<String> {
        self.value(i, role).map(plain)
    }

    fn level(&self, i: &Item, role: &str) -> Option<f64> {
        finite(self.value(i, role)?)
    }

    /// Allumé ou éteint, d'après les mots de l'appareil.
    fn is_on(&self, i: &Item) -> Option<bool> {
        let now = self.said(i, "state")?;
        let is = |k: &str, pl: &str, default: &str| i.text(k).or_else(|| i.text(pl)).unwrap_or_else(|| default.into()).eq_ignore_ascii_case(&now);
        // Certaines lampes ne disent leur état que par leur niveau.
        match (is("state_on", "payload_on", "ON"), is("state_off", "payload_off", "OFF")) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => now.parse::<f64>().ok().map(|n| n > 0.0),
        }
    }

    /// Peut-il recevoir une commande pour cette fonction ?
    pub fn reachable(&self, entity: &str) -> bool {
        self.items.iter().find(|i| i.id == entity).is_none_or(|i| self.here(i))
    }

    /// Est-il joignable ? Sans rien annoncer à ce sujet, il l'est tant que le serveur MQTT l'est.
    fn here(&self, i: &Item) -> bool {
        let all = i.presence();
        if all.is_empty() {
            return true;
        }
        let said: Vec<Option<(bool, u64)>> = all.iter().map(|p| self.present.get(&p.0).copied()).collect();
        match i.or("availability_mode", "latest").as_str() {
            "all" => said.iter().all(|s| s.is_some_and(|s| s.0)),
            "any" => said.iter().any(|s| s.is_some_and(|s| s.0)),
            _ => said.iter().flatten().max_by_key(|s| s.1).is_some_and(|s| s.0),
        }
    }

    pub fn card(&self) -> HaDevice {
        let mut all: Vec<HaEntity> = Vec::new();
        for i in &self.items {
            if i.kind() == "device_automation" {
                continue;
            }
            let Some(mut x) = self.entity(i) else { continue };
            x.ok = self.here(i);
            x.disabled = i.cfg.get("enabled_by_default") == Some(&Value::Bool(false));
            match i.text("entity_category").as_deref() {
                Some("config") => x.cat = "config".into(),
                Some("diagnostic") => x.cat = "diagnostic".into(),
                _ => {}
            }
            all.push(x);
        }
        if let Some(i) = self.items.iter().find(|i| i.kind() == "device_automation") {
            // Un appareil peut annoncer ses gestes des deux façons : une seule est montrée.
            if !all.iter().any(|x| x.kind == "event") {
                all.push(HaEntity { ok: self.here(i), ..self.press("event.action", "Dernière action") });
            }
        }
        // La température d'un thermostat, si l'appareil ne la donne pas aussi à part.
        if !all.iter().any(|x| x.kind == "sensor" && x.class == "temperature") {
            if let Some((i, t)) = self.items.iter().find_map(|i| Some((i, self.level(i, "current")?))) {
                all.push(HaEntity { ok: self.here(i), ..e::sensor("sensor.current_temperature", e::TEMPERATURE, Some(self.celsius(i, t))) });
            }
        }
        e::number(&mut all);
        let online = all.iter().any(|x| x.ok);
        e::finish(HaDevice {
            id: self.id(),
            entry: Protocol::Mqtt.id().into(),
            domain: Protocol::Mqtt.id().into(),
            integration: Protocol::Mqtt.name().into(),
            name: if self.label.is_empty() { "Appareil MQTT".into() } else { self.label.clone() },
            maker: self.maker.clone(),
            model: self.model.clone(),
            version: self.version.clone(),
            area: self.area.clone(),
            online,
            entities: all,
            ..Default::default()
        })
    }

    /// Nom d'une fonction : celui de l'annonce, sans le nom de l'appareil devant.
    fn name(&self, i: &Item, default: &str) -> String {
        let name = i.or("name", "");
        let short = name.strip_prefix(self.label.as_str()).filter(|_| !self.label.is_empty()).unwrap_or(&name).trim();
        if short.is_empty() { default.into() } else { word(short) }
    }

    fn press(&self, id: &str, name: &str) -> HaEntity {
        let last = self.values.get(&format!("{id}|pressed")).map(|k| (plain(&k.v), k.at));
        e::event(id, name, last.as_ref().map(|(w, at)| (w.as_str(), *at)))
    }

    fn entity(&self, i: &Item) -> Option<HaEntity> {
        let class = i.or("device_class", "");
        let x = |name: &str, c: Vec<HaControl>| HaEntity { class: class.clone(), ..e::entity(&i.id, &self.name(i, name), c) };
        let onoff = |c: Vec<HaControl>, name: &str, on: Option<bool>| {
            let (s, t) = e::on_text(on);
            e::state(x(name, c), s, t)
        };
        let on = self.is_on(i);
        Some(match i.kind() {
            "light" => self.light(i, on),
            "switch" => onoff(vec![e::onoff(on)], if class == "outlet" { "Prise" } else { "Interrupteur" }, on),
            "siren" => onoff(vec![e::asks(e::onoff(on), "Faire sonner la sirène ?")], "Sirène", on),
            "fan" => {
                let mut c = vec![e::onoff(on)];
                if i.has("percentage_command_topic") {
                    let (min, max) = i.speeds();
                    let now = self.level(i, "speed").map(|v| ((v - min + 1.0) * 100.0 / (max - min + 1.0)).clamp(0.0, 100.0).round());
                    c.push(e::powers(e::range("speed", "Vitesse", now, (0.0, 100.0, (100.0 / (max - min + 1.0)).max(1.0).round()), "%")));
                }
                if i.has("preset_mode_command_topic") {
                    c.push(e::powers(choice("preset", "Préréglage", self.said(i, "preset").as_deref(), options(&i.list("preset_modes"), word))));
                }
                if i.has("oscillation_command_topic") {
                    let v = self.said(i, "oscillate").map(|v| v == i.or("payload_oscillation_on", "oscillate_on"));
                    c.push(e::switch("oscillate", "Oscillation", v));
                }
                onoff(c, "Ventilateur", on)
            }
            "humidifier" => {
                let mut c = vec![e::onoff(on)];
                c.push(e::range("target", "Humidité voulue", self.level(i, "target"), (i.num("min_humidity").unwrap_or(0.0), i.num("max_humidity").unwrap_or(100.0), 1.0), "%"));
                if i.has("mode_command_topic") {
                    c.push(e::powers(choice("mode", "Mode", self.said(i, "mode").as_deref(), options(&i.list("modes"), word))));
                }
                onoff(c, if class == "dehumidifier" { "Déshumidificateur" } else { "Humidificateur" }, on)
            }
            "cover" => self.cover(i, &class),
            "valve" => {
                let now = self.said(i, "state").unwrap_or_default();
                let open = match now.parse::<f64>() {
                    Ok(p) => Some(p > i.num("position_closed").unwrap_or(0.0)),
                    Err(_) if now.is_empty() => None,
                    Err(_) => Some(!now.eq_ignore_ascii_case(&i.or("state_closed", "closed"))),
                };
                let c = vec![e::asks(e::button("open", "Ouvrir"), "Ouvrir la vanne ?"), e::button("close", "Fermer")];
                let (s, t) = open.map_or(("unknown", "Inconnu"), |o| if o { ("open", "Ouverte") } else { ("closed", "Fermée") });
                e::state(x("Vanne", c), s, t)
            }
            "lock" => {
                let now = self.said(i, "state").unwrap_or_default();
                let is = |k: &str, d: &str| now.eq_ignore_ascii_case(&i.or(k, d));
                let c = vec![e::button("lock", "Verrouiller"), e::asks(e::button("unlock", "Déverrouiller"), "Déverrouiller la porte ?")];
                let (s, t) = match () {
                    _ if is("state_locked", "LOCKED") => ("locked", "Verrouillé"),
                    _ if is("state_unlocked", "UNLOCKED") => ("unlocked", "Déverrouillé"),
                    _ if is("state_locking", "LOCKING") => ("locking", "Se verrouille"),
                    _ if is("state_unlocking", "UNLOCKING") => ("unlocking", "Se déverrouille"),
                    _ if is("state_jammed", "JAMMED") => ("jammed", "Bloqué"),
                    _ => ("unknown", "Inconnu"),
                };
                e::state(x("Serrure", c), s, t)
            }
            "climate" => self.climate(i),
            "button" => {
                let name = match class.as_str() {
                    "restart" => "Redémarrer",
                    "identify" => "Le faire clignoter pour le repérer",
                    "update" => "Mettre à jour",
                    _ => "Bouton",
                };
                x(name, vec![e::button("press", "Lancer")])
            }
            "scene" => x("Ambiance", vec![e::button("activate", "Lancer")]),
            "number" => {
                let v = self.level(i, "state");
                let (min, max, step) = (i.num("min").unwrap_or(1.0), i.num("max").unwrap_or(100.0), i.num("step").unwrap_or(1.0));
                let unit = i.or("unit_of_measurement", "");
                let mut c = e::range("value", "Valeur", v, (min, max, step), &unit);
                if i.text("mode").as_deref() == Some("box") || (max - min) / step.max(1e-6) > 1000.0 {
                    c.style = Some("box".into());
                }
                let text = v.map_or("Inconnu".into(), |v| format!("{} {unit}", e::num(v, 2)).trim().to_string());
                e::state(x("Réglage", vec![c]), &v.map(|v| v.to_string()).unwrap_or_default(), text)
            }
            "select" => {
                let now = self.said(i, "state");
                let c = choice("value", "Choix", now.as_deref(), options(&i.list("options"), word));
                e::state(x("Choix", vec![c]), now.as_deref().unwrap_or("unknown"), now.as_deref().map_or("Inconnu".into(), word))
            }
            "text" => {
                let now = self.said(i, "state");
                let secret = i.text("mode").as_deref() == Some("password");
                let c = HaControl { secret, ..e::control("value", "text", "Texte", if secret { Value::Null } else { now.clone().map_or(Value::Null, Value::from) }) };
                e::state(x("Texte", vec![c]), "", if secret { String::new() } else { now.unwrap_or_default() })
            }
            "event" => HaEntity { class, ..self.press(&i.id, &self.name(i, "Dernière action")) },
            "binary_sensor" => {
                let d = DETECTORS.iter().find(|(k, _)| *k == class).map_or(Detector { class: "", name: "État", quiet: "Non", active: "Oui" }, |(_, d)| *d);
                HaEntity { name: self.name(i, d.name), ..e::detector(&i.id, d, on) }
            }
            "sensor" => self.sensor(i, &class),
            _ => return None,
        })
    }

    fn celsius(&self, i: &Item, v: f64) -> f64 {
        let f = i.text("temperature_unit").as_deref() == Some("F") || i.text("unit_of_measurement").as_deref() == Some("°F");
        if f { ((v - 32.0) / 1.8 * 10.0).round() / 10.0 } else { v }
    }

    fn sensor(&self, i: &Item, class: &str) -> HaEntity {
        let class = if class == "atmospheric_pressure" { "pressure" } else { class };
        let mut unit = i.or("unit_of_measurement", "");
        let known = MEASURES.iter().find(|m| m.class == class);
        let what = Measure { digits: i.num("suggested_display_precision").map_or(known.map_or(2, |m| m.digits), |p| p.clamp(0.0, 6.0) as usize), ..known.copied().unwrap_or(Measure { class: "", name: "Mesure", unit: "", digits: 2 }) };
        let name = self.name(i, what.name);
        let said = self.said(i, "state");
        let v = self.level(i, "state").map(|v| self.celsius(i, v));
        if unit == "°F" {
            unit = "°C".into();
        }
        let x = HaEntity { class: class.into(), ..e::entity(&i.id, &name, Vec::new()) };
        match (v, said) {
            (Some(v), _) => e::state(x, &format!("{v:.*}", what.digits.max(1)), format!("{} {unit}", e::num(v, what.digits)).trim().to_string()),
            (None, Some(s)) if class == "timestamp" => {
                let at = chrono::DateTime::parse_from_rfc3339(&s).ok().map(|t| t.with_timezone(&chrono::Local).format("le %d/%m à %H:%M").to_string());
                e::state(x, &s, at.unwrap_or_else(|| s.clone()))
            }
            (None, Some(s)) => e::state(x, &s, word(&s)),
            (None, None) => e::state(x, "unknown", "Inconnu"),
        }
    }

    // ---- Lampes --------------------------------------------------------------------------------

    /// Réglages d'une lampe : luminosité, blanc, couleur.
    fn abilities(&self, i: &Item) -> (bool, bool, bool) {
        let modes = i.list("supported_color_modes");
        let mode = |all: &[&str]| modes.iter().any(|m| all.contains(&m.as_str()));
        match i.schema().as_str() {
            "json" => {
                let on = |k: &str| i.cfg.get(k) == Some(&Value::Bool(true));
                (on("brightness") || modes.iter().any(|m| m != "onoff"), on("color_temp") || mode(&["color_temp"]), on("hs") || on("rgb") || on("xy") || mode(&["hs", "rgb", "xy", "rgbw", "rgbww"]))
            }
            "template" => (i.has("brightness_template"), i.has("color_temp_template"), false),
            _ => (i.has("brightness_command_topic"), i.has("color_temp_command_topic"), ["hs", "rgb", "xy"].iter().any(|c| i.has(&format!("{c}_command_topic")))),
        }
    }

    fn scale(i: &Item) -> f64 {
        i.num("brightness_scale").filter(|s| *s > 0.0).unwrap_or(255.0)
    }

    fn kelvin(i: &Item) -> bool {
        i.cfg.get("color_temp_kelvin") == Some(&Value::Bool(true))
    }

    fn white(i: &Item) -> (f64, f64) {
        let round = |k: f64| (k / 50.0).round() * 50.0;
        let limit = |kelvin: &str, mireds: &str, usual: f64| i.num(kelvin).or_else(|| i.num(mireds).map(|m| 1e6 / m)).filter(|k| (500.0..=20_000.0).contains(k)).unwrap_or(usual);
        let low = limit("min_kelvin", "max_mireds", 2000.0);
        (round(low), round(limit("max_kelvin", "min_mireds", 6500.0).max(low + 50.0)))
    }

    fn colour(&self, i: &Item) -> Option<(f64, f64)> {
        let get = |role: &str| self.value(i, role).map(numbers).filter(|n| n.len() >= 2);
        if let Some(n) = get("hs") {
            return Some((n[0], n[1]));
        }
        if let Some(n) = get("xy") {
            return Some(e::xy_to_hs(n[0], n[1]));
        }
        get("rgb").filter(|n| n.len() >= 3).map(|n| e::rgb_to_hs([n[0], n[1], n[2]]))
    }

    fn light(&self, i: &Item, on: Option<bool>) -> HaEntity {
        let (dims, whites, colours) = self.abilities(i);
        let mut c = vec![e::onoff(on)];
        if dims {
            let now = self.level(i, "brightness").map(|b| (b / Self::scale(i) * 100.0).round().clamp(1.0, 100.0));
            c.push(e::powers(e::range("brightness", "Luminosité", now, (1.0, 100.0, 1.0), "%")));
        }
        let mode = self.said(i, "color_mode");
        let white_now = match mode.as_deref() {
            Some(m) => m == "color_temp",
            None => !colours || self.colour(i).is_none_or(|(_, s)| s == 0.0),
        };
        if whites {
            let (low, high) = Self::white(i);
            let now = self.level(i, "color_temp").filter(|v| *v > 0.0 && white_now).map(|v| if Self::kelvin(i) { v } else { 1e6 / v });
            let mut w = e::powers(e::range("temperature", "Température de blanc", now.map(|k| ((k / 50.0).round() * 50.0).clamp(low, high)), (low, high, 50.0), "K"));
            w.style = Some("white".into());
            c.push(w);
        }
        if colours {
            let now = self.colour(i).filter(|_| !(whites && white_now));
            c.push(e::powers(e::control("color", "color", "Couleur", now.map_or(Value::Null, |(h, s)| json!([h.round(), s.round()])))));
        }
        let effects = i.list("effect_list");
        if !effects.is_empty() && (i.json_light() || i.has("effect_command_topic")) {
            c.push(e::powers(choice("effect", "Effet", self.said(i, "effect").as_deref(), options(&effects, word))));
        }
        let (s, t) = e::on_text(on);
        e::state(e::entity(&i.id, &self.name(i, "Lumière"), c), s, t)
    }

    // ---- Volets et chauffage -------------------------------------------------------------------

    /// Bornes de la position annoncée : (fermé, ouvert).
    fn bounds(i: &Item) -> (f64, f64) {
        (i.num("position_closed").unwrap_or(0.0), i.num("position_open").unwrap_or(100.0))
    }

    fn cover(&self, i: &Item, class: &str) -> HaEntity {
        let (closed, open) = Self::bounds(i);
        let position = self.level(i, "position").filter(|_| open != closed).map(|p| ((p - closed) / (open - closed) * 100.0).clamp(0.0, 100.0));
        let gate = matches!(class, "garage" | "gate" | "door");
        let guard = |c: HaControl, q: &str| if gate { e::asks(c, q) } else { c };
        let mut c = Vec::new();
        if self.moves(i, "open").is_some() {
            c.push(guard(e::button("open", "Ouvrir"), "Ouvrir ?"));
        }
        if self.moves(i, "stop").is_some() {
            c.push(e::button("stop", "Arrêter"));
        }
        if self.moves(i, "close").is_some() {
            c.push(guard(e::button("close", "Fermer"), "Fermer ?"));
        }
        if i.has("set_position_topic") {
            c.push(guard(e::range("position", "Ouverture", position, (0.0, 100.0, 1.0), "%"), "Changer son ouverture ?"));
        }
        if i.has("tilt_command_topic") {
            let (low, high) = (i.num("tilt_min").unwrap_or(0.0), i.num("tilt_max").unwrap_or(100.0));
            c.push(e::range("tilt", "Inclinaison des lames", self.level(i, "tilt").map(|t| ((t - low) / (high - low).max(1.0) * 100.0).clamp(0.0, 100.0)), (0.0, 100.0, 1.0), "%"));
        }
        let now = self.said(i, "state").unwrap_or_default();
        let is = |k: &str, d: &str| now.eq_ignore_ascii_case(&i.or(k, d));
        let (s, t) = match () {
            _ if is("state_opening", "opening") => ("opening", "S'ouvre".to_string()),
            _ if is("state_closing", "closing") => ("closing", "Se ferme".into()),
            _ if position.is_some() => e::cover_text(position),
            _ if is("state_open", "open") => ("open", if gate { "Ouverte" } else { "Ouvert" }.into()),
            _ if is("state_closed", "closed") => ("closed", if gate { "Fermée" } else { "Fermé" }.into()),
            _ => ("unknown", "Inconnu".into()),
        };
        e::state(HaEntity { class: class.into(), ..e::entity(&i.id, &self.name(i, if gate { "Porte" } else { "Volet" }), c) }, s, t)
    }

    /// Le message qui ouvre, arrête ou ferme.
    fn moves(&self, i: &Item, what: &str) -> Option<Out> {
        if let Some(t) = i.cfg.get("command_topics").and_then(|t| t.get(what)).and_then(Value::as_str) {
            return Some(i.message(t.into(), String::new()));
        }
        // `payload_stop: null` : il ne sait pas s'arrêter.
        let key = format!("payload_{what}");
        let payload = match i.cfg.get(&key) {
            Some(Value::Null) => return None,
            Some(v) => plain(v),
            None => what.to_uppercase(),
        };
        Some(i.message(i.text("command_topic")?, payload))
    }

    fn climate(&self, i: &Item) -> HaEntity {
        let modes = if i.has("modes") { i.list("modes") } else { ["auto", "off", "cool", "heat", "dry", "fan_only"].map(String::from).to_vec() };
        let mode = self.said(i, "mode");
        let mut c = Vec::new();
        if i.has("mode_command_topic") {
            c.push(e::powers(choice("mode", "Mode", mode.as_deref(), options(&modes, mode_name))));
        }
        let (low, high) = (self.celsius(i, i.num("min_temp").unwrap_or(7.0)), self.celsius(i, i.num("max_temp").unwrap_or(35.0)));
        let step = i.num("temp_step").unwrap_or(1.0);
        for (role, label, topic) in [("target", "Température voulue", "temperature_command_topic"), ("low", "Température minimale", "temperature_low_command_topic"), ("high", "Température maximale", "temperature_high_command_topic")] {
            if i.has(topic) {
                c.push(e::range(role, label, self.level(i, role).map(|t| self.celsius(i, t)), (low, high, step), "°C"));
            }
        }
        if i.has("preset_mode_command_topic") {
            c.push(e::powers(choice("preset", "Préréglage", self.said(i, "preset").as_deref(), options(&i.list("preset_modes"), word))));
        }
        if i.has("fan_mode_command_topic") {
            let modes = if i.has("fan_modes") { i.list("fan_modes") } else { ["auto", "low", "medium", "high"].map(String::from).to_vec() };
            c.push(choice("fan", "Ventilation", self.said(i, "fan_mode").as_deref(), options(&modes, word)));
        }
        let (s, t) = match &mode {
            Some(m) => (m.clone(), mode_name(m)),
            // Une tête sans mode ne fait que suivre sa consigne.
            None if !i.has("mode_command_topic") => ("heat".into(), self.level(i, "target").map_or("Chauffage".into(), |t| format!("Réglé sur {} °C", e::num(self.celsius(i, t), 1)))),
            None => ("unknown".into(), "Inconnu".into()),
        };
        let mut x = e::state(e::entity(&i.id, &self.name(i, "Thermostat"), c), &s, t);
        let doing = self.said(i, "action").map(|a| match a.as_str() {
            "off" => "Éteint".into(),
            "idle" => "En attente".into(),
            "heating" | "preheating" => "Chauffe".into(),
            "cooling" => "Refroidit".into(),
            "drying" => "Assèche".into(),
            "fan" => "Ventile".into(),
            a => word(a),
        });
        x.info.extend(doing.map(|d| info("En ce moment", d)));
        x
    }

    // ---- Commandes -----------------------------------------------------------------------------

    /// Les messages d'une commande ; sans retour d'état annoncé, elle est supposée suivie.
    pub fn plan(&mut self, entity: &str, key: &str, v: &Value, now: u64) -> Result<Vec<Out>> {
        let i = self.items.iter().find(|i| i.id == entity).cloned().ok_or_else(|| anyhow!("fonction inconnue"))?;
        let on = v.as_bool().or_else(|| matches!(key, "on").then_some(false));
        let number = || v.as_f64().ok_or_else(|| anyhow!("il faut un nombre"));
        let word = || v.as_str().map(str::to_string).ok_or_else(|| anyhow!("choix illisible"));
        let power = |on: bool| i.or(if on { "payload_on" } else { "payload_off" }, if on { "ON" } else { "OFF" });
        let mut assume: Option<(&str, Value)> = None;
        let out = match (i.kind(), key) {
            ("light", _) => return self.light_plan(&i, key, v, now),
            ("siren", "on") if !i.has("command_template") => {
                let p = power(on.unwrap_or(false));
                assume = Some(("state", json!(p)));
                vec![i.message(i.text("command_topic").unwrap_or_default(), json!({ "state": p }).to_string())]
            }
            ("switch" | "siren" | "fan" | "humidifier", "on") => {
                let p = power(on.unwrap_or(false));
                assume = Some(("state", json!(p)));
                vec![i.send("command_topic", "command_template", json!(p), &[])?]
            }
            ("fan", "speed") => {
                let pct = number()?.clamp(0.0, 100.0);
                if pct == 0.0 {
                    vec![i.send("command_topic", "command_template", json!(power(false)), &[])?]
                } else {
                    let (min, max) = i.speeds();
                    let raw = (pct * (max - min + 1.0) / 100.0 + min - 1.0).ceil();
                    assume = Some(("speed", e::value(raw)));
                    vec![i.send("percentage_command_topic", "percentage_command_template", e::value(raw), &[])?]
                }
            }
            ("fan" | "climate", "preset") => {
                assume = Some(("preset", v.clone()));
                vec![i.send("preset_mode_command_topic", "preset_mode_command_template", json!(word()?), &[])?]
            }
            ("fan", "oscillate") => {
                let p = if on == Some(true) { i.or("payload_oscillation_on", "oscillate_on") } else { i.or("payload_oscillation_off", "oscillate_off") };
                assume = Some(("oscillate", json!(p)));
                vec![i.send("oscillation_command_topic", "oscillation_command_template", json!(p), &[])?]
            }
            ("humidifier", "target") => {
                assume = Some(("target", v.clone()));
                vec![i.send("target_humidity_command_topic", "target_humidity_command_template", e::value(number()?.round()), &[])?]
            }
            ("humidifier" | "climate", "mode") => {
                assume = Some(("mode", v.clone()));
                vec![i.send("mode_command_topic", "mode_command_template", json!(word()?), &[])?]
            }
            ("climate", "fan") => {
                assume = Some(("fan_mode", v.clone()));
                vec![i.send("fan_mode_command_topic", "fan_mode_command_template", json!(word()?), &[])?]
            }
            ("climate", "target" | "low" | "high") => {
                let mut t = number()?;
                if i.text("temperature_unit").as_deref() == Some("F") {
                    t = (t * 1.8 + 32.0).round();
                }
                let part = if key == "target" { "temperature".to_string() } else { format!("temperature_{key}") };
                assume = Some((key_role(key), e::value(t)));
                vec![i.send(&format!("{part}_command_topic"), &format!("{part}_command_template"), e::value(t), &[])?]
            }
            ("cover", "open" | "stop" | "close") => vec![self.moves(&i, key).ok_or_else(|| anyhow!("ce volet ne sait pas faire cela"))?],
            ("cover", "position") => {
                let (closed, open) = Self::bounds(&i);
                let raw = e::value((closed + number()?.clamp(0.0, 100.0) / 100.0 * (open - closed)).round());
                assume = Some(("position", raw.clone()));
                vec![i.send("set_position_topic", "set_position_template", raw.clone(), &[("position", raw.clone())])?]
            }
            ("cover", "tilt") => {
                let (low, high) = (i.num("tilt_min").unwrap_or(0.0), i.num("tilt_max").unwrap_or(100.0));
                let raw = e::value((low + number()?.clamp(0.0, 100.0) / 100.0 * (high - low)).round());
                assume = Some(("tilt", raw.clone()));
                vec![i.send("tilt_command_topic", "tilt_command_template", raw.clone(), &[("tilt_position", raw.clone())])?]
            }
            ("valve", "open" | "close") => {
                let p = if i.cfg.get("reports_position") == Some(&Value::Bool(true)) {
                    let (closed, open) = Self::bounds(&i);
                    e::value(if key == "open" { open } else { closed })
                } else {
                    json!(i.or(&format!("payload_{key}"), &key.to_uppercase()))
                };
                vec![i.send("command_topic", "command_template", p, &[])?]
            }
            ("lock", "lock" | "unlock") => {
                assume = Some(("state", json!(i.or(&format!("state_{key}ed"), &format!("{}ED", key.to_uppercase())))));
                vec![i.send("command_topic", "command_template", json!(i.or(&format!("payload_{key}"), &key.to_uppercase())), &[])?]
            }
            ("button", "press") => vec![i.send("command_topic", "command_template", json!(i.or("payload_press", "PRESS")), &[])?],
            ("scene", "activate") => vec![i.send("command_topic", "command_template", json!(i.or("payload_on", "ON")), &[])?],
            ("number", "value") => {
                let n = number()?;
                if n < i.num("min").unwrap_or(1.0) - 1e-9 || n > i.num("max").unwrap_or(100.0) + 1e-9 {
                    bail!("valeur hors des limites de l'appareil");
                }
                assume = Some(("state", e::value(n)));
                vec![i.send("command_topic", "command_template", e::value(n), &[])?]
            }
            ("select" | "text", "value") => {
                assume = Some(("state", v.clone()));
                vec![i.send("command_topic", "command_template", json!(word()?), &[])?]
            }
            _ => bail!("cet appareil ne sait pas faire cela"),
        };
        if let Some((role, v)) = assume {
            self.assume(&i, role, v, now);
        }
        Ok(out)
    }

    /// Retient l'état demandé, si l'appareil n'a aucun sujet pour le confirmer.
    fn assume(&mut self, i: &Item, role: &str, v: Value, now: u64) {
        let told = i.reads().iter().any(|(r, t, _)| (*r == role || *r == "json") && !topics_of(i.cfg.get(*t)).is_empty());
        if !told {
            self.put(&i.id, role, v, now);
        }
    }

    fn light_plan(&mut self, i: &Item, key: &str, v: &Value, now: u64) -> Result<Vec<Out>> {
        let json_light = i.json_light();
        let lit = self.is_on(i) == Some(true);
        let (on, off) = (i.or("payload_on", "ON"), i.or("payload_off", "OFF"));
        let scale = Self::scale(i);
        let mut body = Map::from_iter([("state".to_string(), json!(on))]);
        let mut assume: Vec<(&str, Value)> = vec![("state", json!(on))];
        // Ce qui n'est pas « allumer » : le réglage seul, puis l'allumage si besoin.
        let extra = match key {
            "on" => {
                let on = v.as_bool().unwrap_or(false);
                if !on {
                    (body["state"], assume[0].1) = (json!(off), json!(off));
                }
                None
            }
            "brightness" => {
                let raw = e::value((v.as_f64().ok_or_else(|| anyhow!("il faut un nombre"))?.clamp(1.0, 100.0) / 100.0 * scale).round().max(1.0));
                body.insert("brightness".into(), raw.clone());
                assume.push(("brightness", raw.clone()));
                (!json_light).then(|| i.send("brightness_command_topic", "brightness_command_template", raw, &[])).transpose()?
            }
            "temperature" => {
                let k = v.as_f64().filter(|k| *k > 0.0).ok_or_else(|| anyhow!("il faut un nombre"))?;
                let raw = e::value(if Self::kelvin(i) { k } else { 1e6 / k }.round());
                body.insert("color_temp".into(), raw.clone());
                assume.extend([("color_temp", raw.clone()), ("color_mode", json!("color_temp"))]);
                (!json_light).then(|| i.send("color_temp_command_topic", "color_temp_command_template", raw, &[])).transpose()?
            }
            "color" => {
                let (h, s) = e::hs(v).ok_or_else(|| anyhow!("couleur illisible"))?;
                let ([r, g, b], (x, y)) = (e::hs_to_rgb(h, s), e::hs_to_xy(h, s));
                let (x, y) = ((x * 1e4).round() / 1e4, (y * 1e4).round() / 1e4);
                let modes = i.list("supported_color_modes");
                let can = |m: &str| modes.iter().any(|x| x == m) || i.cfg.get(m) == Some(&Value::Bool(true));
                let color = if can("hs") {
                    json!({ "h": h, "s": s })
                } else if can("xy") {
                    json!({ "x": x, "y": y })
                } else {
                    json!({ "r": r, "g": g, "b": b })
                };
                body.insert("color".into(), color);
                assume.extend([("hs", json!([h, s])), ("color_mode", json!("hs"))]);
                if json_light {
                    None
                } else if i.has("hs_command_topic") {
                    let pct = self.level(i, "brightness").map_or(100.0, |b| (b / scale * 100.0).round().clamp(1.0, 100.0));
                    let vars = [("hue", e::value(h.round())), ("sat", e::value(s.round())), ("brightness", e::value(pct))];
                    Some(i.send("hs_command_topic", "hs_command_template", json!(format!("{},{}", h.round(), s.round())), &vars)?)
                } else if i.has("rgb_command_topic") {
                    Some(i.send("rgb_command_topic", "rgb_command_template", json!(format!("{r},{g},{b}")), &[("red", json!(r)), ("green", json!(g)), ("blue", json!(b))])?)
                } else {
                    Some(i.send("xy_command_topic", "xy_command_template", json!(format!("{x},{y}")), &[("x", json!(x)), ("y", json!(y))])?)
                }
            }
            "effect" => {
                body.insert("effect".into(), v.clone());
                (!json_light).then(|| i.send("effect_command_topic", "effect_command_template", v.clone(), &[])).transpose()?
            }
            _ => bail!("cette lampe ne sait pas faire cela"),
        };
        let out = if json_light {
            vec![i.message(i.text("command_topic").ok_or_else(|| anyhow!("cette lampe ne se commande pas"))?, Value::Object(body).to_string())]
        } else if i.schema() == "template" {
            let tpl = if key == "on" && v.as_bool() != Some(true) { "command_off_template" } else { "command_on_template" };
            let vars: Vec<(&str, Value)> = ["brightness", "color_temp"].into_iter().filter_map(|k| Some((k, body.get(k)?.clone()))).collect();
            vec![i.send("command_topic", tpl, body["state"].clone(), &vars)?]
        } else {
            let power = i.send("command_topic", "command_template", body["state"].clone(), &[])?;
            match (extra, i.or("on_command_type", "last").as_str()) {
                (None, _) => vec![power],
                // Régler suffit à allumer, ou elle l'est déjà.
                (Some(x), "brightness") if key == "brightness" => vec![x],
                (Some(x), _) if lit => vec![x],
                (Some(x), "first" | "brightness") => vec![power, x],
                (Some(x), _) => vec![x, power],
            }
        };
        assume.into_iter().for_each(|(role, v)| self.assume(i, role, v, now));
        Ok(out)
    }
}

fn key_role(key: &str) -> &'static str {
    match key {
        "low" => "low",
        "high" => "high",
        _ => "target",
    }
}

#[cfg(test)]
mod tests {
    use super::super::discovery;
    use super::*;

    fn dev(list: &[(&str, Value)]) -> Dev {
        let mut d: Option<Dev> = None;
        for (topic, cfg) in list {
            let f = discovery::home_assistant(&format!("homeassistant/{topic}/config"), cfg.to_string().as_bytes()).unwrap();
            d.get_or_insert_with(|| Dev::new(&f)).announce(f);
        }
        d.unwrap()
    }

    fn z2m(name: &str) -> Value {
        json!({ "identifiers": [format!("zigbee2mqtt_{name}")], "manufacturer": "IKEA", "model": "TRADFRI", "name": name })
    }

    #[test]
    fn a_zigbee2mqtt_lamp_is_shown_and_driven() {
        let mut d = dev(&[(
            "light/0x01/light",
            json!({ "name": null, "schema": "json", "brightness": true, "brightness_scale": 254, "supported_color_modes": ["xy", "color_temp"], "min_mireds": 250, "max_mireds": 454, "command_topic": "zigbee2mqtt/Salon/set", "state_topic": "zigbee2mqtt/Salon", "unique_id": "0x01_light", "effect": true, "effect_list": ["blink", "colorloop"],
                "availability": [{ "topic": "zigbee2mqtt/bridge/state", "value_template": "{{ value_json.state }}" }, { "topic": "zigbee2mqtt/Salon/availability", "value_template": "{{ value_json.state }}" }], "availability_mode": "all", "device": z2m("Salon") }),
        )]);
        assert_eq!(d.topics().into_iter().collect::<Vec<_>>(), ["zigbee2mqtt/Salon", "zigbee2mqtt/Salon/availability", "zigbee2mqtt/bridge/state"]);
        d.hear("zigbee2mqtt/bridge/state", br#"{"state":"online"}"#, false, 1);
        assert!(!d.card().online);
        d.hear("zigbee2mqtt/Salon/availability", br#"{"state":"online"}"#, false, 1);
        d.hear("zigbee2mqtt/Salon", br#"{"state":"ON","brightness":127,"color_mode":"color_temp","color_temp":370,"color":{"x":0.45,"y":0.41},"linkquality":80}"#, false, 1);
        let c = d.card();
        assert_eq!((c.name.as_str(), c.kind.as_str(), c.summary.as_str(), c.online, c.on), ("Salon", "light", "50 %", true, Some(true)));
        let l = &c.entities[0];
        assert_eq!((l.control("temperature").unwrap().number(), &l.control("color").unwrap().value), (Some(2700.0), &Value::Null));
        assert_eq!(l.control("effect").unwrap().options[1].l, "Défilé de couleurs");
        let say = |d: &mut Dev, k: &str, v: Value| {
            let o = d.plan("light.0x01_light", k, &v, 2).unwrap();
            assert_eq!((o.len(), o[0].topic.as_str()), (1, "zigbee2mqtt/Salon/set"));
            serde_json::from_str::<Value>(&o[0].payload).unwrap()
        };
        assert_eq!(say(&mut d, "on", json!(false)), json!({ "state": "OFF" }));
        assert_eq!(say(&mut d, "brightness", json!(100)), json!({ "state": "ON", "brightness": 254 }));
        assert_eq!(say(&mut d, "temperature", json!(4000)), json!({ "state": "ON", "color_temp": 250 }));
        assert!(say(&mut d, "color", json!([0, 100]))["color"]["x"].as_f64().unwrap() > 0.6);
        // Rien n'est supposé : la lampe dira elle-même ce qu'elle a fait.
        assert_eq!(d.card().on, Some(true));
    }

    #[test]
    fn a_plain_lamp_gets_one_message_per_setting() {
        let mut d = dev(&[("light/bureau", json!({ "name": "Bureau", "uniq_id": "b", "cmd_t": "b/set", "stat_t": "b/state", "bri_cmd_t": "b/bri/set", "bri_stat_t": "b/bri", "rgb_cmd_t": "b/rgb/set", "rgb_stat_t": "b/rgb", "clr_temp_cmd_t": "b/ct/set", "min_mirs": 153, "max_mirs": 500 }))]);
        d.hear("b/state", b"OFF", false, 1);
        d.hear("b/bri", b"51", false, 1);
        d.hear("b/rgb", b"0,255,0", false, 1);
        let c = d.card();
        assert_eq!((c.name.as_str(), c.summary.as_str()), ("Bureau", "Éteint"));
        assert_eq!((c.entities[0].control("brightness").unwrap().number(), &c.entities[0].control("color").unwrap().value), (Some(20.0), &json!([120.0, 100.0])));
        let text = |o: Vec<Out>| o.into_iter().map(|o| format!("{} {}", o.topic, o.payload)).collect::<Vec<_>>();
        assert_eq!(text(d.plan("light.b", "brightness", &json!(50), 2).unwrap()), ["b/bri/set 128", "b/set ON"]);
        d.hear("b/state", b"ON", false, 1);
        assert_eq!(text(d.plan("light.b", "color", &json!([240, 100]), 2).unwrap()), ["b/rgb/set 0,0,255"]);
        assert_eq!(text(d.plan("light.b", "temperature", &json!(2000), 2).unwrap()), ["b/ct/set 500"]);
    }

    #[test]
    fn covers_thermostats_and_locks_follow_their_own_words() {
        let mut d = dev(&[
            ("cover/v/cover", json!({ "unique_id": "v", "command_topic": "v/set", "position_topic": "v", "position_template": "{{ value_json.position }}", "set_position_topic": "v/set", "set_position_template": "{ \"position\": {{ position }} }", "state_topic": "v", "value_template": "{{ value_json.state }}", "state_opening": "OPENING", "payload_stop": null, "device": z2m("Volet") })),
        ]);
        d.hear("v", br#"{"position":40,"state":"STOP"}"#, false, 1);
        assert_eq!(d.card().summary, "Ouvert à 40 %");
        assert!(d.card().entities[0].control("stop").is_none());
        assert_eq!(d.plan("cover.v", "position", &json!(70), 1).unwrap()[0].payload, r#"{ "position": 70 }"#);
        d.hear("v", br#"{"state":"OPENING"}"#, false, 1);
        assert_eq!(d.card().summary, "S'ouvre");

        let mut t = dev(&[(
            "climate/t/climate",
            json!({ "unique_id": "t", "modes": ["off", "heat", "auto"], "mode_state_topic": "t", "mode_state_template": "{{ value_json.system_mode }}", "mode_command_topic": "t/set/system_mode", "temperature_state_topic": "t", "temperature_state_template": "{{ value_json.sp }}", "temperature_command_topic": "t/set/sp", "current_temperature_topic": "t", "current_temperature_template": "{{ value_json.local_temperature }}", "temp_step": 0.5, "min_temp": 5, "max_temp": 30, "action_topic": "t", "action_template": "{% set v = {'idle':'idle','heat':'heating'} %}{{ v[value_json.running_state] }}", "device": z2m("Tête") }),
        )]);
        t.hear("t", br#"{"system_mode":"heat","sp":20.5,"local_temperature":18.9,"running_state":"heat"}"#, false, 1);
        let c = t.card();
        assert_eq!((c.kind.as_str(), c.summary.as_str(), c.entities[0].info[0].text.as_str()), ("climate", "18,9 °C, réglé sur 20,5 °C", "Chauffe"));
        assert_eq!(t.plan("climate.t", "target", &json!(21.5), 1).unwrap()[0], Out { topic: "t/set/sp".into(), payload: "21.5".into(), qos: 0, retain: false });

        // Sans sujet d'état, la commande est supposée suivie ; et ouvrir se confirme.
        let mut s = dev(&[("lock/s", json!({ "name": "Porte", "unique_id": "s", "command_topic": "s/set" }))]);
        assert_eq!(s.plan("lock.s", "unlock", &Value::Null, 1).unwrap()[0].payload, "UNLOCK");
        let c = s.card();
        assert_eq!((c.summary.as_str(), c.entities[0].control("unlock").unwrap().confirm.is_some()), ("Déverrouillé", true));
    }

    #[test]
    fn sensors_buttons_and_settings_read_in_french() {
        let mut d = dev(&[
            ("sensor/p/temperature", json!({ "unique_id": "p_t", "device_class": "temperature", "unit_of_measurement": "°F", "state_topic": "p", "value_template": "{{ value_json.temperature }}", "device": z2m("Pièce") })),
            ("sensor/p/linkquality", json!({ "unique_id": "p_l", "name": "Linkquality", "entity_category": "diagnostic", "enabled_by_default": false, "unit_of_measurement": "lqi", "state_topic": "p", "value_template": "{{ value_json.linkquality }}", "device": z2m("Pièce") })),
            ("binary_sensor/p/contact", json!({ "unique_id": "p_c", "device_class": "door", "payload_on": false, "payload_off": true, "state_topic": "p", "value_template": "{{ value_json.contact }}", "expire_after": 60, "device": z2m("Pièce") })),
            ("select/p/power_on", json!({ "unique_id": "p_s", "name": "Power-on behavior", "entity_category": "config", "options": ["off", "previous"], "state_topic": "p", "value_template": "{{ value_json.pob }}", "command_topic": "p/set/pob", "device": z2m("Pièce") })),
            ("device_automation/p/single", json!({ "automation_type": "trigger", "type": "action", "subtype": "single", "payload": "single", "topic": "p/action", "device": z2m("Pièce") })),
            ("device_automation/p/double", json!({ "automation_type": "trigger", "type": "action", "subtype": "double", "payload": "double", "topic": "p/action", "device": z2m("Pièce") })),
        ]);
        d.hear("p", br#"{"temperature":68,"linkquality":120,"contact":false,"pob":"previous"}"#, false, 100);
        assert_eq!(d.hear("p/action", b"double", false, 100).as_deref(), Some("Bouton : appui double"));
        let c = d.card();
        let get = |id: &str| c.entities.iter().find(|e| e.id == id).unwrap();
        assert_eq!((get("sensor.p_t").name.as_str(), get("sensor.p_t").text.as_str(), get("sensor.p_t").state.as_str()), ("Température", "20 °C", "20.0"));
        assert_eq!((get("sensor.p_l").name.as_str(), get("sensor.p_l").text.as_str(), get("sensor.p_l").disabled), ("Qualité du signal", "120 lqi", true));
        assert_eq!((get("binary_sensor.p_c").name.as_str(), get("binary_sensor.p_c").text.as_str()), ("Porte", "Ouverte"));
        assert_eq!((get("select.p_s").name.as_str(), get("select.p_s").text.as_str()), ("Après une coupure de courant", "Comme avant"));
        assert!(get("event.action").text.starts_with("Appui double, le "));
        assert_eq!(c.entities.len(), 5);
        // Trop vieille, la mesure n'est plus dite.
        assert!(!d.expire(150) && d.expire(161));
        assert_eq!(d.card().entities.iter().find(|e| e.id == "binary_sensor.p_c").unwrap().text, "Inconnu");
        // Une annonce retirée emporte sa fonction.
        assert!(d.withdraw("homeassistant/select/p/power_on/config") && d.card().entities.len() == 4);
    }

    /// N'importe quel appareil du réseau peut s'annoncer : aucun nombre ne doit bloquer le pilote.
    #[test]
    fn absurd_numbers_in_an_announcement_do_no_harm() {
        let kinds: [(&str, &[&str], &[&str]); 8] = [
            ("sensor", &["suggested_display_precision", "expire_after"], &[]),
            ("light", &["min_mireds", "max_mireds", "min_kelvin", "max_kelvin", "brightness_scale", "qos"], &["on", "brightness", "temperature"]),
            ("fan", &["speed_range_min", "speed_range_max"], &["on", "speed"]),
            ("cover", &["position_open", "position_closed", "tilt_min", "tilt_max"], &["open", "position", "tilt"]),
            ("climate", &["min_temp", "max_temp", "temp_step", "precision"], &["target"]),
            ("number", &["min", "max", "step"], &["value"]),
            ("humidifier", &["min_humidity", "max_humidity"], &["on", "target"]),
            ("valve", &["position_open", "position_closed"], &["open", "position"]),
        ];
        let absurd = [json!("nan"), json!("inf"), json!("-inf"), json!(1e308), json!(-1e308), json!(4_000_000_000_u64), json!(0), json!(-7), json!("rien")];
        for (kind, numbers, keys) in kinds {
            for (a, b) in absurd.iter().flat_map(|a| absurd.iter().map(move |b| (a, b))) {
                let mut cfg = json!({ "name": "X", "unique_id": "x", "state_topic": "t/s", "command_topic": "t/c", "device": z2m("x"),
                    "brightness_state_topic": "t/v", "brightness_command_topic": "t/c", "color_temp_state_topic": "t/v", "color_temp_command_topic": "t/c",
                    "percentage_state_topic": "t/v", "percentage_command_topic": "t/c", "position_topic": "t/v", "set_position_topic": "t/c", "tilt_status_topic": "t/v", "tilt_command_topic": "t/c",
                    "temperature_state_topic": "t/v", "temperature_command_topic": "t/c", "target_humidity_state_topic": "t/v", "target_humidity_command_topic": "t/c" });
                for (n, k) in numbers.iter().enumerate() {
                    cfg[*k] = if n % 2 == 0 { a.clone() } else { b.clone() };
                }
                let mut d = dev(&[(&format!("{kind}/x/x"), cfg)]);
                for said in ["21.123456789", "0", "nan", "inf", "-1e308"] {
                    d.hear("t/s", said.as_bytes(), false, 1);
                    d.hear("t/v", said.as_bytes(), false, 1);
                    let card = d.card();
                    for c in card.entities.iter().flat_map(|e| &e.controls).filter(|c| c.kind == "range") {
                        let (min, max, step) = (c.min.unwrap(), c.max.unwrap(), c.step.unwrap());
                        assert!(min < max && step > 0.0 && (max - min + step).is_finite(), "{kind} {a} {b} : {c:?}");
                    }
                    assert!(card.entities.iter().all(|e| e.text.len() < 400), "{kind} {a} {b} : {card:?}");
                }
                d.expire(10);
                for k in keys {
                    for v in [json!(50), json!(1e308), json!(-3), json!(true)] {
                        let _ = d.plan(&format!("{kind}.x"), k, &v, 2);
                    }
                }
            }
        }
        // Des bornes et une précision raisonnables restent celles de l'appareil.
        let mut d = dev(&[("sensor/y/y", json!({ "name": "Y", "unique_id": "y", "state_topic": "t/s", "suggested_display_precision": 3, "device": z2m("y") }))]);
        d.hear("t/s", b"21.123456789", false, 1);
        assert_eq!(d.card().entities[0].text, "21,123");
    }

    #[test]
    fn a_tasmota_is_read_from_all_its_topics() {
        let c = json!({"dn":"Prise","fn":["Prise"],"hn":"t","mac":"DC4F22AABBCC","md":"S31","ty":0,"ofln":"Offline","onln":"Online","state":["OFF","ON"],"sw":"14","t":"tas","ft":"%prefix%/%topic%/","tp":["cmnd","stat","tele"],"rl":[1],"so":{},"lk":1,"lt_st":0});
        let s = json!({"sn":{"ENERGY":{"Total":1.2,"Power":[45,3]},"TempUnit":"C"}});
        let f = discovery::tasmota("DC4F22AABBCC", &c, Some(&s)).unwrap();
        let mut d = Dev::new(&f);
        d.announce(f);
        d.hear("tele/tas/LWT", b"Online", false, 1);
        d.hear("stat/tas/RESULT", br#"{"POWER":"ON"}"#, false, 1);
        d.hear("stat/tas/STATUS10", br#"{"StatusSNS":{"ENERGY":{"Total":3.4,"Power":[51,2]}}}"#, false, 1);
        let c = d.card();
        assert_eq!((c.kind.as_str(), c.on, c.online), ("plug", Some(true), true));
        assert!(c.entities.iter().any(|e| e.class == "power" && e.text == "51 W") && c.entities.iter().any(|e| e.class == "energy" && e.text == "3,4 kWh"));
        assert_eq!(d.plan("switch.dc4f22aabbcc_1", "on", &json!(false), 1).unwrap()[0], Out { topic: "cmnd/tas/POWER1".into(), payload: "OFF".into(), qos: 0, retain: false });
        // Un autre réglage dans le même sujet ne change pas l'état.
        d.hear("stat/tas/RESULT", br#"{"Dimmer":10}"#, false, 1);
        assert_eq!(d.card().on, Some(true));
    }

    #[test]
    fn absurd_announcements_never_stop_the_server() {
        let light = json!({ "name": "Lampe", "schema": "json", "brightness": true, "brightness_scale": 254, "supported_color_modes": ["xy", "color_temp"], "min_mireds": 250, "max_mireds": 454, "command_topic": "l/set", "state_topic": "l", "unique_id": "l1", "effect": true, "effect_list": ["blink"], "availability": [{ "topic": "l/ok" }], "device": z2m("L") });
        let sensor = json!({ "name": "Mesure", "device_class": "temperature", "unit_of_measurement": "°C", "state_topic": "s", "value_template": "{{ value_json.t | round(1) }}", "suggested_display_precision": 1, "unique_id": "s1", "device": z2m("S") });
        let climate = json!({ "name": "Chauffage", "temperature_command_topic": "c/t", "temperature_state_topic": "c", "temperature_state_template": "{{ value_json.t }}", "min_temp": 5, "max_temp": 30, "temp_step": 0.5, "modes": ["off", "heat"], "mode_command_topic": "c/m", "mode_state_topic": "c", "unique_id": "c1", "device": z2m("C") });
        let cover = json!({ "name": "Volet", "command_topic": "v/set", "position_topic": "v", "set_position_topic": "v/p", "position_open": 100, "position_closed": 0, "unique_id": "v1", "device": z2m("V") });
        let number = json!({ "name": "Réglage", "command_topic": "n/set", "state_topic": "n", "min": 0, "max": 10, "step": 1, "unique_id": "n1", "device": z2m("N") });
        let says = [r#"{"state":"ON","brightness":300,"color":{"x":-1,"y":0},"color_temp":0,"t":1e400}"#, r#"{"state":[],"brightness":"é","t":21.55}"#, "", "NaN", "-1", "1e308", "\u{0}é"];
        for (kind, cfg) in [("light", light), ("sensor", sensor), ("climate", climate), ("cover", cover), ("number", number)] {
            crate::noise::damaged_json(&cfg, |cfg| {
                let Some(f) = discovery::home_assistant(&format!("homeassistant/{kind}/x/config"), cfg.to_string().as_bytes()) else { return };
                let mut d = Dev::new(&f);
                d.announce(f);
                for topic in d.topics() {
                    for s in says {
                        d.hear(&topic, s.as_bytes(), false, 1);
                    }
                }
                let card = d.card();
                for e in &card.entities {
                    for c in &e.controls {
                        for v in [json!(1e308), json!(-1), json!("é"), json!(true), json!(null)] {
                            let _ = d.plan(&e.id, &c.key, &v, 2);
                        }
                    }
                }
            });
        }
        let tasmota = json!({ "ip": "192.168.1.9", "dn": "Prise", "fn": ["Prise", null], "hn": "prise", "mac": "AABBCCDDEEFF", "md": "NOUS", "ofln": "Offline", "onln": "Online", "state": ["OFF", "ON", "TOGGLE", "HOLD"], "sw": "14.0", "t": "prise", "ft": "%prefix%/%topic%/", "tp": ["cmnd", "stat", "tele"], "rl": [1, 2, 3], "so": { "17": 1, "68": 0 }, "lk": 1, "lt_st": 5, "dslp": 0 });
        let sensors = json!({ "sn": { "Time": "2026", "ENERGY": { "Power": 45, "Today": 1.5, "Voltage": [230, 231] }, "DS18B20": { "Temperature": 21.5 } }, "ver": 1 });
        for mac in ["AABBCCDDEEFF", "é", "éééé", ""] {
            let read = |c: &Value, s: &Value| {
                if let Some(f) = discovery::tasmota(mac, c, Some(s)) {
                    let mut d = Dev::new(&f);
                    d.announce(f);
                    d.card();
                }
            };
            crate::noise::damaged_json(&tasmota, |c| read(c, &sensors));
            crate::noise::damaged_json(&sensors, |s| read(&tasmota, s));
        }
    }
}
