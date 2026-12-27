//! Hôte des intégrations simulé : les mêmes messages que `host.py`, sans Python ni appareil. Pour la
//! démo et les essais.

use super::{HaAction, HaControl, HaDevice, HaEntity, HaEntry, HaField, HaForm, HaFound, HaInfo, HaIntegration, HaOption};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub struct Sim {
    /// Vide une fois arrêté.
    events: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    state: Mutex<State>,
}

struct State {
    entries: Vec<HaEntry>,
    devices: Vec<HaDevice>,
    found: Vec<HaFound>,
    /// Formulaires ouverts : ce qu'ils font, et leur étape.
    flows: Vec<(String, Purpose, HaForm)>,
    next: u64,
}

#[derive(Clone, Debug, PartialEq)]
enum Purpose {
    Add(String),
    Options(String),
    Reconfigure(String),
    Reauth(String),
    Subentry(String),
}

fn opts(list: &[(&str, &str)]) -> Vec<HaOption> {
    list.iter().map(|(v, l)| HaOption { v: json!(v), l: l.to_string() }).collect()
}

fn ctl(key: &str, kind: &str, label: &str, value: Value) -> HaControl {
    HaControl { key: key.into(), kind: kind.into(), label: label.into(), value, ..Default::default() }
}

fn switch(on: bool) -> HaControl {
    HaControl { power: true, ..ctl("on", "switch", "Allumé", json!(on)) }
}

fn range(key: &str, label: &str, value: f64, (min, max, step): (f64, f64, f64), unit: &str) -> HaControl {
    let value = if value.fract() == 0.0 { json!(value as i64) } else { json!(value) };
    HaControl { min: Some(min), max: Some(max), step: Some(step), unit: Some(unit.into()).filter(|u: &String| !u.is_empty()), ..ctl(key, "range", label, value) }
}

fn choice(key: &str, label: &str, value: &str, options: &[(&str, &str)]) -> HaControl {
    HaControl { options: opts(options), ..ctl(key, "choice", label, json!(value)) }
}

fn entity(id: &str, name: &str, controls: Vec<HaControl>) -> HaEntity {
    let kind = id.split('.').next().unwrap_or_default().to_string();
    HaEntity { id: id.into(), kind, name: name.into(), whole: false, ok: true, state: "on".into(), controls, ..Default::default() }
}

fn sensor(id: &str, name: &str, class: &str, cat: &str, text: &str) -> HaEntity {
    HaEntity { class: class.into(), cat: cat.into(), state: text.into(), text: text.into(), ..entity(id, name, Vec::new()) }
}

