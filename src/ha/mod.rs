//! Intégrations Home Assistant dans HomeSmart, sans installer Home Assistant.
//!
//! Module facultatif : rien n'est téléchargé tant qu'on ne l'active pas. Un processus Python à part
//! (`host.py`, lancé et surveillé par le serveur) fait tourner le cœur officiel de Home Assistant
//! (paquet `homeassistant`, Apache-2.0) sans page web, sans historique et sans automatismes ; les
//! programmes, le journal et les protections restent ceux de HomeSmart.
//!
//! - `install` : télécharge Python et le paquet, dans le dossier de données ;
//! - `versions` : ce que PyPI publie de plus récent ;
//! - `trial` : essai à vide d'une nouvelle version, avant de lui confier quoi que ce soit ;
//! - `link` : le dialogue avec le processus (une ligne de JSON par message, aucun port réseau) ;
//! - `sim` : un hôte simulé, pour la démo et les essais.
//!
//! L'hôte ramène tous les types d'appareils à quelques commandes simples (`HaControl`) : les clients
//! les affichent sans rien connaître de Home Assistant.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub mod install;
pub mod link;
pub mod sim;
pub mod trial;
pub mod versions;

/// Version du paquet `homeassistant` essayée avec ce HomeSmart : celle d'une première installation. Une
/// plus récente ne vient que d'une mise à jour demandée, essayée d'abord à part (`trial`).
pub const HA_VERSION: &str = "2026.12.3";

/// Début des identifiants d'appareils venus d'une intégration.
pub const ID_PREFIX: &str = "ha-";

/// Cet identifiant désigne-t-il un appareil décrit par ce modèle (venu d'une intégration ou d'un
/// protocole natif) ?
pub fn is_id(id: &str) -> bool {
    id.starts_with(ID_PREFIX) || crate::native::Protocol::of(id).is_some()
}

/// Identifiant de cet appareil chez l'hôte.
pub(crate) fn raw(id: &str) -> &str {
    id.strip_prefix(ID_PREFIX).unwrap_or(id)
}

// ---- Configuration ---------------------------------------------------------------------------

/// Module activé, et réglages HomeSmart de chaque appareil.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaConfig {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub devices: BTreeMap<String, HaPrefs>,
    /// Démo et essais : hôte simulé.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sim: bool,
    /// Dernière version de Home Assistant qui a servi : une plus ancienne ne relirait pas ses données.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Mise à jour essayée puis annulée : plus lancée toute seule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// Dernière mise à jour annoncée au journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announced: Option<String>,
}

/// Réglages HomeSmart d'un appareil ; `None` : valeur par défaut.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Demander avant d'allumer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_on: Option<bool>,
    /// Demander avant d'éteindre (prise qui alimente un PC, un congélateur…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_off: Option<bool>,
    /// Retiré de l'accueil.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

impl HaPrefs {
    /// Reprend les champs donnés par `p` ; un nom ou une pièce vide revient à la valeur d'origine.
    pub fn apply(&mut self, p: &HaPrefs) {
        let text = |s: &String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(n) = &p.name {
            self.name = text(n);
        }
        if let Some(r) = &p.room {
            self.room = text(r);
        }
        self.confirm_on = p.confirm_on.or(self.confirm_on);
        self.confirm_off = p.confirm_off.or(self.confirm_off);
        self.hidden = p.hidden.or(self.hidden);
    }
}

/// Données des intégrations (mots de passe, jetons, appareils connus), chiffrées, à côté de la
/// configuration.
pub fn store_path(config: &Path) -> PathBuf {
    config.with_extension("integrations.json")
}

/// Nom de ces données pour `protect`.
pub const STORE_AS: &str = "integrations";

/// Ces mêmes données, telles qu'elles étaient avant la dernière mise à jour : la version d'avant ne sait
/// pas relire ce que la nouvelle écrit.
pub fn before_path(config: &Path) -> PathBuf {
    config.with_extension("integrations-before.json")
}

