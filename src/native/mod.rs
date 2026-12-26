//! Protocoles de la maison parlés directement par HomeSmart, sans autre logiciel : Zigbee, Z-Wave,
//! Matter et MQTT (Tuya et TP-Link ont leurs propres modules, plus anciens).
//!
//! Chaque protocole est un pilote : une tâche qui reçoit des demandes (`Request`) et rend des
//! nouvelles (`News`). Il ne connaît ni le hub ni l'écran. Il décrit ses appareils avec le modèle
//! commun de `crate::ha` (`HaDevice`) : tuile, page de contrôle, téléphone, protections et journal
//! sont donc les mêmes pour tous.
//!
//! Ce qu'un protocole doit retenir (appareils connus, clés du réseau, mot de passe) va dans un
//! fichier à lui, chiffré, à côté de la configuration.

use crate::ha::{HaDevice, HaInfo, HaPrefs, HaState};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::sync::{mpsc, oneshot};

pub mod entity;
pub mod matter;
pub mod mqtt;
pub mod port;
pub mod zigbee;
pub mod zwave;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Zigbee,
    Zwave,
    Matter,
    Mqtt,
}

/// Le code de l'appareil Matter à ajouter dans la démo : celui des exemples publics du standard.
pub const DEMO_CODE: &str = "34970112332";

impl Protocol {
    pub const ALL: [Protocol; 4] = [Protocol::Zigbee, Protocol::Zwave, Protocol::Matter, Protocol::Mqtt];

    pub fn name(self) -> &'static str {
        match self {
            Protocol::Zigbee => "Zigbee",
            Protocol::Zwave => "Z-Wave",
            Protocol::Matter => "Matter",
            Protocol::Mqtt => "MQTT",
        }
    }

    /// Son nom dans les fichiers et les messages.
    pub fn id(self) -> &'static str {
        match self {
            Protocol::Zigbee => "zigbee",
            Protocol::Zwave => "zwave",
            Protocol::Matter => "matter",
            Protocol::Mqtt => "mqtt",
        }
    }

    /// Début des identifiants de ses appareils.
    pub fn prefix(self) -> &'static str {
        match self {
            Protocol::Zigbee => "zb-",
            Protocol::Zwave => "zw-",
            Protocol::Matter => "mt-",
            Protocol::Mqtt => "mq-",
        }
    }

    /// Le protocole de cet appareil.
    pub fn of(id: &str) -> Option<Protocol> {
        Protocol::ALL.into_iter().find(|p| id.starts_with(p.prefix()))
    }

    /// Demande une clé radio (ou un pont réseau) branchée au serveur.
    pub fn needs_stick(self) -> bool {
        matches!(self, Protocol::Zigbee | Protocol::Zwave)
    }

    /// Un appareil n'en part que si on appuie sur son bouton ; c'est aussi vrai d'un appareil resté
    /// lié à un autre réseau, qu'il faut libérer avant de l'ajouter.
    pub fn leaves_by_hand(self) -> bool {
        matches!(self, Protocol::Zwave)
    }

    /// Un appareil s'ajoute avec un code qu'il donne, un à la fois.
    pub fn needs_code(self) -> bool {
        matches!(self, Protocol::Matter)
    }

    /// Le pont Matter par lequel passe cet appareil : ils ne se retirent qu'ensemble.
    pub fn bridge_of(id: &str) -> Option<&str> {
        let rest = id.strip_prefix(Protocol::Matter.prefix())?;
        Some(&id[..id.len() - rest.len() + rest.find('-')?])
    }
}

// ---- Configuration ---------------------------------------------------------------------------

/// Protocoles activés, et réglages HomeSmart de leurs appareils.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct NativeConfig {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<Protocol, Setup>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub devices: BTreeMap<String, HaPrefs>,
}

impl NativeConfig {
    pub fn is_empty(&self) -> bool {
        self.links.is_empty() && self.devices.is_empty()
    }
}

