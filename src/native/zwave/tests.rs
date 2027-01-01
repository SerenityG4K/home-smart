use super::*;
use crate::native::{ask, Setup};
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

const HOME: &str = "zw-c0ffee01";

struct Bench {
    asks: Option<mpsc::UnboundedSender<super::super::Request>>,
    news: UnboundedReceiver<News>,
    house: sim::House,
    devices: BTreeMap<String, HaDevice>,
    store: Option<Vec<u8>>,
    pairing: Option<Pairing>,
    log: Vec<String>,
    ready: usize,
    info: Vec<HaInfo>,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Bench {
    fn start(house: sim::House, store: Option<Vec<u8>>) -> Self {
        let (tx, asks) = mpsc::unbounded_channel();
        let (news_tx, news) = mpsc::unbounded_channel();
        let h = house.clone();
        let task = tokio::spawn(async move {
            let mut start = Start { setup: Setup { sim: true, ..Default::default() }, store, news: news_tx, asks };
            loop {
                match live(h.plug().await, &mut start, Some(h.clone())).await? {
                    End::Closed => return Ok(()),
                    End::Anew => start.store = None,
                    End::Again => {}
                }
            }
        });
        Bench { asks: Some(tx), news, house, devices: BTreeMap::new(), store: None, pairing: None, log: vec![], ready: 0, info: vec![], task }
    }

    fn take(&mut self, n: News) {
        match n {
            News::Ready(i) => (self.ready, self.info) = (self.ready + 1, i),
            News::Device(d) => drop(self.devices.insert(d.id.clone(), *d)),
            News::Gone(id) => drop(self.devices.remove(&id)),
            News::Store(b) => self.store = Some(b),
            News::Pairing(p) => self.pairing = p,
            News::Log { text, .. } => self.log.push(text),
            News::Info(_) => {}
        }
    }

    async fn until(&mut self, what: &str, f: impl Fn(&Self) -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        while !f(self) {
            match tokio::time::timeout_at(end, self.news.recv()).await {
                Ok(Some(n)) => self.take(n),
                Ok(None) => panic!("{what} : pilote arrêté : {:?}", (&mut self.task).await),
                Err(_) => panic!("{what} : délai dépassé\n{:#?}\n{:?}\n{:?}", self.devices.values().map(|d| (&d.id, &d.name, d.online, &d.summary)).collect::<Vec<_>>(), self.pairing, self.log),
            }
        }
    }

    async fn ask(&self, a: Ask) -> Result<()> {
        ask(self.asks.as_ref().unwrap(), a, Duration::from_secs(15)).await
    }

    async fn set(&self, node: u16, entity: &str, key: &str, value: Value) {
        self.ask(Ask::Set { device: format!("{HOME}-{node}"), entity: entity.into(), key: key.into(), value }).await.unwrap();
    }

    fn says(&self, node: u16, text: &str) -> bool {
        self.devices.get(&format!("{HOME}-{node}")).is_some_and(|d| d.online && d.summary == text)
    }

    async fn stop(mut self) -> Option<Vec<u8>> {
        self.asks = None;
        while let Some(n) = self.news.recv().await {
            self.take(n);
        }
        self.task.await.unwrap().unwrap();
        self.store
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_network_is_read_commanded_and_resumed() {
    let mut b = Bench::start(sim::House::new(), None);
    b.until("volet", |b| b.says(3, "Ouvert")).await;
    b.until("thermostat", |b| b.says(4, "22,5 °C, réglé sur 20 °C")).await;
    b.until("serrure", |b| b.says(5, "Verrouillé")).await;
    b.until("noms", |b| b.devices.values().map(|d| d.name.as_str()).collect::<Vec<_>>() == ["Prise", "Volet", "Thermostat", "Serrure"]).await;

    b.set(2, "switch.0", "on", json!(true)).await;
    b.until("prise allumée", |b| b.devices[&format!("{HOME}-2")].on == Some(true)).await;
    b.set(3, "cover.0", "position", json!(40)).await;
    b.until("volet à moitié", |b| b.says(3, "Ouvert à 40 %")).await;
    b.set(4, "climate.0", "target", json!(18.5)).await;
    b.until("consigne", |b| b.says(4, "22,5 °C, réglé sur 18,5 °C")).await;
    b.set(4, "climate.0", "mode", json!("eco")).await;
    b.until("éco", |b| b.says(4, "22,5 °C, réglé sur 17 °C")).await;
    b.set(5, "lock.0", "unlock", Value::Null).await;
    b.until("serrure ouverte", |b| b.says(5, "Déverrouillé")).await;

    // Au redémarrage : mêmes clés, mêmes noms, rien n'est ajouté de nouveau.
    let house = b.house.clone();
    let store = b.stop().await.unwrap();
    let mut b = Bench::start(house, Some(store.clone()));
    b.until("reprise", |b| b.says(5, "Déverrouillé") && b.says(3, "Ouvert à 40 %")).await;
    assert_eq!(b.devices[&format!("{HOME}-5")].name, "Serrure");
    assert!(b.log.is_empty(), "{:?}", b.log);
    let again = b.stop().await.unwrap();
    let keys = |b: &[u8]| serde_json::from_slice::<Value>(b).unwrap()["secret_keys"].clone();
    assert_eq!(keys(&store), keys(&again));
    let mut secrets = Vec::new();
    crate::ha::secrets_in(&serde_json::from_slice(&again).unwrap(), "Z-Wave", &mut secrets);
    assert!(secrets.len() >= 5, "les clés du réseau sont reconnues comme secrètes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sensor_joins_with_its_code_then_leaves() {
    let mut b = Bench::start(sim::House::new(), None);
    b.until("prêt", |b| b.says(5, "Verrouillé")).await;
    b.ask(Ask::Pair { secs: 60, code: String::new() }).await.unwrap();
    b.until("question", |b| b.pairing.as_ref().is_some_and(|p| p.ask.is_some())).await;
    assert!(b.ask(Ask::Answer { text: "123".into() }).await.is_err());
    let pin = b.house.pin();
    b.ask(Ask::Answer { text: format!(" {pin}-11111-22222") }).await.unwrap();
    b.until("ajouté", |b| b.pairing.as_ref().is_some_and(|p| p.found.iter().any(|f| f.done))).await;
    let p = b.pairing.clone().unwrap();
    assert_eq!((p.left, p.ask.is_none(), p.found[0].name.as_str(), p.found[0].step.as_str()), (0, true, "Capteur de température", "Prêt"));
    let id = p.found[0].device.clone();
    assert_eq!(b.house.handle().granted(sim::NEW).await, [zwave_host::SecurityClass::S2Authenticated]);

    b.house.handle().motion(sim::NEW).await;
    b.until("mouvement", |b| b.devices[&id].entities.iter().any(|e| e.class == "motion" && e.state == "on")).await;

    // Retiré en appuyant sur son bouton, puis la prise, débranchée, oubliée de force.
    b.ask(Ask::Forget { device: id.clone(), force: false }).await.unwrap();
    b.until("retiré", |b| !b.devices.contains_key(&id)).await;
    let plug = format!("{HOME}-2");
    assert!(b.ask(Ask::Forget { device: plug.clone(), force: true }).await.unwrap_err().to_string().contains("répond encore"));
    b.house.handle().power_off("prise").await;
    assert!(b.ask(Ask::Set { device: plug.clone(), entity: "switch.0".into(), key: "on".into(), value: json!(true) }).await.unwrap_err().to_string().contains("ne répond pas"));
    b.until("absente", |b| !b.devices[&plug].online).await;
    b.ask(Ask::Forget { device: plug.clone(), force: true }).await.unwrap();
    b.until("oubliée", |b| !b.devices.contains_key(&plug)).await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_region_changes_and_the_network_stays() {
    let mut b = Bench::start(sim::House::new(), None);
    let region = |b: &Bench| b.info.iter().find(|i| i.label == crate::native::REGION).map(|i| i.text.clone());
    b.until("prêt", |b| b.says(5, "Verrouillé")).await;
    assert_eq!(region(&b).as_deref(), Some("Europe"));
    let before = b.store.clone().unwrap();
    assert!(b.ask(Ask::Region { region: "Lune".into() }).await.is_err());
    b.ask(Ask::Region { region: "Japon".into() }).await.unwrap();
    b.until("redémarrée", |b| b.ready == 2).await;
    assert_eq!(region(&b).as_deref(), Some("Japon"));
    assert_eq!(b.devices.len(), 4, "les appareils restent");
    let after = b.stop().await.unwrap();
    let keys = |b: &[u8]| serde_json::from_slice::<Value>(b).unwrap()["secret_keys"].clone();
    assert_eq!(keys(&before), keys(&after), "mêmes clés de chiffrement");
    assert_eq!(regions().len(), 12);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_code_is_told_and_a_reset_starts_over() {
    let mut b = Bench::start(sim::House::new(), None);
    b.until("prêt", |b| b.says(5, "Verrouillé")).await;
    let before = b.store.clone().unwrap();
    b.ask(Ask::Pair { secs: 60, code: String::new() }).await.unwrap();
    b.until("question", |b| b.pairing.as_ref().is_some_and(|p| p.ask.is_some())).await;
    b.ask(Ask::Answer { text: "00001".into() }).await.unwrap();
    b.until("sans chiffrement", |b| b.pairing.as_ref().is_some_and(|p| p.found.iter().any(|f| f.done && f.step.contains("sans chiffrement")))).await;
    assert!(b.log.iter().any(|l| l.contains("sans chiffrement")));

    b.ask(Ask::Reset).await.unwrap();
    b.until("réseau neuf", |b| b.ready == 2 && b.devices.is_empty()).await;
    let after = b.stop().await.unwrap();
    let parse = |b: &[u8]| serde_json::from_slice::<Value>(b).unwrap();
    assert_ne!(parse(&before)["secret_keys"], parse(&after)["secret_keys"], "un réseau neuf a de nouvelles clés");
    assert_ne!(parse(&before)["network"]["home_id"], parse(&after)["network"]["home_id"]);
}
