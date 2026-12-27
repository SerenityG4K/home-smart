//! Le réseau entier, avec une clé simulée de chaque famille : les octets passent par les vrais
//! pilotes.

use super::sim::{lamp, plug, Heard, Shared, SimDevice, World};
use super::*;
use crate::ha::HaState;
use crate::native::{ask, port::Port, Request, Setup};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Ti,
    Silabs(u8),
}

const ALL: [Kind; 4] = [Kind::Ti, Kind::Silabs(8), Kind::Silabs(13), Kind::Silabs(16)];

struct Bench {
    world: Shared,
    say: mpsc::UnboundedSender<Heard>,
    asks: mpsc::UnboundedSender<Request>,
    news: mpsc::UnboundedReceiver<News>,
    cards: BTreeMap<String, HaDevice>,
    pairing: Option<Pairing>,
    logs: Vec<(bool, String)>,
    store: Option<Vec<u8>>,
    infos: Vec<HaInfo>,
    task: JoinHandle<Result<()>>,
}

async fn bench(kind: Kind, formed: bool, devices: Vec<SimDevice>, waiting: Vec<SimDevice>, store: Option<Vec<u8>>) -> Bench {
    let world: Shared = Arc::new(Mutex::new(World { devices, waiting, ..Default::default() }));
    let (say, said) = mpsc::unbounded_channel();
    let port: Box<dyn Port> = match kind {
        Kind::Ti => Box::new(sim::stick(world.clone(), formed, (say.clone(), said), Duration::from_millis(5))),
        Kind::Silabs(v) => Box::new(silabs(world.clone(), formed, v, (say.clone(), said))),
    };
    let (tx, events) = mpsc::unbounded_channel();
    let stick = Stick::attach(port, tx).await.unwrap_or_else(|e| panic!("{kind:?} : {e:#}"));
    let (news_tx, news) = mpsc::unbounded_channel();
    let (asks, asked) = mpsc::unbounded_channel();
    let start = Start { setup: Setup::default(), store, news: news_tx, asks: asked };
    let task = tokio::spawn(live(stick, events, start));
    Bench { world, say, asks, news, cards: BTreeMap::new(), pairing: None, logs: vec![], store: None, infos: vec![], task }
}

impl Bench {
    fn take(&mut self, n: News) {
        match n {
            News::Ready(i) | News::Info(i) => self.infos = i,
            News::Device(d) => drop(self.cards.insert(d.id.clone(), *d)),
            News::Gone(id) => drop(self.cards.remove(&id)),
            News::Pairing(p) => self.pairing = p,
            News::Store(s) => self.store = Some(s),
            News::Log { warning, text, .. } => self.logs.push((warning, text)),
        }
    }

    /// Attend que `f` soit vrai.
    async fn until(&mut self, what: &str, f: impl Fn(&Bench) -> bool) {
        let end = Instant::now() + Duration::from_secs(8);
        while !f(self) {
            match tokio::time::timeout_at(end.into(), self.news.recv()).await {
                Ok(Some(n)) => self.take(n),
                Ok(None) => panic!("{what} : le réseau s'est arrêté"),
                Err(_) => panic!("{what} : jamais arrivé. Fiches : {:#?}\nJournal : {:?}", self.cards, self.logs),
            }
        }
    }

    async fn ask(&self, a: Ask) -> Result<()> {
        ask(&self.asks, a, Duration::from_secs(20)).await
    }

    async fn set(&self, device: &str, entity: &str, key: &str, value: Value) -> Result<()> {
        self.ask(Ask::Set { device: device.into(), entity: entity.into(), key: key.into(), value }).await
    }

    fn card(&self, id: &str) -> &HaDevice {
        &self.cards[id]
    }

    /// Ferme proprement ; rend ce qui a été enregistré.
    async fn stop(mut self) -> Vec<u8> {
        drop(self.asks);
        self.task.await.unwrap().unwrap();
        while let Ok(n) = self.news.try_recv() {
            if let News::Store(s) = n {
                self.store = Some(s);
            }
        }
        self.store.expect("rien d'enregistré")
    }
}