/// Comment joindre un protocole. Les secrets n'y sont pas : ils vont dans son fichier chiffré.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Setup {
    /// Port série (`COM3`, `/dev/ttyUSB0`) ou adresse réseau (`tcp://192.168.1.20:6638`). MQTT :
    /// l'adresse du serveur de la maison ; vide, HomeSmart est lui-même ce serveur.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub port: String,
    /// Utilisateur du serveur MQTT de la maison.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// Son mot de passe, seulement le temps de le donner : jamais dans la configuration.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub secret: String,
    /// Démo et essais : matériel simulé.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sim: bool,
}

/// Données d'un protocole, chiffrées, à côté de la configuration.
pub fn store_path(config: &Path, p: Protocol) -> PathBuf {
    config.with_extension(format!("{}.json", p.id()))
}

/// Mots de passe et clés gardés par les protocoles, avec le nom de chacun : pour vérifier qu'aucun
/// ne part dans un fichier publié.
pub fn stored_secrets(config: &Path) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for p in Protocol::ALL {
        let Some((plain, _)) = crate::protect::read_file(&store_path(config, p), p.id())? else { continue };
        crate::ha::secrets_in(&serde_json::from_slice::<Value>(&plain)?, p.name(), &mut out);
    }
    Ok(out)
}

/// Les réseaux de la démo : matériel simulé, appareils déjà nommés et rangés.
pub fn demo_config() -> NativeConfig {
    let named = |id: &str, name: &str, room: &str| (id.to_string(), HaPrefs { name: Some(name.into()), room: Some(room.into()), ..Default::default() });
    NativeConfig {
        links: Protocol::ALL.into_iter().map(|p| (p, Setup { sim: true, ..Default::default() })).collect(),
        devices: BTreeMap::from([
            named("zb-00a4c13800001a01", "Lampe de lecture", "Salon"),
            named("zb-00a4c13800001a02", "Température de la chambre", "Chambre"),
            named("zb-00a4c13800001a03", "Porte d'entrée", "Entrée"),
            named("zb-00a4c13800001a04", "Volet du bureau", "Bureau"),
            named("zb-00a4c13800001a05", "Radiateur du bureau", "Bureau"),
            named("zb-00a4c13800001a06", "Bouton de l'entrée", "Entrée"),
            named("zw-c0ffee01-2", "Prise du lave-linge", "Cuisine"),
            named("zw-c0ffee01-3", "Volet de la chambre", "Chambre"),
            named("zw-c0ffee01-4", "Chauffage de la cuisine", "Cuisine"),
            named("zw-c0ffee01-5", "Serrure de l'entrée", "Entrée"),
            named("mt-51a70001", "Plafonnier", "Chambre"),
            named("mt-51a70002", "Robot de l'étage", "Chambre"),
            named("mt-51a70003", "Pont du salon", "Salon"),
            named("mt-51a70003-2", "Air du salon", "Salon"),
            named("mt-51a70003-3", "Prise de la télé", "Salon"),
            named("mt-51a70003-4", "Bouton du canapé", "Salon"),
            named("mq-a0b1c2000001", "Ruban de l'étagère", "Salon"),
            named("mq-a0b1c2000002", "Station météo", "Jardin"),
            named("mq-a0b1c2000003", "Porte du garage", "Garage"),
            named("mq-dc4f22000002", "Prise du congélateur", "Garage"),
        ]),
    }
}

// ---- État, pour les clients ------------------------------------------------------------------

/// Un appareil en cours d'ajout.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PairFound {
    /// Vide tant que l'appareil n'est pas prêt.
    #[serde(default)]
    pub device: String,
    pub name: String,
    pub step: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub failed: bool,
}

/// Le protocole attend une réponse (code écrit sur l'appareil…).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PairQuestion {
    pub text: String,
    /// text | yes
    pub kind: String,
    #[serde(default)]
    pub hint: String,
}

/// Ajout d'appareils en cours.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Pairing {
    /// Secondes restantes ; 0 : terminé.
    pub left: u32,
    #[serde(default)]
    pub found: Vec<PairFound>,
    #[serde(default)]
    pub ask: Option<PairQuestion>,
    /// Retrait d'un appareil plutôt qu'ajout (Z-Wave).
    #[serde(default)]
    pub removing: bool,
}

