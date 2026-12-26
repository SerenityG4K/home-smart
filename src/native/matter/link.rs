//! Le vrai réseau : `matter-controller` parle aux appareils, chiffré de bout en bout. Ici, on ouvre
//! le réseau de la maison, on y ajoute un appareil avec son code, et on écoute chacun d'eux.

use super::device::{self, Field, Step};
use super::{Refused, Said, Vault};
use anyhow::{anyhow, bail, Result};
use matter_controller::{AttestationTrust, CommandPath, Error, EventPath, EventReport, FabricConfig, InvokeResult, MatterController, MatterTime, Node, ReadPath, StoreError, SubscriptionEvent, Value as Tlv};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Le numéro du réseau et celui de HomeSmart. Ils n'ont pas à être uniques : la clé du réseau l'est.
const FABRIC: u64 = 1;
const US: u64 = 1;
/// Un appareil doit donner de ses nouvelles au moins à ce rythme (secondes) : au-delà, il est perdu.
const SILENCE: u16 = 60;
const ANSWER: Duration = Duration::from_secs(12);
const RETRY: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(120);
/// « Operational Credentials » : les réseaux dont l'appareil fait partie.
const CREDENTIALS: u32 = 0x003E;

impl matter_controller::ControllerStore for Vault {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.network())
    }

    fn save(&self, snapshot: &[u8]) -> Result<(), StoreError> {
        self.keep_network(snapshot);
        Ok(())
    }
}

#[derive(Clone)]
pub struct Link {
    c: MatterController,
}

impl Link {
    /// Ouvre le réseau de la maison ; il est créé la première fois.
    pub async fn open(vault: Arc<Vault>, trust: AttestationTrust) -> Result<Self> {
        let c = MatterController::builder(vault).attestation_trust(trust).response_deadline(ANSWER).build().await.map_err(explain)?;
        if c.fabrics().await.map_err(explain)?.is_empty() {
            // Une heure de marge pour les appareils dont l'horloge retarde.
            let from = MatterTime::from_unix_secs(super::now().saturating_sub(3_600));
            c.create_fabric(FabricConfig::new(FABRIC, 1, US, (from, MatterTime::NO_EXPIRY))).await.map_err(explain)?;
        }
        Ok(Link { c })
    }

    pub async fn nodes(&self) -> Result<Vec<u64>> {
        Ok(self.c.nodes().await.map_err(explain)?.into_iter().map(|n| n.node_id).collect())
    }

    /// Ajoute l'appareil dont c'est le code ; rend son numéro sur le réseau.
    pub async fn add(&self, code: &str) -> Result<u64, Refused> {
        let info = self.c.commission(code, None).await.map_err(|e| {
            tracing::debug!("matter : ajout : {e}");
            match &e {
                Error::Driver(matter_commissioning::driver::DriverError::Discovery(_)) => Refused::Absent,
                _ if unknown_maker(&e.to_string().to_lowercase()) => Refused::Maker,
                _ => Refused::Other(explain(e)),
            }
        })?;
        // Le nom que verront les autres applications auxquelles l'appareil est lié.
        let _ = self.c.node(info.node_id).update_fabric_label("HomeSmart").await;
        Ok(info.node_id)
    }

