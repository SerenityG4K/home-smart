//! Le protocole MQTT de bout en bout : un vrai serveur (celui de HomeSmart), des appareils simulés.

use super::broker::{From, USER};
use super::*;
use crate::native::{Request, Setup};
use serde_json::json;
use tokio::sync::oneshot;

const LAMP: &str = "mq-a0b1c2000001";
const PLUG: &str = "mq-dc4f22000002";
const GATE: &str = "mq-a0b1c2000003";
const VALVE: &str = "mq-a0b1c2000004";

struct Rig {
    asks: mpsc::UnboundedSender<Request>,
    news: mpsc::UnboundedReceiver<News>,
    devices: HashMap<String, HaDevice>,
    pairing: Option<Pairing>,
    infos: Vec<HaInfo>,
    log: Vec<String>,
    store: Option<Vec<u8>>,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Rig {
    fn new(setup: Setup, store: Option<Vec<u8>>) -> Self {
        let (asks, asked) = mpsc::unbounded_channel();
        let (tx, news) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(Start { setup, store, news: tx, asks: asked }));
        Rig { asks, news, devices: HashMap::new(), pairing: None, infos: Vec::new(), log: Vec::new(), store: None, task }
    }

    fn take(&mut self, n: News) {
        match n {
            News::Ready(i) | News::Info(i) => self.infos = i,
            News::Device(d) => drop(self.devices.insert(d.id.clone(), *d)),
            News::Gone(id) => drop(self.devices.remove(&id)),
            News::Pairing(p) => self.pairing = p,
            News::Store(b) => self.store = Some(b),
            News::Log { device, text, .. } => self.log.push(format!("{device} : {text}")),
        }
    }

    async fn until(&mut self, what: &str, ok: impl Fn(&Rig) -> bool) {
        let end = Instant::now() + Duration::from_secs(8);
        while !ok(self) {
            match tokio::time::timeout_at(end.into(), self.news.recv()).await {
                Ok(Some(n)) => self.take(n),
                Ok(None) => panic!("{what} : arrêté"),
                Err(_) => panic!("{what} : délai dépassé ; {:#?} ; {:?}", self.devices.values().map(|d| (&d.id, &d.name, d.online, &d.summary)).collect::<Vec<_>>(), self.log),
            }
        }
    }

    async fn ask(&mut self, ask: Ask) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.asks.send(Request { ask, reply }).map_err(|_| anyhow!("arrêté"))?;
        rx.await?
    }

    async fn set(&mut self, device: &str, entity: &str, key: &str, value: Value) -> Result<()> {
        self.ask(Ask::Set { device: device.into(), entity: entity.into(), key: key.into(), value }).await
    }

    /// Arrêt propre ; rend ce qui a été gardé.
    async fn stop(mut self) -> Vec<u8> {
        drop(self.asks);
        let mut last = self.store.take();
        while let Some(n) = self.news.recv().await {
            if let News::Store(b) = n {
                last = Some(b);
            }
        }
        self.task.await.unwrap().unwrap();
        last.unwrap()
    }
}

fn is(r: &Rig, id: &str, f: impl Fn(&HaDevice) -> bool) -> bool {
    r.devices.get(id).is_some_and(f)
}

#[tokio::test]
async fn a_house_announces_itself_and_obeys() {
    let mut r = Rig::new(Setup { sim: true, ..Default::default() }, None);
    r.until("maison trouvée", |r| r.devices.len() == 4 && r.devices.values().all(|d| d.online)).await;
    let lamp = &r.devices[LAMP];
    assert_eq!((lamp.name.as_str(), lamp.kind.as_str(), lamp.on, lamp.integration.as_str()), ("Ruban de l'étagère", "light", Some(true), "MQTT"));
    r.until("prise lue", |r| is(r, PLUG, |d| d.on == Some(true) && d.kind == "plug" && d.entities.iter().any(|e| e.text == "83 W"))).await;

    r.set(PLUG, "switch.dc4f22000002_1", "on", json!(false)).await.unwrap();
    r.until("prise éteinte", |r| is(r, PLUG, |d| d.on == Some(false) && d.entities.iter().any(|e| e.text == "0 W"))).await;
    r.set(LAMP, "light.ruban_light", "color", json!([240, 100])).await.unwrap();
    r.until("lampe bleue", |r| is(r, LAMP, |d| d.entities[0].control("color").is_some_and(|c| c.value == json!([240.0, 100.0])))).await;
    r.set(LAMP, "light.ruban_light", "temperature", json!(2700)).await.unwrap();
    r.until("lampe blanche", |r| is(r, LAMP, |d| d.entities[0].control("temperature").and_then(|c| c.number()) == Some(2700.0))).await;

    // Une porte de garage se confirme, et dit ce qu'elle fait.
    let door = r.devices[GATE].entities.iter().find(|e| e.kind == "cover").unwrap().clone();
    assert!(door.control("open").unwrap().confirm.is_some() && door.control("position").is_none());
    r.set(GATE, &door.id, "open", Value::Null).await.unwrap();
    r.until("porte ouverte", |r| is(r, GATE, |d| d.summary == "Ouverte")).await;

    // Chercher : la vanne se présente.
    r.ask(Ask::Pair { secs: 30, code: String::new() }).await.unwrap();
    r.until("vanne ajoutée", |r| r.pairing.as_ref().is_some_and(|p| p.found.iter().any(|f| f.done && f.device == VALVE)) && r.devices.contains_key(VALVE)).await;
    r.ask(Ask::Pair { secs: 0, code: String::new() }).await.unwrap();
    r.until("recherche finie", |r| r.pairing.as_ref().is_none_or(|p| p.left == 0)).await;

    // Retirée, elle ne revient pas d'elle-même, même après un redémarrage…
    r.ask(Ask::Forget { device: PLUG.into(), force: false }).await.unwrap();
    assert!(r.set(PLUG, "switch.dc4f22000002_1", "on", json!(true)).await.is_err());
    let kept = r.stop().await;
    let text = String::from_utf8(kept.clone()).unwrap();
    assert!(own_password(&kept).is_some_and(|p| p.len() == 23 && text.contains(&p)));
    let mut secrets = Vec::new();
    crate::ha::secrets_in(&serde_json::from_slice(&kept).unwrap(), "MQTT", &mut secrets);
    assert_eq!(secrets.len(), 1, "seul le mot de passe est un secret : {secrets:?}");
    let mut r = Rig::new(Setup { sim: true, ..Default::default() }, Some(kept));
    r.until("maison retrouvée", |r| r.devices.len() == 4 && is(r, LAMP, |d| d.online)).await;
    assert!(!r.devices.contains_key(PLUG) && !r.devices[VALVE].online);
    // … mais elle revient quand on cherche.
    r.ask(Ask::Pair { secs: 30, code: String::new() }).await.unwrap();
    r.until("prise revenue", |r| is(r, PLUG, |d| d.online)).await;
    r.stop().await;
}