/// Contenu de `before_path`, chiffré lui aussi.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Before {
    /// Version de Home Assistant qui les a écrites.
    pub version: String,
    /// Quand (RFC 3339).
    pub at: String,
    pub store: BTreeMap<String, String>,
}

pub fn read_before(config: &Path) -> anyhow::Result<Option<Before>> {
    let Some((plain, _)) = crate::protect::read_file(&before_path(config), STORE_AS)? else { return Ok(None) };
    Ok(Some(serde_json::from_slice(&plain)?))
}

pub fn write_before(config: &Path, b: &Before) -> anyhow::Result<()> {
    crate::protect::write_file(&before_path(config), STORE_AS, &serde_json::to_vec(b)?).map(drop)
}

/// Mots de passe, clés et jetons gardés par les intégrations, avec le nom de chacune : pour vérifier
/// qu'aucun ne part dans un fichier publié.
pub fn stored_secrets(config: &Path) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    if let Some((plain, _)) = crate::protect::read_file(&store_path(config), STORE_AS)? {
        out = secrets_of(&serde_json::from_slice(&plain)?);
    }
    if let Some(b) = read_before(config)? {
        out.extend(secrets_of(&b.store).into_iter().filter(|s| !out.contains(s)).collect::<Vec<_>>());
    }
    Ok(out)
}

/// Intégrations enregistrées et actives, d'après leurs données.
pub(crate) fn domains_in(store: &BTreeMap<String, String>) -> Vec<String> {
    let v: Value = store.get("core.config_entries").and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
    let on = v["data"]["entries"].as_array().into_iter().flatten().filter(|e| e["disabled_by"].is_null() && e["source"] != "ignore");
    on.filter_map(|e| e["domain"].as_str().map(str::to_string)).collect::<std::collections::BTreeSet<_>>().into_iter().collect()
}

fn secrets_of(store: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (file, text) in store {
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            secrets_in(&v["data"], file, &mut out);
        }
    }
    out
}

/// Mots de passe, clés et jetons rangés dans `v`, d'après le nom de leur champ ; `name` : à qui ils
/// sont, sauf si un titre plus précis les entoure.
pub(crate) fn secrets_in(v: &Value, name: &str, out: &mut Vec<(String, String)>) {
    fn walk(v: &Value, secret: bool, name: &str, out: &mut Vec<(String, String)>) {
        const WORDS: [&str; 8] = ["password", "passwd", "secret", "token", "api_key", "apikey", "credential", "psk"];
        match v {
            Value::Object(o) => {
                let name = o.get("title").and_then(Value::as_str).unwrap_or(name);
                for (k, v) in o {
                    let k = k.to_lowercase();
                    walk(v, secret || k == "key" || k == "pin" || WORDS.iter().any(|w| k.contains(w)), name, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, secret, name, out)),
            Value::String(s) if secret && !s.is_empty() => out.push((s.clone(), name.to_string())),
            _ => {}
        }
    }
    walk(v, false, name, out);
}

/// Dossier de travail des intégrations : quelques-unes y écrivent leurs propres fichiers.
pub fn work_dir(config: &Path) -> PathBuf {
    config.with_file_name("integrations")
}

// ---- Appareils ---------------------------------------------------------------------------------

/// Un choix : sa valeur et son nom.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaOption {
    pub v: Value,
    pub l: String,
}

/// Une commande d'une entité, prête à afficher.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaControl {
    pub key: String,
    /// switch | range | choice | button | color | text | code | date | time | datetime
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<HaOption>,
    /// Peut allumer l'appareil.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub power: bool,
    /// Valeur à ne pas montrer (mot de passe).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// Question à poser avant de l'envoyer (déverrouiller, sirène…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    /// white (température de blanc) | box (nombre à saisir)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

impl HaControl {
    pub fn on(&self) -> bool {
        self.value == Value::Bool(true)
    }

