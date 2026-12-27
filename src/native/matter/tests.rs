//! Le pilote Matter de bout en bout, sur une maison simulée ; et, à la demande, contre un vrai
//! appareil virtuel sur le réseau local.

use super::*;
use crate::native::{Request, Setup};
use serde_json::json;

const LAMP: &str = "mt-51a70001";
const ROBOT: &str = "mt-51a70002";
const BRIDGE: &str = "mt-51a70003";
const AIR: &str = "mt-51a70003-2";
const PLUG: &str = "mt-51a70003-3";
const BUTTON: &str = "mt-51a70003-4";

struct Rig {
    asks: mpsc::UnboundedSender<Request>,
    news: mpsc::UnboundedReceiver<News>,
    devices: HashMap<String, HaDevice>,
    pairing: Option<Pairing>,
    log: Vec<String>,
    store: Option<Vec<u8>>,
    task: JoinHandle<Result<()>>,
}

impl Rig {
    /// La maison simulée, tenue par l'essai pour y appuyer sur les boutons.
    fn new(store: Option<Vec<u8>>) -> (Self, House) {
        let saved: Saved = store.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
        let house = House::new();
        let saved = if saved.nodes.is_empty() { Saved { nodes: house.nodes(), ..saved } } else { saved };
        (Rig::with(saved, Arc::default(), Port::Sim(house.clone())), house)
    }

    fn with(saved: Saved, vault: Arc<Vault>, port: Port) -> Self {
        let (asks, asked) = mpsc::unbounded_channel();
        let (tx, news) = mpsc::unbounded_channel();
        let start = Start { setup: Setup { sim: true, ..Default::default() }, store: None, news: tx, asks: asked };
        let task = tokio::spawn(drive(start, saved, vault, port));
        Rig { asks, news, devices: HashMap::new(), pairing: None, log: Vec::new(), store: None, task }
    }

    fn take(&mut self, n: News) {
        match n {
            News::Ready(_) | News::Info(_) => {}
            News::Device(d) => drop(self.devices.insert(d.id.clone(), *d)),
            News::Gone(id) => drop(self.devices.remove(&id)),
            News::Pairing(p) => self.pairing = p,
            News::Store(b) => self.store = Some(b),
            News::Log { device, text, .. } => self.log.push(format!("{device} : {text}")),
        }
    }

    async fn within(&mut self, secs: u64, what: &str, ok: impl Fn(&Rig) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !ok(self) {
            match tokio::time::timeout_at(end.into(), self.news.recv()).await {
                Ok(Some(n)) => self.take(n),
                Ok(None) => panic!("{what} : arrêté"),
                Err(_) => panic!("{what} : délai dépassé ; {:#?} ; {:?} ; {:?}", self.devices.values().map(|d| (&d.id, &d.name, d.online, &d.summary)).collect::<Vec<_>>(), self.pairing, self.log),
            }
        }
    }

    async fn until(&mut self, what: &str, ok: impl Fn(&Rig) -> bool) {
        self.within(8, what, ok).await;
    }

    async fn ask(&mut self, ask: Ask) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.asks.send(Request { ask, reply }).map_err(|_| anyhow!("arrêté"))?;
        rx.await?
    }

    async fn set(&mut self, device: &str, entity: &str, key: &str, value: Value) -> Result<()> {
        self.ask(Ask::Set { device: device.into(), entity: entity.into(), key: key.into(), value }).await
    }

    async fn pair(&mut self, secs: u32, code: &str) -> Result<()> {
        self.ask(Ask::Pair { secs, code: code.into() }).await
    }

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

fn state(d: &HaDevice, entity: &str) -> String {
    d.entities.iter().find(|e| e.id == entity).map(|e| e.text.clone()).unwrap_or_else(|| format!("{entity} absent : {:?}", d.entities.iter().map(|e| &e.id).collect::<Vec<_>>()))
}

fn at(d: &HaDevice, entity: &str, key: &str) -> Value {
    d.entities.iter().find(|e| e.id == entity).and_then(|e| e.control(key)).map(|c| c.value.clone()).unwrap_or(Value::Null)
}