fn id_of(d: &SimDevice) -> String {
    format!("zb-{:016x}", d.ieee)
}

/// Fausse clé Silicon Labs, version EZSP `v`.
fn silabs(world: Shared, formed: bool, v: u8, say: (mpsc::UnboundedSender<Heard>, mpsc::UnboundedReceiver<Heard>)) -> tokio::io::DuplexStream {
    let (ours, mut port) = tokio::io::duplex(64 * 1024);
    let (tx, mut rx) = say;
    tokio::spawn(async move {
        let mut reader = ash::Reader::default();
        let (mut out_num, mut in_num) = (0u8, 0u8);
        let mut formed = formed;
        let mut network = (vec![0xDD; 8], 0x1A62u16, 15u8);
        let mut long = false;
        let mut lose = true;
        let mut buf = [0u8; 1024];
        let status = |code: u32| if v >= 14 { code.to_le_bytes().to_vec() } else { vec![code as u8] };
        let (up, down, none) = if v >= 14 { (0x15, 0x16, 0x17) } else { (0x90, 0x91, 0x93) };
        loop {
            // (commande, événement spontané, contenu, numéro de la demande)
            let mut out: Vec<(u16, bool, Vec<u8>, u8)> = Vec::new();
            tokio::select! {
                n = port.read(&mut buf) => {
                    let Ok(n @ 1..) = n else { return };
                    for (control, mut data) in reader.push(&buf[..n]) {
                        if control == 0xC0 {
                            (out_num, in_num, long) = (0, 0, false);
                            port.write_all(&ash::frame(0xC1, &[2, 2])).await.unwrap();
                            continue;
                        }
                        if control & 0x80 != 0 {
                            continue;
                        }
                        // Une trame perdue : la clé ne dit rien, l'autre côté la renvoie.
                        if long && std::mem::take(&mut lose) {
                            continue;
                        }
                        in_num = (((control >> 4) & 7) + 1) & 7;
                        port.write_all(&ash::frame(0x80 | in_num, &[])).await.unwrap();
                        ash::scramble(&mut data);
                        let seq = data[0];
                        let (id, body) = if long { (u16::from_le_bytes([data[3], data[4]]), data[5..].to_vec()) } else { (data[2].into(), data[3..].to_vec()) };
                        let mut b = Bytes(&body);
                        let mut later = Vec::new();
                        let answer = match id {
                            0x0000 => vec![v, 2, 0x40, 0x74],
                            0x0017 if formed => { later.push((0x0019, status(up))); status(0) }
                            0x0017 => status(none),
                            0x0020 if formed => { formed = false; later.push((0x0019, status(down))); status(0) }
                            0x0020 => status(0x70),
                            0x001E => {
                                let ext = b.take(8).unwrap().to_vec();
                                let pan = b.u16().unwrap();
                                b.u8();
                                (network, formed) = ((ext, pan, b.u8().unwrap()), true);
                                later.push((0x0019, status(up)));
                                status(0)
                            }
                            0x0026 => 0x0012_4B00_DEC0_DE02u64.to_le_bytes().to_vec(),
                            0x0028 => [&status(0)[..], &[1], &network.0, &network.1.to_le_bytes(), &[8, network.2, 0, 0, 0, 0, 0, 0, 8, 0]].concat(),
                            0x00AF if v >= 13 => { out.push((0x0058, false, vec![0x36], seq)); continue; }
                            0x0111 if v < 13 => { out.push((0x0058, false, vec![0x36], seq)); continue; }
                            0x0111 => vec![0; 4],
                            0x0022 => {
                                for h in world.lock().unwrap().permit(body[0]) {
                                    let _ = tx.send(h);
                                }
                                status(0)
                            }
                            0x0034 => {
                                b.u8();
                                let nwk = b.u16().unwrap();
                                let aps = b.take(11).unwrap().to_vec();
                                let tag = b.take(if v >= 14 { 2 } else { 1 }).unwrap().to_vec();
                                let n = b.u8().unwrap() as usize;
                                let f = Frame { nwk, profile: u16::from_le_bytes([aps[0], aps[1]]), cluster: u16::from_le_bytes([aps[2], aps[3]]), src: aps[4], dst: aps[5], lqi: 0, data: b.take(n).unwrap().to_vec() };
                                assert!(b.0.is_empty(), "octets en trop dans un envoi");
                                let (ok, back) = world.lock().unwrap().send(&f);
                                let who = [&[0][..], &nwk.to_le_bytes(), &aps].concat();
                                later.push((0x003F, if v >= 14 { [&u32::from(!ok).to_le_bytes()[..], &who, &tag].concat() } else { [&who[..], &tag, &[if ok { 0 } else { 0x66 }, 0]].concat() }));
                                later.extend(back.iter().map(|h| told(h, v)));
                                [status(0), vec![1]].concat()
                            }
                            0x0036 => [status(0), vec![1]].concat(),
                            _ => status(0),
                        };
                        out.push((id, false, answer, seq));
                        out.extend(later.into_iter().map(|(id, b)| (id, true, b, seq)));
                        long |= id == 0;
                    }
                }
                Some(h) = rx.recv() => {
                    let (id, b) = told(&h, v);
                    out.push((id, true, b, 0));
                }
            }
            for (id, spontaneous, body, seq) in out {
                let short = id == 0 && out_num == 0;
                let mut m = if short { vec![seq, 0x80, 0] } else { vec![seq, if spontaneous { 0x90 } else { 0x80 }, 1, id as u8, (id >> 8) as u8] };
                m.extend(body);
                ash::scramble(&mut m);
                port.write_all(&ash::frame((out_num << 4) | in_num, &m)).await.unwrap();
                out_num = (out_num + 1) & 7;
            }
        }
    });
    ours
}