fn devices() -> Vec<HaDevice> {
    let base = |id: &str, entry: &str, domain: &str, integration: &str, name: &str| HaDevice {
        id: id.into(),
        entry: entry.into(),
        domain: domain.into(),
        integration: integration.into(),
        name: name.into(),
        online: true,
        ..Default::default()
    };
    let effects = [("Solid", "Uni"), ("Rainbow", "Arc-en-ciel"), ("Candle", "Bougie"), ("Sunrise", "Lever de soleil")];
    let strip = HaDevice {
        maker: "WLED".into(),
        model: "ESP32".into(),
        version: "0.16.1".into(),
        area: "Salon".into(),
        entities: vec![
            HaEntity {
                whole: true,
                info: vec![HaInfo { label: "Palette".into(), text: "Couchant".into() }],
                ..entity(
                    "light.ruban_led",
                    "Lumière",
                    vec![
                        switch(true),
                        HaControl { power: true, ..range("brightness", "Luminosité", 60.0, (1.0, 100.0, 1.0), "%") },
                        HaControl { power: true, ..ctl("color", "color", "Couleur", json!([28.0, 82.0])) },
                        HaControl { power: true, ..choice("effect", "Effet", "Candle", &effects) },
                    ],
                )
            },
            HaEntity { cat: "config".into(), text: "128".into(), ..entity("number.ruban_led_speed", "Vitesse de l'effet", vec![range("value", "Valeur", 128.0, (0.0, 255.0, 1.0), "")]) },
            HaEntity { cat: "config".into(), text: "Éteint".into(), state: "off".into(), ..entity("switch.ruban_led_nightlight", "Veilleuse", vec![switch(false)]) },
            HaEntity {
                cat: "config".into(),
                text: "Aucune".into(),
                ..entity("select.ruban_led_playlist", "Liste de lecture", vec![choice("value", "Choix", "none", &[("none", "Aucune"), ("soir", "Soirée"), ("fete", "Fête")])])
            },
            HaEntity { cat: "config".into(), state: "unknown".into(), text: "Pas encore utilisé".into(), ..entity("button.ruban_led_restart", "Redémarrer", vec![ctl("press", "button", "Lancer", Value::Null)]) },
            sensor("sensor.ruban_led_current", "Courant estimé", "current", "diagnostic", "412 mA"),
            sensor("sensor.ruban_led_uptime", "Démarré", "timestamp", "diagnostic", "Hier à 18:04"),
            HaEntity { cat: "diagnostic".into(), disabled: true, ok: false, state: String::new(), ..sensor("sensor.ruban_led_rssi", "Signal Wi-Fi", "signal_strength", "diagnostic", "Pas affiché") },
        ],
        ..base("wled-1", "entry-wled", "wled", "WLED", "Ruban LED")
    };
    let sources = [("tv", "Téléviseur"), ("line", "Entrée ligne"), ("radio", "Radio")];
    let speaker = HaDevice {
        maker: "Sonos".into(),
        model: "Era 100".into(),
        version: "17.1".into(),
        area: "Cuisine".into(),
        entities: vec![
            HaEntity {
                whole: true,
                state: "playing".into(),
                text: "Miles Davis – So What".into(),
                info: vec![HaInfo { label: "Album".into(), text: "Kind of Blue".into() }],
                ..entity(
                    "media_player.enceinte",
                    "Lecteur",
                    vec![
                        ctl("previous", "button", "Précédent", Value::Null),
                        ctl("pause", "button", "Pause", Value::Null),
                        ctl("next", "button", "Suivant", Value::Null),
                        range("volume", "Volume", 24.0, (0.0, 100.0, 1.0), "%"),
                        ctl("mute", "switch", "Muet", json!(false)),
                        choice("source", "Source", "radio", &sources),
                        ctl("shuffle", "switch", "Lecture aléatoire", json!(false)),
                        choice("repeat", "Répéter", "off", &[("off", "Éteint"), ("one", "Le titre"), ("all", "Tout")]),
                    ],
                )
            },
            HaEntity { cat: "config".into(), text: "Allumé".into(), ..entity("switch.enceinte_loudness", "Compensation des basses", vec![switch(true)]) },
            HaEntity { cat: "config".into(), text: "2".into(), ..entity("number.enceinte_bass", "Basses", vec![range("value", "Valeur", 2.0, (-10.0, 10.0, 1.0), "")]) },
        ],
        ..base("sonos-1", "entry-sonos", "sonos", "Sonos", "Enceinte de la cuisine")
    };
    let modes = [("off", "Éteint"), ("heat", "Chauffer"), ("auto", "Automatique")];
    let thermostat = HaDevice {
        maker: "Tado".into(),
        model: "Smart Radiator Thermostat X".into(),
        area: "Chambre".into(),
        entities: vec![
            HaEntity {
                whole: true,
                state: "off".into(),
                text: "Éteint".into(),
                ..entity(
                    "climate.chambre",
                    "Chauffage",
                    vec![
                        HaControl { power: true, ..choice("mode", "Mode", "off", &modes) },
                        HaControl { power: true, ..range("target", "Température voulue", 19.0, (5.0, 25.0, 0.5), "°C") },
                        HaControl { power: true, ..choice("preset", "Préréglage", "home", &[("home", "Présent"), ("away", "Absent"), ("boost", "Boost")]) },
                    ],
                )
            },
            sensor("sensor.chambre_temperature", "Température", "temperature", "", "18,6 °C"),
            sensor("sensor.chambre_humidity", "Humidité", "humidity", "", "52 %"),
            sensor("sensor.chambre_battery", "Batterie", "battery", "diagnostic", "87 %"),
            HaEntity { cat: "config".into(), text: "Éteint".into(), state: "off".into(), ..entity("switch.chambre_child_lock", "Verrou enfants", vec![switch(false)]) },
        ],
        ..base("tado-1", "entry-tado", "tado", "Tado", "Radiateur de la chambre")
    };
    let mut all = vec![strip, speaker, thermostat];
    all.iter_mut().for_each(refresh);
    all
}