/// L'état d'un protocole.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NativeView {
    pub protocol: Protocol,
    pub state: HaState,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub port: String,
    /// Utilisateur du serveur MQTT de la maison.
    #[serde(default)]
    pub user: String,
    /// Le réseau : clé, canal, version…
    #[serde(default)]
    pub info: Vec<HaInfo>,
    #[serde(default)]
    pub pairing: Option<Pairing>,
    #[serde(default)]
    pub devices: usize,
    /// Régions radio que la clé sait prendre ; vide : rien à choisir. L'actuelle est dans `info`.
    #[serde(default)]
    pub regions: Vec<String>,
}

/// Libellé de la région radio dans les informations d'un réseau.
pub const REGION: &str = "Région radio";

impl NativeView {
    pub fn absent(protocol: Protocol) -> Self {
        NativeView { protocol, state: HaState::Absent, error: None, port: String::new(), user: String::new(), info: Vec::new(), pairing: None, devices: 0, regions: Vec::new() }
    }

    /// La région radio actuelle.
    pub fn region(&self) -> Option<&str> {
        self.info.iter().find(|i| i.label == REGION).map(|i| i.text.as_str())
    }
}

/// De quoi connecter un appareil au serveur MQTT de HomeSmart.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct Access {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

// ---- Pilotes ---------------------------------------------------------------------------------

/// Ce que le hub demande à un pilote.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Set { device: String, entity: String, key: String, value: Value },
    Refresh { device: String },
    /// Oublie un appareil ; `force` : même s'il ne répond pas.
    Forget { device: String, force: bool },
    /// Ajoute des appareils pendant `secs` secondes ; 0 : arrête.
    Pair { secs: u32, code: String },
    /// Libère un appareil lié à un autre réseau (`Protocol::leaves_by_hand`).
    Free { secs: u32 },
    /// Réponse à une question de l'ajout.
    Answer { text: String },
    /// Change la région radio de la clé (`NativeView::regions`) ; elle redémarre.
    Region { region: String },
    /// Repart d'un réseau neuf : tous les appareils sont oubliés.
    /// Matter : chaque appareil qui répond oublie HomeSmart, avant qu'on retire le réseau.
    Reset,
}

pub struct Request {
    pub ask: Ask,
    pub reply: oneshot::Sender<Result<()>>,
}

/// Ce qu'un pilote apprend au hub.
#[derive(Debug)]
pub enum News {
    /// Le réseau marche.
    Ready(Vec<HaInfo>),
    Info(Vec<HaInfo>),
    Device(Box<HaDevice>),
    Gone(String),
    Pairing(Option<Pairing>),
    /// À garder, chiffré.
    Store(Vec<u8>),
    /// À noter au journal ; `device` vide : le protocole lui-même.
    Log { warning: bool, device: String, text: String },
}

/// Ce qu'il faut à un pilote pour démarrer.
pub struct Start {
    pub setup: Setup,
    /// Ce qu'il avait gardé.
    pub store: Option<Vec<u8>>,
    pub news: mpsc::UnboundedSender<News>,
    pub asks: mpsc::UnboundedReceiver<Request>,
}

/// Fait tourner un protocole jusqu'à la fermeture de ses demandes, ou une panne.
pub async fn run(p: Protocol, start: Start) -> Result<()> {
    match p {
        Protocol::Zigbee => zigbee::run(start).await,
        Protocol::Zwave => zwave::run(start).await,
        Protocol::Matter => matter::run(start).await,
        Protocol::Mqtt => mqtt::run(start).await,
    }
}

/// Petite aide des pilotes : un message d'état.
pub fn info(label: &str, text: impl Into<String>) -> HaInfo {
    HaInfo { label: label.into(), text: text.into() }
}

/// Envoie une demande à un pilote et attend sa réponse.
pub async fn ask(tx: &mpsc::UnboundedSender<Request>, ask: Ask, within: std::time::Duration) -> Result<()> {
    let (reply, rx) = oneshot::channel();
    tx.send(Request { ask, reply }).map_err(|_| anyhow!("ce réseau est arrêté"))?;
    match tokio::time::timeout(within, rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err(anyhow!("ce réseau s'est arrêté")),
        Err(_) => Err(anyhow!("pas de réponse à temps")),
    }
}