    pub fn number(&self) -> Option<f64> {
        self.value.as_f64()
    }

    /// Nom de l'option choisie.
    pub fn option_label(&self, v: &Value) -> Option<&str> {
        self.options.iter().find(|o| same(&o.v, v)).map(|o| o.l.as_str())
    }

    /// Cette valeur éteint-elle l'appareil ?
    pub fn turns_off(&self, v: &Value) -> bool {
        (self.key == "on" && *v == Value::Bool(false)) || (self.key == "mode" && v.as_str() == Some("off"))
    }

    /// Cette valeur peut-elle l'allumer ?
    pub fn turns_on(&self, v: &Value) -> bool {
        self.power && !self.turns_off(v)
    }

    /// La commande, pour le journal ; un code ou un mot de passe n'y figure jamais.
    pub fn describe(&self, v: &Value) -> String {
        match self.kind.as_str() {
            "switch" if self.key == "on" => if *v == Value::Bool(true) { "Allumé" } else { "Éteint" }.into(),
            "switch" => format!("{} : {}", self.label, if *v == Value::Bool(true) { "oui" } else { "non" }),
            "button" => self.label.clone(),
            "code" => format!("{} (code saisi)", self.label),
            "choice" => format!("{} : {}", self.label, self.option_label(v).map(str::to_string).unwrap_or_else(|| shown(v))),
            "color" => format!("{} changée", self.label),
            _ if self.secret => format!("{} changé", self.label),
            _ => {
                let unit = self.unit.as_deref().map(|u| format!(" {u}")).unwrap_or_default();
                let text = v.as_f64().map(|n| crate::kinds::fr(n, usize::from(n.fract() != 0.0))).unwrap_or_else(|| shown(v));
                format!("{} : {text}{unit}", self.label)
            }
        }
    }
}

/// Même valeur, qu'elle soit venue en texte ou en nombre.
pub fn same(a: &Value, b: &Value) -> bool {
    a == b || shown(a) == shown(b)
}

/// Valeur en texte, sans guillemets.
pub fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaInfo {
    pub label: String,
    pub text: String,
}

/// Une fonction de l'appareil (une « entité »).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaEntity {
    pub id: String,
    /// Type Home Assistant : light, switch, sensor…
    pub kind: String,
    pub name: String,
    /// Elle représente l'appareil entier (pas de nom à elle).
    #[serde(default)]
    pub whole: bool,
    /// "" (usage courant), "config" (réglage) ou "diagnostic".
    #[serde(default)]
    pub cat: String,
    #[serde(default)]
    pub class: String,
    /// Masquée par défaut par l'intégration.
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub controls: Vec<HaControl>,
    #[serde(default)]
    pub info: Vec<HaInfo>,
}

impl HaEntity {
    pub fn control(&self, key: &str) -> Option<&HaControl> {
        self.controls.iter().find(|c| c.key == key)
    }
}

/// Un appareil venu d'une intégration.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaDevice {
    pub id: String,
    /// Intégration ajoutée à laquelle il appartient.
    pub entry: String,
    pub domain: String,
    pub integration: String,
    pub name: String,
    #[serde(default)]
    pub maker: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub area: String,
    #[serde(default)]
    pub online: bool,
    /// Entité qui le représente sur sa tuile.
    #[serde(default)]
    pub main: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub on: Option<bool>,
    /// Niveau de remplissage de la tuile (0 à 1).
    #[serde(default)]
    pub level: Option<f64>,
    #[serde(default)]
    pub entities: Vec<HaEntity>,
    // ---- Réglages HomeSmart (`HaPrefs`), ajoutés par le serveur.
    #[serde(default)]
    pub room: Option<String>,
    #[serde(default)]
    pub confirm_on: bool,
    #[serde(default)]
    pub confirm_off: bool,
    #[serde(default)]
    pub hidden: bool,
}