#[tokio::test]
async fn a_house_is_shown_and_obeys() {
    let (mut r, _) = Rig::new(None);
    r.until("six appareils", |r| r.devices.len() == 6 && r.devices.values().all(|d| d.online)).await;
    let lamp = &r.devices[LAMP];
    assert_eq!((lamp.name.as_str(), lamp.maker.as_str(), lamp.kind.as_str(), lamp.on), ("Lampe", "Lumio", "light", Some(true)), "{lamp:#?}");
    assert_eq!((at(lamp, "light.1", "brightness"), at(lamp, "light.1", "temperature")), (json!(70), json!(3000)));
    assert_eq!(state(lamp, "select.1.restart"), "Reprendre l'état d'avant");
    let (robot, bridge) = (&r.devices[ROBOT], &r.devices[BRIDGE]);
    assert_eq!((robot.kind.as_str(), state(robot, "vacuum.1").as_str(), state(robot, "sensor.battery").as_str()), ("vacuum", "À sa base", "86 %"));
    assert_eq!((bridge.name.as_str(), state(bridge, "sensor.children").as_str()), ("Pont", "3 appareils"));
    let (air, plug) = (&r.devices[AIR], &r.devices[PLUG]);
    assert_eq!((state(air, "sensor.2.0402"), state(air, "sensor.2.0405"), state(air, "sensor.2.040d")), ("21,4 °C".into(), "47 %".into(), "812 ppm".into()));
    assert_eq!((plug.kind.as_str(), state(plug, "sensor.3.0090").as_str(), state(plug, "sensor.3.0091").as_str()), ("plug", "74,2 W", "48,31 kWh"), "{plug:#?}");

    r.set(LAMP, "light.1", "brightness", json!(20)).await.unwrap();
    r.until("moins fort", |r| is(r, LAMP, |d| at(d, "light.1", "brightness") == json!(20))).await;
    r.set(LAMP, "light.1", "color", json!([240, 100])).await.unwrap();
    r.until("bleue", |r| is(r, LAMP, |d| at(d, "light.1", "color") == json!([240.0, 100.0]) && at(d, "light.1", "temperature").is_null())).await;
    r.set(LAMP, "light.1", "on", json!(false)).await.unwrap();
    r.until("éteinte", |r| is(r, LAMP, |d| d.on == Some(false))).await;
    r.set(PLUG, "switch.3", "on", json!(false)).await.unwrap();
    r.until("prise du pont éteinte", |r| is(r, PLUG, |d| d.on == Some(false)) && is(r, BRIDGE, |d| d.on.is_none())).await;
    r.set(ROBOT, "vacuum.1", "start", Value::Null).await.unwrap();
    r.until("il aspire", |r| is(r, ROBOT, |d| state(d, "vacuum.1") == "En marche")).await;
    r.set(ROBOT, "vacuum.1", "dock", Value::Null).await.unwrap();
    r.until("il est rentré", |r| is(r, ROBOT, |d| state(d, "vacuum.1") == "À sa base")).await;
    r.set(ROBOT, "vacuum.1", "clean", json!(3)).await.unwrap();
    r.until("plus fort", |r| is(r, ROBOT, |d| at(d, "vacuum.1", "clean") == json!(3))).await;
    for (id, entity, key) in [(LAMP, "light.9", "on"), (LAMP, "light.1", "?"), ("mt-inconnu", "light.1", "on"), ("mt-51a700019", "light.1", "on")] {
        assert!(r.set(id, entity, key, json!(true)).await.is_err(), "{id} {entity} {key}");
    }
}