fn entries() -> Vec<HaEntry> {
    let e = |id: &str, domain: &str, title: &str, integration: &str| HaEntry {
        id: id.into(),
        domain: domain.into(),
        title: title.into(),
        integration: integration.into(),
        state: "loaded".into(),
        reconfigure: true,
        ..Default::default()
    };
    vec![
        HaEntry { options: true, ..e("entry-wled", "wled", "Ruban LED", "WLED") },
        HaEntry { options: true, ..e("entry-sonos", "sonos", "Sonos", "Sonos") },
        HaEntry { adds: opts(&[("zone", "Ajouter une zone")]), ..e("entry-tado", "tado", "Maison", "Tado") },
    ]
}

fn catalog() -> Vec<HaIntegration> {
    let i = |domain: &str, name: &str, brand: &str, local: bool| HaIntegration { domain: domain.into(), name: name.into(), brand: brand.into(), local: Some(local), ..Default::default() };
    vec![
        i("androidtv_remote", "Android TV Remote", "Google", true),
        i("cast", "Google Cast", "Google", true),
        i("elgato", "Elgato Light", "Elgato", true),
        HaIntegration { native: Some("Freebox".into()), ..i("freebox", "Freebox", "Free", true) },
        i("heos", "Denon HEOS", "Denon", true),
        i("hue", "Philips Hue", "Philips", true),
        HaIntegration { browser: true, ..i("netatmo", "Netatmo", "Netatmo", false) },
        HaIntegration { native: Some("Matter".into()), ..i("matter", "Matter", "", true) },
        i("met", "Météo (Met.no)", "", false),
        HaIntegration { native: Some("MQTT".into()), ..i("mqtt", "MQTT", "", true) },
        i("shelly", "Shelly", "Shelly", true),
        i("sonos", "Sonos", "Sonos", true),
        HaIntegration { radio: Some("bluetooth".into()), ..i("switchbot", "SwitchBot Bluetooth", "SwitchBot", true) },
        i("tado", "Tado", "Tado", false),
        HaIntegration { native: Some("Smart Life et Tuya".into()), ..i("tuya", "Tuya", "Tuya", false) },
        i("wled", "WLED", "WLED", true),
    ]
}

/// Recalcule la tuile d'un appareil après un changement, comme l'hôte.
fn refresh(d: &mut HaDevice) {
    if d.main.is_none() {
        d.main = d.entities.first().map(|e| e.id.clone());
    }
    let Some(e) = d.main.clone().and_then(|id| d.entities.iter_mut().find(|e| e.id == id)) else { return };
    let number = |k: &str| e.controls.iter().find(|c| c.key == k).and_then(HaControl::number);
    let (mut on, mut level) = (e.controls.iter().find(|c| c.key == "on").map(HaControl::on), None);
    let mut summary = e.text.clone();
    match e.kind.as_str() {
        "light" => {
            let lit = on == Some(true);
            (e.state, e.text) = if lit { ("on".into(), "Allumé".into()) } else { ("off".into(), "Éteint".into()) };
            level = number("brightness").filter(|_| lit).map(|b| b / 100.0);
            summary = level.map(|l| format!("{} %", (l * 100.0).round())).unwrap_or_else(|| e.text.clone());
        }
        "climate" => {
            let mode = e.controls.iter().find(|c| c.key == "mode").map(|c| (super::shown(&c.value), c.option_label(&c.value).unwrap_or_default().to_string())).unwrap_or_default();
            (e.state, e.text) = mode;
            let lit = e.state != "off";
            on = Some(lit);
            summary = if lit { format!("18,6 °C, réglé sur {} °C", crate::kinds::fr(number("target").unwrap_or(0.0), 1)) } else { "18,6 °C".into() };
        }
        _ => {}
    }
    d.kind = e.kind.clone();
    (d.on, d.level, d.summary) = (on, level, summary);
}

fn field(key: &str, label: &str, kind: &str, required: bool) -> HaField {
    HaField { key: key.into(), label: label.into(), kind: kind.into(), required, ..Default::default() }
}