/// Intégrations qui pilotent des appareils que HomeSmart gère déjà lui-même : elles passeraient à
/// côté de leurs protections.
const SAME_DEVICES: [&str; 4] = ["tuya", "localtuya", "tuya_local", "smartlife"];

impl HaDevice {
    pub fn main_entity(&self) -> Option<&HaEntity> {
        let id = self.main.as_deref()?;
        self.entities.iter().find(|e| e.id == id)
    }

    /// Sa tuile est-elle éclairée ? Une enceinte sans marche/arrêt l'est pendant la lecture.
    pub fn lit(&self) -> bool {
        self.on.unwrap_or_else(|| self.main_entity().is_some_and(|e| matches!(e.state.as_str(), "playing" | "buffering")))
    }

    /// Commande marche/arrêt de la tuile.
    pub fn switch(&self) -> Option<&HaControl> {
        self.main_entity()?.control("on")
    }

    /// Commande qui l'allume (ou l'ouvre, le lance) ou l'éteint : pour la tuile et les programmes.
    pub fn power_control(&self, on: bool) -> Option<(&HaEntity, &HaControl, Value)> {
        let e = self.main_entity()?;
        if let Some(c) = e.control("on") {
            return Some((e, c, Value::Bool(on)));
        }
        let keys: &[&str] = if on { &["open", "start", "activate"] } else { &["close", "dock", "stop"] };
        match e.kind.as_str() {
            // Chauffage : le premier mode qui chauffe, ou l'arrêt.
            "climate" | "water_heater" => {
                let c = e.control("mode")?;
                let wanted: &[&str] = if on { &["heat", "auto", "heat_cool", "cool", "eco"] } else { &["off"] };
                let v = wanted.iter().find_map(|w| c.options.iter().find(|o| o.v == *w))?.v.clone();
                Some((e, c, v))
            }
            "cover" | "valve" | "vacuum" | "lawn_mower" | "scene" => keys.iter().find_map(|k| e.control(k)).map(|c| (e, c, Value::Null)),
            _ => None,
        }
    }

    /// Applique les réglages HomeSmart. Par défaut, un chauffage demande confirmation avant de
    /// s'allumer, et une intégration qui double Smart Life avant tout marche/arrêt.
    pub fn with_prefs(mut self, p: Option<&HaPrefs>) -> Self {
        let twin = SAME_DEVICES.contains(&self.domain.as_str());
        let heats = matches!(self.kind.as_str(), "climate" | "water_heater");
        let p = p.cloned().unwrap_or_default();
        if let Some(n) = p.name {
            self.name = n;
        }
        self.room = p.room.or_else(|| Some(self.area.clone()).filter(|a| !a.is_empty()));
        self.confirm_on = p.confirm_on.unwrap_or(heats || twin);
        self.confirm_off = p.confirm_off.unwrap_or(twin);
        self.hidden = p.hidden.unwrap_or(false);
        self
    }

    /// Question à poser avant cette commande, ou `None` si elle peut partir. Le serveur refuse une
    /// commande qui en demande une tant que le client ne dit pas l'avoir posée.
    pub fn question(&self, entity: &HaEntity, control: &HaControl, value: &Value) -> Option<String> {
        let off = control.turns_off(value);
        // « Faire sonner la sirène ? » ne concerne pas son arrêt.
        if let Some(q) = control.confirm.as_ref().filter(|_| !off) {
            return Some(q.clone());
        }
        let part = if entity.whole || self.main.as_deref() == Some(&entity.id) { String::new() } else { format!(" ({})", entity.name) };
        if self.confirm_off && off {
            return Some(format!("Éteindre « {}{part} » ?", self.name));
        }
        // Un bouton de l'appareil (« Redémarrer ») coupe peut-être ce qu'il alimente.
        if self.confirm_off && entity.kind == "button" {
            return Some(format!("Lancer « {} » sur « {} » ?", entity.name, self.name));
        }
        let lit = match entity.control("on") {
            Some(c) => c.on(),
            None => self.main.as_deref() == Some(&entity.id) && self.on == Some(true),
        };
        if self.confirm_on && control.turns_on(value) && !lit {
            return Some(format!("Allumer « {}{part} » ?", self.name));
        }
        None
    }