#[tokio::test]
async fn buttons_and_cuts_are_told() {
    let (mut r, house) = Rig::new(None);
    // Déjà arrivé avant la connexion : pas un appui.
    r.until("bouton là", |r| is(r, BUTTON, |d| d.online)).await;
    house.press(4, 4, 6, json!({ "0": 1, "1": 2 }));
    tokio::time::sleep(CALM * 3).await;
    house.press(4, 4, 1, json!({ "0": 1 }));
    house.press(4, 4, 6, json!({ "0": 1, "1": 2 }));
    house.press(4, 4, 2, json!({ "0": 1 }));
    r.until("appuis au journal", |r| r.log.len() >= 2).await;
    assert_eq!(r.log, [format!("{BUTTON} : Appui double"), format!("{BUTTON} : Appui long")]);
    r.until("appui montré", |r| is(r, BUTTON, |d| state(d, "event.4").contains("Appui long"))).await;

    // Une coupure brève ne se voit pas ; une longue, si.
    house.online(2, false);
    tokio::time::sleep(GRACE / 3).await;
    house.online(2, true);
    house.online(3, false);
    r.until("robot perdu", |r| is(r, ROBOT, |d| !d.online)).await;
    assert!(is(&r, LAMP, |d| d.online));
    let e = r.set(ROBOT, "vacuum.1", "start", Value::Null).await.unwrap_err();
    assert!(e.to_string().contains("injoignable"), "{e}");
    house.online(3, true);
    r.until("robot revenu", |r| is(r, ROBOT, |d| d.online)).await;

    // Le pont annonce qu'un de ses appareils ne répond plus, puis qu'il n'en fait plus partie.
    house.change(4, 3, device::BRIDGED, 0x11, json!(false));
    r.until("prise du pont perdue", |r| is(r, PLUG, |d| !d.online) && is(r, AIR, |d| d.online)).await;
    house.change(4, 0, 0x1D, 3, json!([1, 2, 4]));
    house.change(4, 1, 0x1D, 3, json!([2, 4]));
    r.until("prise partie du pont", |r| !r.devices.contains_key(PLUG) && r.devices.contains_key(AIR)).await;
}

#[tokio::test]
async fn a_device_joins_with_its_code_and_leaves() {
    let (mut r, _) = Rig::new(None);
    r.until("maison prête", |r| r.devices.len() == 6).await;
    for bad in ["", "1234", "34970112331", "MT:NIMPORTE"] {
        assert!(r.pair(60, bad).await.is_err(), "{bad}");
    }
    r.pair(60, " 3497-011-2332 ").await.unwrap();
    let e = r.pair(60, sim::CODE).await.unwrap_err();
    assert!(e.to_string().contains("déjà en cours"), "{e}");
    r.until("ajouté", |r| r.pairing.as_ref().is_some_and(|p| p.found[0].done && p.left == 0)).await;
    let f = r.pairing.clone().unwrap().found.remove(0);
    assert_eq!((f.name.as_str(), f.step.as_str(), f.failed), ("Détecteur de fumée", "Ajouté", false));
    let smoke = r.devices[&f.device].clone();
    assert_eq!((state(&smoke, "binary_sensor.1.smoke").as_str(), smoke.online), ("Pas de fumée", true), "{smoke:#?}");
    assert_eq!(r.log, [format!("{} : Ajouté au réseau Matter (Lumio Détecteur de fumée)", f.device)]);

    // Un code auquel personne ne répond : dit clairement, au bout du temps donné.
    r.pair(1, sim::CODE).await.unwrap();
    r.until("personne", |r| r.pairing.as_ref().is_some_and(|p| p.found[0].failed && p.left == 0)).await;
    assert!(r.pairing.as_ref().unwrap().found[0].step.starts_with("Aucun appareil ne répond"));

    // Un appareil relié ne se retire pas seul ; un pont part avec les siens.
    let e = r.ask(Ask::Forget { device: AIR.into(), force: false }).await.unwrap_err();
    assert!(e.to_string().contains("il vient de « Pont »"), "{e}");
    r.ask(Ask::Forget { device: BRIDGE.into(), force: false }).await.unwrap();
    r.until("pont parti", |r| !r.devices.keys().any(|k| k.starts_with(BRIDGE))).await;
    assert_eq!(r.devices.len(), 3);

    // Après un redémarrage : les mêmes appareils, sans rien demander.
    let kept = r.stop().await;
    let (mut r, _) = Rig::new(Some(kept));
    r.until("lampe revenue", |r| is(r, LAMP, |d| d.online) && is(r, ROBOT, |d| d.online)).await;
    // La maison simulée ne connaît plus le détecteur : il reste, injoignable.
    assert!(!r.devices.contains_key(BRIDGE));
}

#[test]
fn a_lamp_with_its_white_limits_reversed_still_works() {
    let mut n = Node { key: "essai".into(), node: 9, online: true, ..Default::default() };
    for (c, a, v) in [(0x1D, 0, json!([{ "0": 0x010C, "1": 1 }])), (0x1D, 1, json!([0x1D, 6, 8, 0x300])), (6, 0, json!(true)), (8, 0, json!(127)), (0x300, 7, json!(370)), (0x300, 8, json!(2)), (0x300, 0x400A, json!(0x10)), (0x300, 0x400B, json!(454)), (0x300, 0x400C, json!(153))] {
        n.learn(1, c, a, v);
    }
    let d = n.cards().remove(0);
    let c = d.entities[0].control("temperature").unwrap();
    assert_eq!((c.min, c.max, &c.value), (Some(2200.0), Some(6550.0), &json!(2700)));
    n.plan("light.1", "temperature", &json!(3000)).unwrap();
}