fn told(h: &Heard, v: u8) -> (u16, Vec<u8>) {
    match h {
        Heard::Joined { nwk, ieee } => (0x0024, [&nwk.to_le_bytes()[..], &ieee.to_le_bytes(), &[1, 0, 0, 0]].concat()),
        Heard::Left { nwk, ieee } => (0x0024, [&nwk.to_le_bytes()[..], &ieee.to_le_bytes(), &[2, 0, 0, 0]].concat()),
        Heard::Frame(f) => {
            let mut b = vec![0];
            b.extend_from_slice(&f.profile.to_le_bytes());
            b.extend_from_slice(&f.cluster.to_le_bytes());
            b.extend_from_slice(&[f.src, f.dst, 0, 0, 0, 0, 0]);
            if v >= 14 {
                b.extend_from_slice(&f.nwk.to_le_bytes());
                b.extend_from_slice(&[0; 8]);
                b.extend_from_slice(&[0xFF, 0xFF, f.lqi, 0xC0, 0, 0, 0, 0]);
            } else {
                b.extend_from_slice(&[f.lqi, 0xC0]);
                b.extend_from_slice(&f.nwk.to_le_bytes());
                b.extend_from_slice(&[0xFF, 0xFF]);
            }
            b.push(f.data.len() as u8);
            b.extend_from_slice(&f.data);
            (0x0045, b)
        }
    }
}