    /// La commande en clair, pour le journal.
    pub fn action_text(&self, entity: &HaEntity, control: &HaControl, value: &Value) -> String {
        let what = control.describe(value);
        if entity.whole || self.main.as_deref() == Some(&entity.id) && control.key != "value" {
            return what;
        }
        // Réglages, choix et boutons : leur nom suffit, « Valeur » ou « Choix » n'apprennent rien.
        match control.key.as_str() {
            "value" => format!("{}{}", entity.name, what.strip_prefix(control.label.as_str()).unwrap_or(&what)),
            "press" | "activate" => entity.name.clone(),
            _ => format!("{} : {}", entity.name, lower_first(&what)),
        }
    }

    /// Ce qui vient de changer sans HomeSmart (bouton, télécommande, autre application).
    pub fn changed_text(&self, on: bool) -> &'static str {
        match (self.kind.as_str(), on) {
            ("cover" | "valve", true) => "Ouvert hors de HomeSmart",
            ("cover" | "valve", false) => "Fermé hors de HomeSmart",
            ("lock", true) => "Déverrouillé hors de HomeSmart",
            ("lock", false) => "Verrouillé hors de HomeSmart",
            ("vacuum" | "lawn_mower", true) => "Lancé hors de HomeSmart",
            ("vacuum" | "lawn_mower", false) => "Arrêté hors de HomeSmart",
            (_, true) => "Allumé hors de HomeSmart",
            (_, false) => "Éteint hors de HomeSmart",
        }
    }

    /// Un marche/arrêt a-t-il un sens pour lui (programmes, tuile) ?
    pub fn can_power(&self) -> bool {
        self.power_control(true).is_some() || self.power_control(false).is_some()
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_lowercase().chain(c).collect()).unwrap_or_default()
}

// ---- Module et intégrations ----------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HaState {
    /// Module pas installé.
    #[default]
    Absent,
    Installing,
    Starting,
    Ready,
    Failed,
}

/// Une intégration ajoutée.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaEntry {
    pub id: String,
    pub domain: String,
    pub title: String,
    pub integration: String,
    #[serde(default)]
    pub state: String,
    /// Pourquoi elle ne marche pas ; vide si tout va bien.
    #[serde(default)]
    pub problem: String,
    #[serde(default)]
    pub disabled: bool,
    /// Elle a ses propres réglages.
    #[serde(default)]
    pub options: bool,
    /// Son adresse ou son compte peut être changé.
    #[serde(default)]
    pub reconfigure: bool,
    /// Éléments qu'on peut lui ajouter.
    #[serde(default)]
    pub adds: Vec<HaOption>,
    /// Elle demande à être reconnectée (mot de passe changé…).
    #[serde(default)]
    pub reauth: Option<String>,
}

/// Un appareil vu sur le réseau, à ajouter.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaFound {
    pub key: String,
    pub domain: String,
    pub name: String,
    #[serde(default)]
    pub host: String,
    pub integration: String,
}

/// Une intégration du catalogue.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaIntegration {
    pub domain: String,
    pub name: String,
    #[serde(default)]
    pub brand: String,
    /// Locale, par Internet, ou non précisé.
    #[serde(default)]
    pub local: Option<bool>,
    /// Connexion par la page web du fabricant : pas prise en charge.
    #[serde(default)]
    pub browser: bool,
    /// HomeSmart sait déjà le faire (sous ce nom).
    #[serde(default)]
    pub native: Option<String>,
    /// Matériel radio nécessaire : bluetooth, zigbee, zwave, usb, thread.
    #[serde(default)]
    pub radio: Option<String>,
}