impl Sim {
    /// L'hôte et ses événements ; les premiers sont déjà partis.
    pub fn start(version: &str) -> (Arc<Sim>, mpsc::UnboundedReceiver<Value>) {
        let (events, heard) = mpsc::unbounded_channel();
        let found = vec![
            HaFound { key: "hue|192.168.1.23".into(), domain: "hue".into(), name: "Hue Bridge".into(), host: "192.168.1.23".into(), integration: "Philips Hue".into() },
            HaFound { key: "androidtv_remote|192.168.1.31".into(), domain: "androidtv_remote".into(), name: "Télé du salon".into(), host: "192.168.1.31".into(), integration: "Android TV Remote".into() },
        ];
        let sim = Arc::new(Sim { events: Mutex::new(Some(events)), state: Mutex::new(State { entries: entries(), devices: devices(), found, flows: Vec::new(), next: 1 }) });
        sim.send(json!({ "event": "ready", "version": format!("{version} (simulé)") }));
        sim.send_store();
        let all = sim.state.lock().unwrap().devices.clone();
        sim.send(json!({ "event": "devices", "changed": all, "gone": [] }));
        sim.send_status();
        (sim, heard)
    }

    pub fn stop(&self) {
        self.events.lock().unwrap().take();
    }

    fn send(&self, event: Value) {
        if let Some(tx) = self.events.lock().unwrap().as_ref() {
            let _ = tx.send(event);
        }
    }

    /// Un enregistrement secret, comme en fait Home Assistant.
    fn send_store(&self) {
        let list: Vec<Value> = self.state.lock().unwrap().entries.iter().map(|e| json!({ "entry_id": e.id, "domain": e.domain, "title": e.title, "source": "user", "disabled_by": null, "data": { "password": format!("mot-de-passe-de-demo-{}", e.domain) } })).collect();
        self.send(json!({ "event": "store", "key": "core.config_entries", "data": json!({ "data": { "entries": list } }).to_string() }));
    }

    fn send_status(&self) {
        let s = self.state.lock().unwrap();
        self.send(json!({ "event": "status", "entries": s.entries, "found": s.found }));
    }