/// Une clé neuve : réseau créé, prise ajoutée, commandée, mesurée, oubliée.
#[tokio::test(flavor = "multi_thread")]
async fn a_plug_is_added_driven_and_forgotten_with_every_stick() {
    for kind in ALL {
        let p = plug(0x2B01);
        let id = id_of(&p);
        let mut b = bench(kind, false, vec![], vec![p.clone()], None).await;
        b.until("réseau créé", |b| !b.infos.is_empty()).await;
        assert!(b.infos.iter().any(|i| i.label == "Réseau" && i.text.ends_with("(nouveau)")), "{:?}", b.infos);
        assert!(["15", "20", "25"].contains(&b.infos.iter().find(|i| i.label == "Canal").unwrap().text.as_str()));
        assert!(!b.world.lock().unwrap().open, "personne n'entre sans qu'on le demande");

        b.ask(Ask::Pair { secs: 60, code: String::new() }).await.unwrap();
        b.until("prise ajoutée", |b| b.pairing.as_ref().is_some_and(|p| p.found.iter().any(|f| f.done))).await;
        let f = &b.pairing.as_ref().unwrap().found[0];
        assert_eq!((f.device.as_str(), f.name.as_str(), f.step.as_str()), (id.as_str(), "Prise", "Prêt : Tuya TS011F"), "{kind:?}");
        b.until("puissance", |b| b.card(&id).entities.iter().any(|e| e.text == "42 W")).await;
        assert_eq!((b.card(&id).kind.as_str(), b.card(&id).on, b.card(&id).online), ("plug", Some(true), true));
        assert!(b.logs.contains(&(false, "Ajouté au réseau Zigbee (Tuya TS011F)".into())), "{:?}", b.logs);
        // L'appareil a été lié à nous et prié de dire ses changements.
        let asked: Vec<u16> = b.world.lock().unwrap().heard.iter().filter(|(_, _, d)| d.get(2) == Some(&REPORTING)).map(|h| h.1).collect();
        assert_eq!(asked, [ON_OFF, METERING, ELECTRIC], "{kind:?}");

        b.ask(Ask::Pair { secs: 0, code: String::new() }).await.unwrap();
        assert!(!b.world.lock().unwrap().open);

        b.set(&id, "switch.1", "on", json!(false)).await.unwrap();
        b.until("éteinte", |b| b.card(&id).on == Some(false) && b.card(&id).entities.iter().any(|e| e.text == "0 W")).await;
        assert_eq!(b.world.lock().unwrap().devices[0].get(1, ON_OFF, 0), 0);
        b.set(&id, "select.1.restart", "value", json!(0)).await.unwrap();
        assert_eq!(b.world.lock().unwrap().devices[0].get(1, ON_OFF, 0x8002), 0);

        // Quelqu'un appuie sur le bouton de la prise.
        let press = {
            let mut w = b.world.lock().unwrap();
            w.devices[0].set(1, ON_OFF, 0, BOOL, 1);
            w.devices[0].report(1, ON_OFF, &[0])
        };
        b.say.send(Heard::Frame(press)).unwrap();
        b.until("rallumée à la main", |b| b.card(&id).on == Some(true)).await;

        b.ask(Ask::Forget { device: id.clone(), force: false }).await.unwrap();
        b.until("oubliée", |b| b.cards.is_empty()).await;
        assert!(b.world.lock().unwrap().devices.is_empty(), "{kind:?} : la prise a quitté le réseau");
        b.stop().await;
    }
}