/// L'état du module, pour les clients.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaView {
    pub state: HaState,
    /// Étape de l'installation.
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub entries: Vec<HaEntry>,
    #[serde(default)]
    pub found: Vec<HaFound>,
    #[serde(default)]
    pub update: HaUpdate,
}

/// Mise à jour du module.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct HaUpdate {
    /// Version plus récente, qu'on peut installer.
    pub version: Option<String>,
    /// Sa page de nouveautés.
    pub page: Option<String>,
    /// Déjà essayée ici, puis annulée.
    pub refused: bool,
    /// Plus récente encore, mais elle demande un HomeSmart plus récent.
    pub later: Option<String>,
    /// Mise à jour ou retour en cours : l'étape.
    pub step: Option<String>,
    /// Pourquoi la dernière n'a pas abouti.
    pub error: Option<String>,
    /// Tes intégrations qui ne marcheraient plus avec elle.
    pub broken: Vec<HaBroken>,
    /// Version d'avant, à laquelle on peut revenir, et l'heure de ses données (RFC 3339).
    pub previous: Option<String>,
    pub since: Option<String>,
    /// Dernière vérification (RFC 3339).
    pub checked: Option<String>,
}

/// Une intégration que la nouvelle version ne fait plus marcher.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaBroken {
    pub name: String,
    pub why: String,
}

/// Date et heure lisibles d'un instant RFC 3339, telles que notées sur le serveur.
pub fn when(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at).map(|t| t.format("%d/%m/%Y à %H:%M").to_string()).unwrap_or_else(|_| at.to_string())
}

/// Nouveautés de cette version.
pub fn page_of(version: &str) -> String {
    format!("https://github.com/home-assistant/core/releases/tag/{version}")
}

// ---- Formulaires ---------------------------------------------------------------------------------

/// Champ d'un formulaire d'intégration.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaField {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub required: bool,
    /// text | number | bool | choice | multi | list | date | time | datetime | duration | rgb |
    /// location | json | qr | constant | section | unsupported
    pub kind: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub options: Vec<HaOption>,
    /// Une valeur hors de la liste est permise.
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub whole: bool,
    #[serde(default)]
    pub slider: bool,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub long: bool,
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub fields: Vec<HaField>,
}

/// Étape d'un formulaire d'intégration.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaForm {
    pub flow: String,
    pub domain: String,
    pub integration: String,
    /// form | menu | progress | external | done | abort
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub fields: Vec<HaField>,
    /// Choix d'un menu.
    #[serde(default)]
    pub options: Vec<HaOption>,
    /// Erreur de chaque champ ; « base » pour l'ensemble.
    #[serde(default)]
    pub errors: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub entry: Option<String>,
    /// Nouvelle adresse refusée : un secret enregistré n'a pas été retapé (`errors` dit lequel).
    #[serde(default)]
    pub refused: bool,
}

impl HaForm {
    /// Le formulaire est-il fini (réussi ou non) ?
    pub fn over(&self) -> bool {
        matches!(self.kind.as_str(), "done" | "abort")
    }
}

/// Réponses proposées au départ : valeurs par défaut des champs.
pub fn initial_answers(fields: &[HaField]) -> Map<String, Value> {
    let mut m = Map::new();
    for f in fields {
        match f.kind.as_str() {
            "section" => {
                m.insert(f.key.clone(), Value::Object(initial_answers(&f.fields)));
            }
            "qr" | "unsupported" => {}
            _ if f.value.is_null() => {}
            _ => {
                m.insert(f.key.clone(), f.value.clone());
            }
        }
    }
    m
}

/// Premier champ obligatoire encore vide.
pub fn missing<'a>(fields: &'a [HaField], given: &Map<String, Value>) -> Option<&'a HaField> {
    fields.iter().find_map(|f| match f.kind.as_str() {
        "section" => missing(&f.fields, given.get(&f.key).and_then(Value::as_object).unwrap_or(&Map::new())),
        "qr" | "constant" | "bool" | "unsupported" => None,
        _ => {
            let empty = given.get(&f.key).is_none_or(|v| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()));
            (f.required && empty).then_some(f)
        }
    })
}