    /// Modifie un appareil et l'annonce.
    fn change(&self, id: &str, f: impl FnOnce(&mut HaDevice) -> Result<()>) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let d = s.devices.iter_mut().find(|d| d.id == id || d.entities.iter().any(|e| e.id == id)).ok_or_else(|| anyhow!("l'appareil ne répond pas"))?;
        f(d)?;
        refresh(d);
        self.send(json!({ "event": "devices", "changed": [d], "gone": [] }));
        Ok(())
    }

    /// Essais : quelqu'un touche l'appareil (bouton, télécommande).
    pub fn touch(&self, entity: &str, key: &str, value: Value) -> Result<()> {
        self.set(entity, key, value)
    }

    /// Essais : l'intégration ne sait plus démarrer.
    pub fn break_entry(&self, entry: &str) {
        let mut s = self.state.lock().unwrap();
        s.entries.iter_mut().filter(|e| e.id == entry).for_each(|e| (e.state, e.problem) = ("setup_error".into(), "Version non prise en charge".into()));
        drop(s);
        self.send_status();
    }

    /// Essais : l'intégration tombe en panne, ou se rétablit.
    pub fn set_problem(&self, entry: &str, problem: &str) {
        let mut s = self.state.lock().unwrap();
        let mut hit = Vec::new();
        for e in s.entries.iter_mut().filter(|e| e.id == entry) {
            e.problem = problem.into();
            e.state = if problem.is_empty() { "loaded" } else { "setup_retry" }.into();
        }
        for d in s.devices.iter_mut().filter(|d| d.entry == entry) {
            d.online = problem.is_empty();
            hit.push(d.clone());
        }
        drop(s);
        self.send(json!({ "event": "devices", "changed": hit, "gone": [] }));
        self.send_status();
    }

    fn set(&self, entity: &str, key: &str, value: Value) -> Result<()> {
        self.change(entity, |d| {
            let e = d.entities.iter_mut().find(|e| e.id == entity).ok_or_else(|| anyhow!("l'appareil ne répond pas"))?;
            let whole = e.whole;
            let c = e.controls.iter_mut().find(|c| c.key == key).ok_or_else(|| anyhow!("cette commande n'existe plus sur l'appareil"))?;
            match c.kind.as_str() {
                "range" => {
                    let v = value.as_f64().ok_or_else(|| anyhow!("valeur invalide"))?;
                    let (lo, hi) = (c.min.unwrap_or(f64::MIN), c.max.unwrap_or(f64::MAX));
                    if !(lo..=hi).contains(&v) {
                        bail!("valeur hors limites ({lo} à {hi})");
                    }
                    c.value = if v.fract() == 0.0 { json!(v as i64) } else { json!(v) };
                }
                "choice" => c.value = c.options.iter().find(|o| super::same(&o.v, &value)).ok_or_else(|| anyhow!("choix inconnu de l'appareil"))?.v.clone(),
                "button" => {}
                _ => c.value = value.clone(),
            }
            let (kind, shown) = (c.kind.clone(), c.option_label(&c.value).map(str::to_string).unwrap_or_else(|| super::shown(&c.value)));
            match (e.kind.as_str(), key) {
                // Régler une lampe éteinte l'allume.
                ("light", k) if k != "on" => e.controls.iter_mut().filter(|c| c.key == "on").for_each(|c| c.value = json!(true)),
                ("climate", "target") => e.controls.iter_mut().filter(|c| c.key == "mode" && c.value == "off").for_each(|c| c.value = json!("heat")),
                ("media_player", "pause" | "play") => {
                    let pause = key == "pause";
                    let was = e.text.trim_end_matches(" (en pause)").to_string();
                    e.text = if pause { format!("{was} (en pause)") } else { was };
                    e.state = if pause { "paused" } else { "playing" }.into();
                    let next = if pause { ctl("play", "button", "Lecture", Value::Null) } else { ctl("pause", "button", "Pause", Value::Null) };
                    e.controls.iter_mut().filter(|c| c.key == key).for_each(|c| *c = next.clone());
                }
                ("button", _) => e.text = "À l'instant".into(),
                ("switch", _) => {
                    let on = value == Value::Bool(true);
                    (e.state, e.text) = if on { ("on".into(), "Allumé".into()) } else { ("off".into(), "Éteint".into()) };
                }
                _ if !whole && kind != "button" => (e.state, e.text) = (shown.clone(), shown),
                _ => {}
            }
            Ok(())
        })
    }

    pub async fn call(&self, cmd: &str, a: Value) -> Result<Value> {
        // Un vrai appareil met un instant à répondre.
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        match cmd {
            "set" => self.set(&text("entity"), &text("key"), a["value"].clone()).map(|()| json!(true)),
            "show" => self.show(&text("entity"), a["on"] == true).map(|()| json!(true)),
            "refresh" | "reload" => Ok(json!(true)),
            "catalog" => Ok(serde_json::to_value(catalog())?),
            "status" => {
                let s = self.state.lock().unwrap();
                Ok(json!({ "entries": s.entries, "found": s.found }))
            }
            "actions" => Ok(serde_json::to_value(self.actions(&text("entry")))?),
            "run" => Ok(if text("service") == "get_queue" { json!("[\n  \"So What\",\n  \"Freddie Freeloader\"\n]") } else { Value::Null }),
            "remove" => self.remove(&text("entry")).map(|()| json!(true)),
            "flow_start" => Ok(serde_json::to_value(self.flow_start(&a)?)?),
            "flow_next" => Ok(serde_json::to_value(self.flow_next(&text("flow"), &a["input"])?)?),
            "flow_abort" => {
                let id = text("flow");
                self.state.lock().unwrap().flows.retain(|f| f.0 != id);
                Ok(json!(true))
            }
            _ => bail!("commande inconnue"),
        }
    }

    fn show(&self, entity: &str, on: bool) -> Result<()> {
        self.change(entity, |d| {
            let e = d.entities.iter_mut().find(|e| e.id == entity).ok_or_else(|| anyhow!("cet élément n'existe plus"))?;
            (e.disabled, e.ok) = (!on, on);
            e.text = if on { "-58 dBm" } else { "Pas affiché" }.into();
            Ok(())
        })
    }

    fn remove(&self, entry: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if !s.entries.iter().any(|e| e.id == entry) {
            bail!("cette intégration n'est plus là");
        }
        s.entries.retain(|e| e.id != entry);
        let gone: Vec<String> = s.devices.iter().filter(|d| d.entry == entry).map(|d| d.id.clone()).collect();
        s.devices.retain(|d| d.entry != entry);
        drop(s);
        self.send_store();
        self.send(json!({ "event": "devices", "changed": [], "gone": gone }));
        self.send_status();
        Ok(())
    }

    fn actions(&self, entry: &str) -> Vec<HaAction> {
        let domain = self.state.lock().unwrap().entries.iter().find(|e| e.id == entry).map(|e| e.domain.clone()).unwrap_or_default();
        match domain.as_str() {
            "wled" => vec![HaAction {
                service: "effect".into(),
                name: "Régler un effet".into(),
                help: "Lance un effet avec sa vitesse et son intensité.".into(),
                target: true,
                fields: vec![
                    HaField { options: opts(&[("Rainbow", "Arc-en-ciel"), ("Candle", "Bougie")]), ..field("effect", "Effet", "choice", true) },
                    HaField { min: Some(0.0), max: Some(255.0), step: Some(1.0), slider: true, value: json!(128), ..field("speed", "Vitesse", "number", false) },
                ],
            }],
            "sonos" => vec![
                HaAction { service: "get_queue".into(), name: "Lire la file d'attente".into(), help: "Donne les titres à venir.".into(), target: true, fields: Vec::new() },
                HaAction {
                    service: "set_sleep_timer".into(),
                    name: "Minuterie de sommeil".into(),
                    help: "Arrête la musique après un délai.".into(),
                    target: true,
                    fields: vec![HaField { min: Some(1.0), max: Some(120.0), whole: true, unit: Some("min".into()), value: json!(30), ..field("sleep_time", "Durée", "number", true) }],
                },
            ],
            _ => Vec::new(),
        }
    }

    // ---- Formulaires ---------------------------------------------------------------------------

    fn flow_start(&self, a: &Value) -> Result<HaForm> {
        let mut s = self.state.lock().unwrap();
        let entry = a["entry"].as_str().unwrap_or_default().to_string();
        let known = s.entries.iter().find(|e| e.id == entry).cloned();
        let mut host = String::new();
        let purpose = match a["kind"].as_str().unwrap_or_default() {
            "add" => Purpose::Add(a["domain"].as_str().unwrap_or_default().into()),
            "found" => {
                let f = s.found.iter().find(|f| Some(f.key.as_str()) == a["key"].as_str()).ok_or_else(|| anyhow!("cet appareil n'est plus proposé"))?;
                host = f.host.clone();
                Purpose::Add(f.domain.clone())
            }
            "options" => Purpose::Options(entry),
            "reconfigure" => Purpose::Reconfigure(entry),
            "reauth" => Purpose::Reauth(entry),
            "subentry" => Purpose::Subentry(entry),
            _ => bail!("formulaire inconnu"),
        };
        let domain = match &purpose {
            Purpose::Add(d) => d.clone(),
            _ => known.as_ref().map(|e| e.domain.clone()).ok_or_else(|| anyhow!("cette intégration n'est plus là"))?,
        };
        let name = catalog().into_iter().find(|i| i.domain == domain).map(|i| i.name).ok_or_else(|| anyhow!("intégration inconnue"))?;
        let id = format!("flow-{}", s.next);
        s.next += 1;
        let mut form = HaForm { flow: id.clone(), domain: domain.clone(), integration: name.clone(), kind: "form".into(), title: name, ..Default::default() };
        match &purpose {
            Purpose::Add(_) if domain == "heos" => {
                form.kind = "menu".into();
                form.text = "Comment trouver ton ampli ?".into();
                form.options = opts(&[("broker", "Saisir son adresse"), ("local", "Le chercher sur le réseau")]);
            }
            Purpose::Add(_) => {
                form.text = "Indique l'adresse de l'appareil sur ton réseau.".into();
                form.fields = vec![
                    HaField { help: "Exemple : 192.168.1.20".into(), value: Some(host).filter(|h| !h.is_empty()).map(Value::from).unwrap_or_default(), ..field("host", "Adresse", "text", true) },
                    HaField { value: json!(true), ..field("ssl", "Connexion chiffrée", "bool", false) },
                ];
            }
            Purpose::Options(_) => {
                form.title = "Réglages".into();
                form.fields = vec![
                    HaField { value: json!(false), help: "Garde un segment principal qui commande tous les autres.".into(), ..field("keep_main", "Garder la lumière principale", "bool", false) },
                    HaField { value: json!(10), min: Some(5.0), max: Some(300.0), step: Some(5.0), whole: true, unit: Some("s".into()), ..field("interval", "Relecture toutes les", "number", true) },
                ];
            }
            Purpose::Reconfigure(_) => form.fields = vec![HaField { value: json!("192.168.1.40"), ..field("host", "Adresse", "text", true) }],
            Purpose::Reauth(_) => form.fields = vec![HaField { secret: true, ..field("password", "Mot de passe", "text", true) }],
            Purpose::Subentry(_) => form.fields = vec![field("name", "Nom de la zone", "text", true)],
        }
        s.flows.push((id, purpose, form.clone()));
        Ok(form)
    }

    fn flow_next(&self, id: &str, input: &Value) -> Result<HaForm> {
        let mut s = self.state.lock().unwrap();
        let at = s.flows.iter().position(|f| f.0 == id).ok_or_else(|| anyhow!("ce formulaire a expiré, recommence"))?;
        let (_, purpose, mut form) = s.flows[at].clone();
        form.errors.clear();
        form.refused = false;
        let given = input.as_object().cloned().unwrap_or_else(Map::new);
        let text = |k: &str| given.get(k).map(super::shown).unwrap_or_default();
        if form.kind == "menu" {
            form.kind = "form".into();
            form.options.clear();
            form.text = String::new();
            form.fields = vec![field("host", "Adresse du serveur MQTT", "text", true), HaField { secret: true, ..field("password", "Mot de passe", "text", false) }];
            s.flows[at].2 = form.clone();
            return Ok(form);
        }
        if let Some(f) = super::missing(&form.fields, &given) {
            form.errors.insert(f.key.clone(), "Champ obligatoire".into());
            return Ok(form);
        }
        if let Purpose::Add(domain) = &purpose {
            // Une adresse finissant par .0 ne répond jamais : pour essayer l'échec.
            if text("host").ends_with(".0") {
                form.errors.insert("base".into(), "Échec de la connexion".into());
                return Ok(form);
            }
            // Le pont Hue demande qu'on appuie sur son bouton.
            if domain == "hue" && form.kind == "form" {
                form.kind = "progress".into();
                form.text = "Appuie sur le bouton du pont Hue.".into();
                form.fields.clear();
                s.flows[at].2 = form.clone();
                return Ok(form);
            }
            let (entry, n) = (format!("entry-{}", s.next), s.next);
            s.next += 1;
            let (title, integration) = (form.integration.clone(), form.integration.clone());
            s.entries.push(HaEntry { id: entry.clone(), domain: domain.clone(), title: title.clone(), integration: integration.clone(), state: "loaded".into(), reconfigure: true, ..Default::default() });
            let mut d = HaDevice {
                id: format!("{domain}-{n}"),
                entry: entry.clone(),
                domain: domain.clone(),
                integration,
                name: format!("Lampe {title}"),
                online: true,
                entities: vec![HaEntity {
                    whole: true,
                    ..entity(&format!("light.{domain}_{n}"), "Lumière", vec![switch(false), HaControl { power: true, ..range("brightness", "Luminosité", 100.0, (1.0, 100.0, 1.0), "%") }])
                }],
                ..Default::default()
            };
            refresh(&mut d);
            self.send(json!({ "event": "devices", "changed": [d], "gone": [] }));
            s.devices.push(d);
            s.found.retain(|f| f.domain != *domain);
            (form.title, form.entry) = (title, Some(entry));
        }
        // Comme le vrai module, quand l'intégration garde un secret que ce formulaire ne montre pas.
        if matches!(purpose, Purpose::Reconfigure(_)) && form.fields.iter().any(|f| f.key == "host" && f.value != text("host")) {
            form.errors.insert("base".into(), "L'adresse a changé, et le secret enregistré ne peut pas être retapé ici : retire cette intégration, puis ajoute-la avec la nouvelle adresse.".into());
            form.refused = true;
            return Ok(form);
        }
        if let Purpose::Reauth(e) | Purpose::Reconfigure(e) = &purpose {
            s.entries.iter_mut().filter(|x| x.id == *e).for_each(|x| (x.reauth, x.problem, x.state) = (None, String::new(), "loaded".into()));
        }
        s.flows.remove(at);
        drop(s);
        self.send_status();
        form.kind = "done".into();
        form.fields.clear();
        form.text = String::new();
        Ok(form)
    }
}