#[tokio::test]
async fn the_mqtt_server_of_the_house_is_joined_with_its_password() {
    // Le « serveur de la maison » : le nôtre, sur un port libre.
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("mqtt://127.0.0.1:{}", socket.local_addr().unwrap().port());
    let house = Broker::new("sesame");
    let serving = tokio::spawn(house.clone().listen(socket));
    let setup = |secret: &str| Setup { port: address.clone(), user: USER.into(), secret: secret.into(), ..Default::default() };

    let r = Rig::new(setup("faux"), None);
    let e = r.task.await.unwrap().unwrap_err().to_string();
    assert!(e.contains("refuse l'utilisateur ou le mot de passe"), "{e}");

    // Un Zigbee2MQTT déjà là, avec un message retenu et une télécommande.
    let (z, mut heard) = Link::open(house.inside(From::Inside), "z2m", "", "").await.unwrap();
    z.subscribe(["zigbee2mqtt/Salon/set".to_string(), "homeassistant/status".to_string()]).unwrap();
    let dev = json!({ "identifiers": ["zigbee2mqtt_0x01"], "name": "Salon", "manufacturer": "IKEA" });
    z.publish("homeassistant/light/0x01/light/config", json!({ "name": null, "schema": "json", "brightness": true, "brightness_scale": 254, "command_topic": "zigbee2mqtt/Salon/set", "state_topic": "zigbee2mqtt/Salon", "unique_id": "0x01_light", "device": dev }).to_string(), 1, true).unwrap();
    z.publish("homeassistant/device_automation/0x01/action_on/config", json!({ "automation_type": "trigger", "type": "action", "subtype": "on", "payload": "on", "topic": "zigbee2mqtt/Salon/action", "device": dev }).to_string(), 1, true).unwrap();
    z.publish("zigbee2mqtt/Salon", r#"{"state":"ON","brightness":254}"#, 1, true).unwrap();
    z.publish("zigbee2mqtt/Salon/action", "on", 1, true).unwrap();

    let id = "mq-zigbee2mqtt_0x01";
    let mut r = Rig::new(setup("sesame"), None);
    r.until("lampe trouvée", |r| is(r, id, |d| d.on == Some(true) && d.summary == "100 %")).await;
    assert_eq!(heard.recv().await.unwrap().payload, b"online");
    // L'appui gardé par le serveur date d'avant ; celui-ci est vrai.
    assert!(r.log.is_empty(), "{:?}", r.log);
    z.publish("zigbee2mqtt/Salon/action", "on", 1, false).unwrap();
    r.until("appui au journal", |r| r.log.iter().any(|l| l.contains("Bouton :"))).await;
    r.set(id, "light.0x01_light", "brightness", json!(50)).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&heard.recv().await.unwrap().payload).unwrap(), json!({ "state": "ON", "brightness": 127 }));

    // Retirer l'appareil ici ne le retire pas aux autres logiciels de la maison.
    r.ask(Ask::Forget { device: id.into(), force: false }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (other, mut there) = Link::open(house.inside(From::Inside), "autre", "", "").await.unwrap();
    other.subscribe(["homeassistant/#".to_string()]).unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(2), there.recv()).await.unwrap().is_some());

    // Le mot de passe est retenu : au redémarrage, il n'est plus demandé.
    let kept = r.stop().await;
    let mut r = Rig::new(setup(""), Some(kept.clone()));
    r.until("reconnecté", |r| !r.infos.is_empty()).await;
    // Le serveur s'arrête : c'est une panne, dite comme telle.
    serving.abort();
    house.close();
    let e = tokio::time::timeout(Duration::from_secs(5), r.task).await.unwrap().unwrap().unwrap_err().to_string();
    assert!(e.contains("perdue"), "{e}");
    // Il ne vaut que pour ce serveur.
    let r = Rig::new(Setup { port: "mqtt://127.0.0.1:1".into(), user: USER.into(), ..Default::default() }, Some(kept));
    let mut news = r.news;
    let Some(News::Store(b)) = news.recv().await else { panic!("rien de gardé") };
    assert!(!String::from_utf8(b).unwrap().contains("sesame"));
}