/// Une clé qui a déjà servi : son réseau est repris, ses appareils se retrouvent.
#[tokio::test(flavor = "multi_thread")]
async fn an_existing_network_is_taken_over() {
    for kind in [Kind::Ti, Kind::Silabs(13)] {
        let l = lamp(0x3C01);
        let id = id_of(&l);
        let mut b = bench(kind, true, vec![l.clone()], vec![], None).await;
        b.until("réseau repris", |b| !b.infos.is_empty()).await;
        assert_eq!(b.infos.iter().find(|i| i.label == "Réseau").unwrap().text, "1A62");
        // La lampe, inconnue de HomeSmart, dit quelque chose.
        b.say.send(Heard::Frame(l.report(1, ON_OFF, &[0]))).unwrap();
        b.until("lampe reconnue", |b| b.cards.get(&id).is_some_and(|c| c.kind == "light")).await;
        b.set(&id, "light.1", "brightness", json!(20)).await.unwrap();
        b.set(&id, "light.1", "color", json!([240, 100])).await.unwrap();
        let c = b.card_after(&id, |c| c.level == Some(0.2)).await;
        assert_eq!(c.summary, "20 %");
        let saved = b.stop().await;

        // Au redémarrage, elle est là tout de suite, et muette elle est dite absente.
        let mut b = bench(kind, true, vec![], vec![], Some(saved.clone())).await;
        b.until("lampe connue", |b| b.cards.contains_key(&id)).await;
        assert_eq!(b.card(&id).name, "Lampe");
        b.until("absente", |b| !b.card(&id).online).await;
        let e = b.set(&id, "light.1", "on", json!(true)).await.unwrap_err();
        assert!(format!("{e:#}").contains("ne répond pas"), "{e:#}");
        // Elle ne peut pas confirmer son départ : on l'oublie quand même si on insiste.
        assert!(b.ask(Ask::Forget { device: id.clone(), force: false }).await.is_err());
        b.ask(Ask::Forget { device: id.clone(), force: true }).await.unwrap();
        b.until("oubliée", |b| b.cards.is_empty()).await;
        b.stop().await;
    }
}

impl Bench {
    async fn card_after(&mut self, id: &str, f: impl Fn(&HaDevice) -> bool) -> HaDevice {
        self.until("fiche à jour", |b| b.cards.get(id).is_some_and(&f)).await;
        self.cards[id].clone()
    }
}

/// Repartir d'un réseau neuf oublie tout, et rien n'est effacé sans cette demande.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_network_is_made_only_on_demand() {
    for kind in [Kind::Ti, Kind::Silabs(14)] {
        let l = lamp(0x3C02);
        let mut b = bench(kind, true, vec![l.clone()], vec![], None).await;
        b.say.send(Heard::Joined { nwk: l.nwk, ieee: l.ieee }).unwrap();
        b.until("lampe", |b| b.cards.len() == 1).await;
        b.ask(Ask::Reset).await.unwrap();
        b.until("nouveau réseau", |b| b.cards.is_empty() && b.infos.iter().any(|i| i.text.ends_with("(nouveau)"))).await;
        assert!(!String::from_utf8(b.stop().await).unwrap().contains("TRADFRI"));
    }
}

/// Une télécommande : chaque appui est au journal ; une clé débranchée arrête le réseau et le dit.
#[tokio::test(flavor = "multi_thread")]
async fn buttons_are_told_and_a_lost_stick_is_noticed() {
    let r = SimDevice::new(0x4D01, "IKEA of Sweden", "TRADFRI on/off switch", false, 0x0820, &[POWER, IDENTIFY], &[ON_OFF, LEVEL]).with(&[(POWER, 0x21, U8, 120)]);
    let id = id_of(&r);
    let mut b = bench(Kind::Ti, true, vec![r.clone()], vec![], None).await;
    b.say.send(Heard::Joined { nwk: r.nwk, ieee: r.ieee }).unwrap();
    b.until("télécommande", |b| b.cards.get(&id).is_some_and(|c| c.kind == "event")).await;
    b.say.send(Heard::Frame(r.says(1, ON_OFF, vec![0x01, 7, 1]))).unwrap();
    b.until("appui", |b| b.logs.contains(&(false, "Allumer".into()))).await;
    assert!(b.set(&id, "event.1", "on", json!(true)).await.is_err());

    let (tx, events) = mpsc::unbounded_channel();
    let (_asks, asked) = mpsc::unbounded_channel();
    let (news, _n) = mpsc::unbounded_channel();
    let (say, said) = mpsc::unbounded_channel();
    let world: Shared = Arc::default();
    let (cut, mut near) = tokio::io::duplex(4096);
    let mut far = sim::stick(world, true, (say, said), Duration::ZERO);
    let relay = tokio::spawn(async move { tokio::io::copy_bidirectional(&mut near, &mut far).await });
    let stick = Stick::attach(Box::new(cut), tx).await.unwrap();
    let live = tokio::spawn(live(stick, events, Start { setup: Setup::default(), store: None, news, asks: asked }));
    tokio::time::sleep(Duration::from_millis(200)).await;
    relay.abort();
    let e = tokio::time::timeout(Duration::from_secs(5), live).await.unwrap().unwrap().unwrap_err();
    assert!(format!("{e:#}").contains("clé Zigbee perdue"), "{e:#}");
    let _ = HaState::Failed;
}