#[test]
fn values_are_read_and_written_as_the_standard_says() {
    let mut n = Node { key: "essai".into(), node: 9, online: true, ..Default::default() };
    let mut says = |all: &[(u16, u32, u32, Value)]| all.iter().for_each(|(e, c, a, v)| assert!(n.learn(*e, *c, *a, v.clone())));
    let kind = |k: u32| json!([{ "0": k, "1": 1 }]);
    says(&[(0, 0x1D, 0, kind(0x16)), (0, 0x1D, 1, json!([0x1D, 0x28])), (0, 0x1D, 3, json!([1, 2, 3, 4, 5]))]);
    // Un volet : 0 est ouvert, en centièmes.
    says(&[(1, 0x1D, 0, kind(0x0202)), (1, 0x1D, 1, json!([0x1D, 0x102])), (1, 0x102, 0x0E, json!(2500)), (1, 0x102, 0x17, json!(4)), (1, 0x102, 0xFFFC, json!(5))]);
    // Un thermostat réversible, en froid.
    says(&[(2, 0x1D, 0, kind(0x0301)), (2, 0x1D, 1, json!([0x1D, 0x201])), (2, 0x201, 0, json!(2630)), (2, 0x201, 0x11, json!(2400)), (2, 0x201, 0x12, json!(2000)), (2, 0x201, 0x1C, json!(3)), (2, 0x201, 0xFFFC, json!(0x23))]);
    // Une serrure qui exige un code, un contact (vrai : fermé), et une lumière en échelle logarithmique.
    says(&[(3, 0x1D, 0, kind(0x000A)), (3, 0x1D, 1, json!([0x1D, 0x101])), (3, 0x101, 0, json!(1)), (3, 0x101, 0x33, json!(true))]);
    says(&[(4, 0x1D, 0, kind(0x0015)), (4, 0x1D, 1, json!([0x1D, 0x45])), (4, 0x45, 0, json!(true))]);
    says(&[(5, 0x1D, 0, kind(0x002B)), (5, 0x1D, 1, json!([0x1D, 0x202, 0x400])), (5, 0x202, 0, json!(0)), (5, 0x202, 1, json!(2)), (5, 0x202, 2, json!(0)), (5, 0x400, 0, json!(20_001))]);
    let d = n.cards().remove(0);
    assert_eq!((state(&d, "cover.1").as_str(), at(&d, "cover.1", "position")), ("Ouvert à 75 %", json!(75)));
    assert_eq!((state(&d, "climate.2").as_str(), at(&d, "climate.2", "target")), ("Climatisation", json!(24)));
    assert_eq!((state(&d, "binary_sensor.4.contact").as_str(), state(&d, "sensor.5.0400").as_str()), ("Fermé", "100 lx"));

    let step = |e: &str, k: &str, v: Value| n.plan(e, k, &v).map(|mut p| p.steps.remove(0));
    let run = |ep, cluster, cmd, fields: &[Field]| Step::Invoke { ep, cluster, cmd, fields: fields.iter().cloned().enumerate().map(|(i, f)| (i as u8, f)).collect() };
    use device::Field;
    assert_eq!(step("cover.1", "position", json!(30)).unwrap(), run(1, 0x102, 5, &[Field::Uint(7000)]));
    assert_eq!(step("switch.1.flip", "on", json!(true)).unwrap(), Step::Write { ep: 1, cluster: 0x102, attr: 0x17, value: Field::Uint(5) });
    assert_eq!(step("climate.2", "target", json!(22.5)).unwrap(), Step::Write { ep: 2, cluster: 0x201, attr: 0x11, value: Field::Int(2250) });
    assert_eq!(step("climate.2", "mode", json!("heat")).unwrap(), Step::Write { ep: 2, cluster: 0x201, attr: 0x1C, value: Field::Uint(4) });
    assert_eq!(step("lock.3", "lock", Value::Null).unwrap(), run(3, 0x101, 0, &[]));
    assert!(step("lock.3", "unlock", Value::Null).unwrap_err().to_string().contains("exige son code"));
    // Allumer un ventilateur ne le lance pas à fond.
    assert_eq!(step("fan.5", "on", json!(true)).unwrap(), Step::Write { ep: 5, cluster: 0x202, attr: 0, value: Field::Uint(2) });
}