/// Ce qu'on demande d'ouvrir.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HaOpen {
    /// Ajouter une intégration du catalogue.
    Add { domain: String },
    /// Ajouter un appareil vu sur le réseau.
    Found { key: String },
    /// Les réglages propres à l'intégration.
    Options { entry: String },
    /// Changer son adresse ou son compte.
    Reconfigure { entry: String },
    /// La reconnecter.
    Reauth { entry: String },
    /// Lui ajouter un élément.
    Subentry {
        entry: String,
        #[serde(rename = "type")]
        what: String,
    },
}

/// Action propre à une intégration (un « service » de Home Assistant).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct HaAction {
    pub service: String,
    pub name: String,
    #[serde(default)]
    pub help: String,
    /// Elle s'adresse à un appareil.
    #[serde(default)]
    pub target: bool,
    #[serde(default)]
    pub fields: Vec<HaField>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn heater() -> HaDevice {
        let on: HaControl = serde_json::from_value(json!({ "key": "on", "type": "switch", "label": "Allumé", "value": false, "power": true })).unwrap();
        let target: HaControl = serde_json::from_value(json!({ "key": "target", "type": "range", "label": "Température voulue", "value": 19.5, "min": 7, "max": 30, "unit": "°C", "power": true })).unwrap();
        let e = HaEntity { id: "climate.radiateur".into(), kind: "climate".into(), name: "Chauffage".into(), controls: vec![on, target], ..Default::default() };
        HaDevice { id: "ha-1".into(), name: "Radiateur".into(), kind: "climate".into(), main: Some(e.id.clone()), on: Some(false), entities: vec![e], ..Default::default() }
    }

    #[test]
    fn a_heater_asks_before_turning_on_never_off() {
        let d = heater().with_prefs(None);
        let e = &d.entities[0];
        let (on, target) = (&e.controls[0], &e.controls[1]);
        assert!(d.question(e, on, &json!(true)).is_some());
        assert!(d.question(e, on, &json!(false)).is_none(), "éteindre est toujours permis");
        assert!(d.question(e, target, &json!(21)).is_some(), "régler une température peut l'allumer");
        let mut lit = e.clone();
        lit.controls[0].value = json!(true);
        assert!(d.question(&lit, target, &json!(21)).is_none(), "déjà allumé : régler ne demande rien");
        let free = heater().with_prefs(Some(&HaPrefs { confirm_on: Some(false), ..Default::default() }));
        assert!(free.question(e, on, &json!(true)).is_none());
        // Une autre sortie du même appareil : la première allumée ne dispense pas de demander.
        let other = HaEntity { id: "switch.sortie_2".into(), name: "Sortie 2".into(), kind: "switch".into(), controls: vec![on.clone()], ..Default::default() };
        let d = HaDevice { on: Some(true), ..d.clone() };
        assert_eq!(d.question(&other, on, &json!(true)).as_deref(), Some("Allumer « Radiateur (Sortie 2) » ?"));
    }

    #[test]
    fn a_smart_life_twin_asks_both_ways() {
        let d = HaDevice { domain: "tuya".into(), kind: "plug".into(), on: Some(true), ..heater() }.with_prefs(None);
        assert!(d.confirm_on && d.confirm_off);
        assert_eq!(d.question(&d.entities[0], &d.entities[0].controls[0], &json!(false)).as_deref(), Some("Éteindre « Radiateur » ?"));
        let restart = HaEntity { kind: "button".into(), name: "Redémarrer".into(), ..Default::default() };
        assert!(d.question(&restart, &HaControl { key: "press".into(), kind: "button".into(), ..Default::default() }, &Value::Null).is_some());
    }

    #[test]
    fn a_dangerous_control_carries_its_own_question() {
        let d = heater().with_prefs(Some(&HaPrefs { confirm_on: Some(false), ..Default::default() }));
        let unlock = HaControl { key: "unlock".into(), kind: "button".into(), confirm: Some("Déverrouiller la porte ?".into()), ..Default::default() };
        let e = &d.entities[0];
        assert_eq!(d.question(e, &unlock, &Value::Null).as_deref(), Some("Déverrouiller la porte ?"));
        let siren = HaControl { key: "on".into(), kind: "switch".into(), confirm: Some("Faire sonner la sirène ?".into()), ..Default::default() };
        assert!(d.question(e, &siren, &json!(true)).is_some() && d.question(e, &siren, &json!(false)).is_none());
    }

    #[test]
    fn the_journal_never_shows_a_code_or_a_password() {
        let code = HaControl { key: "unlock".into(), kind: "code".into(), label: "Déverrouiller".into(), ..Default::default() };
        assert_eq!(code.describe(&json!("4821")), "Déverrouiller (code saisi)");
        let pass = HaControl { key: "value".into(), kind: "text".into(), label: "Texte".into(), secret: true, ..Default::default() };
        assert!(!pass.describe(&json!("hunter2")).contains("hunter2"));
        let d = heater();
        assert_eq!(d.action_text(&d.entities[0], &d.entities[0].controls[1], &json!(20.5)), "Température voulue : 20,5 °C");
        let speed = HaEntity { id: "number.vitesse".into(), name: "Vitesse de l'effet".into(), ..Default::default() };
        let value = HaControl { key: "value".into(), kind: "range".into(), label: "Valeur".into(), ..Default::default() };
        assert_eq!(d.action_text(&speed, &value, &json!(40)), "Vitesse de l'effet : 40");
    }

    #[test]
    fn prefs_keep_what_is_not_given() {
        let mut p = HaPrefs { name: Some("Salon".into()), confirm_on: Some(true), ..Default::default() };
        p.apply(&HaPrefs { room: Some(" Cuisine ".into()), ..Default::default() });
        assert_eq!((p.name.as_deref(), p.room.as_deref(), p.confirm_on), (Some("Salon"), Some("Cuisine"), Some(true)));
        p.apply(&HaPrefs { name: Some("  ".into()), ..Default::default() });
        assert_eq!(p.name, None, "nom vide : retour au nom d'origine");
    }

    #[test]
    fn forms_know_what_is_missing() {
        let f = |k: &str, kind: &str, req: bool| HaField { key: k.into(), label: k.into(), kind: kind.into(), required: req, ..Default::default() };
        let fields = vec![f("host", "text", true), f("ssl", "bool", true), HaField { fields: vec![f("token", "text", true)], ..f("plus", "section", true) }];
        let mut m = initial_answers(&fields);
        assert_eq!(missing(&fields, &m).unwrap().key, "host");
        m.insert("host".into(), json!("192.168.1.9"));
        assert_eq!(missing(&fields, &m).unwrap().key, "token");
        m.insert("plus".into(), json!({ "token": "x" }));
        assert!(missing(&fields, &m).is_none());
    }

    #[test]
    fn stored_secrets_are_found_wherever_they_are() {
        let entries = json!({ "version": 1, "data": { "entries": [
            { "title": "Télé", "domain": "bravia", "data": { "host": "192.168.1.9", "pin": "4821", "auth": { "access_token": "jeton-factice" } } },
            { "title": "Lampe", "data": { "host": "192.168.1.8", "password": "" } },
        ] } });
        let store = BTreeMap::from([("core.config_entries".to_string(), entries.to_string()), ("abimé".to_string(), "{".to_string())]);
        let mut found = secrets_of(&store);
        found.sort();
        assert_eq!(found, [("4821".to_string(), "Télé".to_string()), ("jeton-factice".to_string(), "Télé".to_string())]);
    }
}