/// Une réponse est rangée avant que celui qui l'attend soit prévenu : sinon, sur une machine chargée,
/// un capteur est nommé avant qu'on sache ce qu'il est, et garde ce nom.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_kept_before_it_is_announced() {
    let (tx, _events) = mpsc::unbounded_channel();
    let (say, said) = mpsc::unbounded_channel();
    let stick = Stick::attach(Box::new(sim::stick(Arc::default(), true, (say, said), Duration::ZERO)), tx).await.unwrap();
    let home = stick.info().await.unwrap();
    let node = Node { ieee: 7, nwk: 0x1234, endpoints: vec![Endpoint { id: 1, inputs: vec![ZONE], ..Default::default() }], ..Default::default() };
    let (news, _heard) = mpsc::unbounded_channel();
    let net = Arc::new(Net::new(stick, home, true, news, BTreeMap::from([(7, node)])));
    // Sa lecture est en cours, et attend cette réponse.
    net.busy.lock().unwrap().insert(7);
    let (told, mut answer) = oneshot::channel();
    net.waits.lock().unwrap().insert((0x1234, 9, false), told);

    let held = net.nodes.lock().unwrap();
    let hearing = tokio::task::spawn_blocking({
        let net = net.clone();
        move || net.hear(Frame { nwk: 0x1234, profile: HOME, cluster: ZONE, src: 1, dst: OUR_ENDPOINT, lqi: 200, data: vec![0x18, 9, READ_ANSWER, 1, 0, 0, MAP16, 0x15, 0] })
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(answer.try_recv().is_err(), "prévenu avant que la réponse soit rangée");
    drop(held);
    hearing.await.unwrap();
    answer.await.unwrap();
    assert_eq!(net.nodes.lock().unwrap()[&7].attr(1, ZONE, 1), Some(0x15 as f64));
    assert!(net.tasks.lock().unwrap().is_empty(), "une deuxième lecture a été lancée");
}

/// La maison de la démo : tous ses appareils se présentent.
#[tokio::test(flavor = "multi_thread")]
async fn the_demo_house_comes_up() {
    let (news_tx, mut news) = mpsc::unbounded_channel();
    let (asks, asked) = mpsc::unbounded_channel();
    let task = tokio::spawn(run(Start { setup: Setup { sim: true, ..Default::default() }, store: None, news: news_tx, asks: asked }));
    let mut names: BTreeMap<String, (String, String)> = BTreeMap::new();
    let end = Instant::now() + Duration::from_secs(8);
    while names.len() < 6 || names.values().any(|(_, s)| s.contains("réveille")) {
        if let News::Device(d) = tokio::time::timeout_at(end.into(), news.recv()).await.unwrap_or_else(|_| panic!("{names:?}")).unwrap() {
            names.insert(d.id.clone(), (d.name.clone(), d.summary.clone()));
        }
    }
    let mut all: Vec<_> = names.into_values().collect();
    all.sort();
    let wanted = [
        ("Capteur d'ouverture", "Fermé"),
        ("Capteur de température", "20,7 °C, 48 %"),
        ("Lampe", "65 %"),
        ("Thermostat", "19,4 °C, réglé sur 20 °C"),
        ("Télécommande", "Pas encore utilisé"),
        ("Volet", "Ouvert à 65 %"),
    ];
    assert_eq!(all, wanted.map(|(a, b)| (a.to_string(), b.to_string())));
    drop(asks);
    task.await.unwrap().unwrap();
}