/// Contre un vrai appareil Matter d'essai, sur le réseau local ; son code est dans
/// `HOMESMART_ESSAI_MATTER`. `cargo test -- --ignored a_real_matter_device --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "demande un appareil Matter d'essai sur le réseau"]
async fn a_real_matter_device_is_added_driven_and_removed() {
    let _ = tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "home_smart=debug,homesmart=debug".into())).try_init();
    let code = std::env::var("HOMESMART_ESSAI_MATTER").unwrap_or_else(|_| sim::CODE.into());
    let t0 = Instant::now();
    let say = |what: &str| println!("[{:5.1} s] {what}", t0.elapsed().as_secs_f32());
    let vault = Arc::new(Vault::default());
    // Avec la vraie liste de fabricants, un appareil d'essai est refusé, et reste ajoutable.
    if std::env::var("HOMESMART_ESSAI_REGISTRE").is_ok() {
        let makers = trust::download(now()).await.unwrap();
        let link = Link::open(Arc::new(Vault::default()), trust::trust(&makers).unwrap()).await.unwrap();
        let e = link.add(&code).await.unwrap_err();
        say(&format!("avec le registre : {e:?}"));
        assert!(matches!(e, Refused::Maker), "{e:?}");
    }
    let link = Link::open(vault.clone(), matter_controller::AttestationTrust::example_device_roots()).await.unwrap();
    let mut r = Rig::with(Saved::default(), vault, Port::Real(link));
    r.pair(60, &code).await.unwrap();
    r.within(90, "ajout", |r| r.pairing.as_ref().is_some_and(|p| p.left == 0)).await;
    let f = r.pairing.clone().unwrap().found.remove(0);
    say(&format!("{f:?}"));
    assert!(f.done && !f.failed);
    let d = r.devices[&f.device].clone();
    println!("{:#?}", d.entities.iter().map(|e| (&e.id, &e.name, &e.text)).collect::<Vec<_>>());
    let was = d.on.unwrap();
    r.set(&f.device, "light.1", "on", json!(!was)).await.unwrap();
    r.within(10, "allumée", |r| is(r, &f.device, |d| d.on == Some(!was))).await;
    say("commandée");
    if let Some(mode) = d.entities.iter().find(|e| e.id == "select.1.0050") {
        println!("{:#?}", mode.controls);
        r.set(&f.device, "select.1.0050", "value", json!(7)).await.unwrap();
        r.within(10, "effet", |r| is(r, &f.device, |d| at(d, "select.1.0050", "value") == json!(7))).await;
        say("effet choisi");
    }
    // Un redémarrage de HomeSmart le retrouve.
    let kept = r.stop().await;
    let saved: Saved = serde_json::from_slice(&kept).unwrap();
    println!("données gardées : {} octets, {} valeurs", kept.len(), saved.nodes[0].attrs.len());
    let vault = Arc::new(Vault::default());
    *vault.network.lock().unwrap() = Some(base64::engine::general_purpose::STANDARD.decode(&saved.network_secret).unwrap());
    let link = Link::open(vault.clone(), matter_controller::AttestationTrust::example_device_roots()).await.unwrap();
    let mut r = Rig::with(saved, vault, Port::Real(link));
    r.within(60, "retrouvé", |r| is(r, &f.device, |d| d.online && d.on == Some(!was))).await;
    say("retrouvé après un redémarrage");
    r.set(&f.device, "light.1", "on", json!(was)).await.unwrap();
    r.within(10, "remis", |r| is(r, &f.device, |d| d.on == Some(was))).await;
    r.ask(Ask::Forget { device: f.device.clone(), force: false }).await.unwrap();
    r.within(10, "parti", |r| r.devices.is_empty()).await;
    say("retiré");
    let left: Saved = serde_json::from_slice(&r.stop().await).unwrap();
    assert!(left.nodes.is_empty());
}