    pub async fn perform(&self, node: u64, steps: Vec<Step>) -> Result<()> {
        let n = self.c.node(node);
        for s in steps {
            match s {
                Step::Invoke { ep, cluster, cmd, fields } => {
                    let fields = Tlv::Structure(fields.into_iter().map(|(t, f)| (matter_codec::Tag::Context(t), field(f))).collect());
                    let path = CommandPath { endpoint: ep, cluster, command: cmd };
                    // Une serrure n'obéit qu'à un ordre daté, pour qu'il ne puisse pas être rejoué.
                    let r = if cluster == device::LOCK { n.invoke_timed(path, fields, None).await } else { n.invoke(path, fields).await };
                    match r.map_err(explain)? {
                        InvokeResult::Status(s) => accepted(s)?,
                        InvokeResult::Data { fields, .. } => refused(&json(&fields))?,
                        _ => {}
                    }
                }
                Step::Write { ep, cluster, attr, value } => {
                    let path = matter_controller::AttributePath { endpoint: ep, cluster, attribute: attr };
                    for (_, s) in n.write(&[(path, field(value))]).await.map_err(explain)? {
                        accepted(s)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Fait sortir l'appareil de notre réseau, puis l'oublie ; il reste dans les autres. `force` :
    /// l'oublie même s'il ne répond pas.
    pub async fn remove(&self, node: u64, force: bool) -> Result<()> {
        let n = self.c.node(node);
        let mine = async {
            let all = n.read(&[ReadPath::concrete(0, CREDENTIALS, 5)]).await?;
            Ok::<_, Error>(all.into_iter().find_map(|(_, v)| json(&v).as_u64()))
        };
        match tokio::time::timeout(ANSWER, mine).await {
            Ok(Ok(Some(index))) => {
                let path = CommandPath { endpoint: 0, cluster: CREDENTIALS, command: 0x0A };
                // Il coupe la connexion en partant : l'absence de réponse n'est pas un refus.
                let _ = tokio::time::timeout(ANSWER, n.invoke(path, Tlv::Structure(vec![(matter_codec::Tag::Context(0), Tlv::Uint(index))]))).await;
            }
            _ if force => {}
            _ => bail!("l'appareil ne répond pas"),
        }
        self.c.forget_node(node).await.map_err(explain)?;
        Ok(())
    }

    /// Relit tout l'appareil.
    pub async fn reread(&self, node: u64, said: &mpsc::UnboundedSender<(u64, Said)>) {
        reread(&self.c.node(node), &|s| said.send((node, s)).is_ok()).await;
    }

    /// Écoute un appareil, et le retrouve quand il revient. S'arrête avec la tâche.
    pub async fn listen(self, node: u64, said: mpsc::UnboundedSender<(u64, Said)>) {
        let n = self.c.node(node);
        let tell = |s: Said| said.send((node, s)).is_ok();
        let mut wait = RETRY;
        loop {
            let mut presses = EventPath::default();
            // Un appui n'attend pas le prochain rapport.
            (presses.cluster, presses.is_urgent) = (Some(device::SWITCH), Some(true));
            let mut sub = match n.subscribe(&[ReadPath::all()], &[presses], 0, SILENCE).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::debug!("matter : écoute de {node} : {e}");
                    if matches!(e, Error::ControllerStopped) || !tell(Said::Online(false)) {
                        return;
                    }
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(RETRY_MAX);
                    continue;
                }
            };
            wait = RETRY;
            while let Some(e) = sub.next().await {
                let ok = match e {
                    SubscriptionEvent::Report(r) => tell(value(r.path, &r.value)),
                    SubscriptionEvent::Event(EventReport::Data(e)) => match (e.path.endpoint, e.path.cluster, e.path.event) {
                        (Some(ep), Some(cluster), Some(event)) => tell(Said::Event { ep, cluster, event, number: e.event_number, value: json(&e.value) }),
                        _ => true,
                    },
                    SubscriptionEvent::Established { .. } => tell(Said::Online(true)),
                    SubscriptionEvent::Resubscribing { .. } => tell(Said::Online(false)),
                    // Trop de nouvelles d'un coup (un grand pont) : tout relire.
                    SubscriptionEvent::Lagged { .. } => reread(&n, &tell).await,
                    _ => true,
                };
                if !ok {
                    return;
                }
            }
        }
    }
}

async fn reread(n: &Node, tell: &impl Fn(Said) -> bool) -> bool {
    match n.read(&[ReadPath::all()]).await {
        Ok(all) => all.into_iter().all(|(p, v)| tell(value(p, &v))),
        Err(e) => {
            tracing::debug!("matter : relecture : {e}");
            true
        }
    }
}

fn value(p: matter_controller::AttributePath, v: &Tlv) -> Said {
    Said::Value { ep: p.endpoint, cluster: p.cluster, attr: p.attribute, value: json(v) }
}

fn field(f: Field) -> Tlv {
    match f {
        Field::Uint(n) => Tlv::Uint(n),
        Field::Int(n) => Tlv::Int(n),
        Field::Null => Tlv::Null,
    }
}

/// Une valeur du protocole en JSON ; les champs d'une structure portent leur numéro.
fn json(v: &Tlv) -> Value {
    let named = |all: &[(matter_codec::Tag, Tlv)]| {
        Value::Object(all.iter().filter_map(|(t, v)| if let matter_codec::Tag::Context(n) = t { Some((n.to_string(), json(v))) } else { None }).collect())
    };
    match v {
        Tlv::Bool(b) => json!(b),
        Tlv::Uint(n) => json!(n),
        Tlv::Int(n) => json!(n),
        Tlv::Float(f) => json!(f),
        Tlv::Double(f) => json!(f),
        Tlv::Utf8(s) => json!(s),
        Tlv::Bytes(b) => json!(hex::encode(b)),
        Tlv::Structure(all) | Tlv::List(all) => named(all),
        Tlv::Array(all) => all.iter().map(json).collect(),
        _ => Value::Null,
    }
}

/// Réponse d'un appareil à un changement de mode ou d'état : 0 est un accord.
fn refused(v: &Value) -> Result<()> {
    let status = v.get("0").map(|s| s.get("0").unwrap_or(s)).and_then(Value::as_u64).unwrap_or(0);
    let said = v.get("1").and_then(Value::as_str).filter(|t| !t.is_empty());
    match (status, said) {
        (0, _) => Ok(()),
        (_, Some(t)) => Err(anyhow!("l'appareil refuse : {t}")),
        _ => Err(anyhow!("l'appareil refuse dans son état actuel")),
    }
}

fn accepted(s: matter_controller::ImStatus) -> Result<()> {
    if s == matter_controller::ImStatus::Success {
        return Ok(());
    }
    Err(anyhow!("l'appareil refuse ({s:?})"))
}

/// Ce que veut dire une erreur, pour la personne qui l'a sous les yeux.
pub fn explain(e: Error) -> anyhow::Error {
    use matter_commissioning::driver::DriverError as D;
    let raw = e.to_string();
    let low = raw.to_lowercase();
    match e {
        Error::SetupCode(_) => anyhow!("ce code n'est pas un code Matter : vérifie ses chiffres"),
        Error::Driver(D::SessionEstablishmentFailed { .. }) => anyhow!("l'appareil refuse ce code"),
        Error::Driver(D::Discovery(_)) => anyhow!("l'appareil est introuvable sur le réseau"),
        Error::ResponseTimeout { .. } | Error::Driver(D::Timeout { .. }) => anyhow!("l'appareil ne répond pas"),
        Error::Driver(D::Io(_)) => anyhow!("l'appareil ne répond pas à l'adresse qu'il annonce : redémarre-le, puis réessaie"),
        _ if unknown_maker(&low) => anyhow!("son fabricant n'est pas dans le registre Matter : c'est un appareil d'essai, ou une copie"),
        _ if low.contains("not found") || low.contains("timeout") || low.contains("timed out") || low.contains("resolve") => anyhow!("l'appareil ne répond pas"),
        _ => anyhow!("échec Matter : {raw}"),
    }
}

/// L'appareil n'a pas prouvé qu'il est authentique, d'après le message (en minuscules).
pub fn unknown_maker(text: &str) -> bool {
    ["attestation", "trust store", "certificat"].iter().any(|w| text.contains(w))
}
