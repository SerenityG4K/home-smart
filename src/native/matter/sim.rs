//! Une maison Matter simulée, pour la démo et les essais : une lampe, un robot, un pont et ses
//! appareils, et un détecteur qui attend d'être ajouté.

use super::device::{self, key, Field, Node, Step};
use super::{Refused, Said};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// Le code d'exemple de la norme Matter : celui de l'appareil à ajouter.
pub const CODE: &str = crate::native::DEMO_CODE;
/// Numéro sur le réseau, et identifiant chez HomeSmart, des appareils déjà là.
const JOINED: [(u64, &str); 3] = [(2, "51a70001"), (3, "51a70002"), (4, "51a70003")];
const NEW: u64 = 5;

type Attrs = BTreeMap<(u16, u32, u32), Value>;
type Ears = BTreeMap<u64, mpsc::UnboundedSender<(u64, Said)>>;

#[derive(Default)]
struct Inside {
    devices: BTreeMap<u64, Attrs>,
    ears: Ears,
    #[cfg(test)]
    events: u64,
}

#[derive(Clone)]
pub struct House(Arc<Mutex<Inside>>);

fn part(a: &mut Attrs, ep: u16, kind: u32, parts: &[u16], functions: &[(u32, &[(u32, Value)])]) {
    a.insert((ep, 0x1D, 0), json!([{ "0": kind, "1": 1 }]));
    a.insert((ep, 0x1D, 1), functions.iter().map(|(c, _)| json!(c)).chain([json!(0x1D)]).collect());
    a.insert((ep, 0x1D, 3), json!(parts));
    for (cluster, values) in functions {
        values.iter().for_each(|(attr, v)| drop(a.insert((ep, *cluster, *attr), v.clone())));
    }
}

fn root(maker: &str, model: &str, parts: &[u16]) -> Attrs {
    let mut a = Attrs::new();
    part(&mut a, 0, 0x16, parts, &[(device::BASIC, &[(1, json!(maker)), (3, json!(model)), (10, json!("1.4.2"))])]);
    a
}

fn battery(percent: u32) -> (u32, Vec<(u32, Value)>) {
    (0x2F, vec![(0x0C, json!(percent * 2)), (0x0E, json!(0)), (0xFFFC, json!(2))])
}

fn build(node: u64) -> Attrs {
    match node {
        2 => {
            let mut a = root("Lumio", "Plafonnier couleur", &[1]);
            let color = [(0, json!(30)), (1, json!(0)), (7, json!(333)), (8, json!(2)), (0x400A, json!(0x19)), (0x400B, json!(153)), (0x400C, json!(454))];
            part(&mut a, 1, 0x010D, &[], &[(device::ON_OFF, &[(0, json!(true)), (0x4003, Value::Null)]), (device::LEVEL, &[(0, json!(178))]), (device::COLOR, &color), (device::IDENTIFY, &[])]);
            a
        }
        3 => {
            let mut a = root("Lumio", "Robot aspirateur", &[1]);
            let run = json!([{ "0": "Repos", "1": 0, "2": [{ "1": 0x4000 }] }, { "0": "Nettoyage", "1": 1, "2": [{ "1": 0x4001 }] }]);
            let clean = json!([{ "0": "Silencieux", "1": 1, "2": [] }, { "0": "Normal", "1": 2, "2": [] }, { "0": "Puissant", "1": 3, "2": [] }]);
            let (b, power) = battery(86);
            part(&mut a, 1, 0x0074, &[], &[(0x54, &[(0, run), (1, json!(0))]), (0x55, &[(0, clean), (1, json!(2))]), (0x61, &[(4, json!(0x42)), (5, json!({ "0": 0 })), (0xFFF9, json!([0, 3, 0x80]))]), (b, &power), (device::IDENTIFY, &[])]);
            a
        }
        4 => {
            let mut a = root("Lumio", "Pont", &[1, 2, 3, 4]);
            part(&mut a, 1, 0x000E, &[2, 3, 4], &[]);
            let about = |model: &str| vec![(1, json!("Lumio")), (3, json!(model)), (0x11, json!(true))];
            let (b, power) = battery(64);
            part(&mut a, 2, 0x0302, &[], &[(device::BRIDGED, &about("Capteur d'air")), (device::TEMPERATURE, &[(0, json!(2140))]), (device::HUMIDITY, &[(0, json!(4680))]), (0x040D, &[(0, json!(812.0)), (8, json!(0))]), (b, &power)]);
            part(&mut a, 3, 0x010A, &[], &[(device::BRIDGED, &about("Prise mesurée")), (device::ON_OFF, &[(0, json!(true)), (0x4003, json!(1))]), (device::POWER, &[(8, json!(74_200)), (4, json!(231_400)), (5, json!(322))]), (device::ENERGY, &[(1, json!({ "0": 48_310_000 })), (0xFFFC, json!(1))])]);
            part(&mut a, 4, 0x000F, &[], &[(device::BRIDGED, &about("Bouton")), (device::SWITCH, &[(0, json!(2)), (1, json!(0)), (0xFFFC, json!(0x1E))])]);
            a
        }
        _ => {
            let mut a = root("Lumio", "Détecteur de fumée", &[1]);
            let (b, power) = battery(100);
            part(&mut a, 1, 0x0076, &[], &[(device::SMOKE, &[(1, json!(0)), (2, json!(0)), (5, json!(false)), (6, json!(false)), (7, json!(0)), (0xFFFC, json!(3))]), (b, &power)]);
            a
        }
    }
}

impl House {
    pub fn new() -> Self {
        House(Arc::new(Mutex::new(Inside { devices: JOINED.iter().map(|(n, _)| (*n, build(*n))).collect(), ..Default::default() })))
    }

    /// Les appareils déjà là, tels que HomeSmart les connaît.
    pub fn nodes(&self) -> Vec<Node> {
        JOINED.iter().map(|(node, k)| Node { key: k.to_string(), node: *node, ..Default::default() }).collect()
    }

    pub async fn add(&self, code: &str) -> Result<u64, Refused> {
        tokio::time::sleep(Duration::from_millis(if cfg!(test) { 20 } else { 2_500 })).await;
        let mut s = self.0.lock().unwrap();
        if code != CODE || s.devices.contains_key(&NEW) {
            return Err(Refused::Absent);
        }
        s.devices.insert(NEW, build(NEW));
        Ok(NEW)
    }

    pub fn remove(&self, node: u64, _force: bool) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        s.ears.remove(&node);
        s.devices.remove(&node);
        Ok(())
    }

    pub fn reread(&self, node: u64, said: &mpsc::UnboundedSender<(u64, Said)>) {
        let s = self.0.lock().unwrap();
        for ((ep, cluster, attr), value) in s.devices.get(&node).into_iter().flatten() {
            let _ = said.send((node, Said::Value { ep: *ep, cluster: *cluster, attr: *attr, value: value.clone() }));
        }
    }

    pub async fn listen(&self, node: u64, said: mpsc::UnboundedSender<(u64, Said)>) {
        // Un nouvel appareil met un instant à se décrire.
        tokio::time::sleep(Duration::from_millis(if cfg!(test) { 10 } else if node == NEW { 1_500 } else { 100 })).await;
        self.reread(node, &said);
        let _ = said.send((node, Said::Online(true)));
        self.0.lock().unwrap().ears.insert(node, said);
        std::future::pending::<()>().await;
    }

    /// Un appareil change de lui-même.
    pub fn change(&self, node: u64, ep: u16, cluster: u32, attr: u32, value: Value) {
        let mut s = self.0.lock().unwrap();
        let Some(d) = s.devices.get_mut(&node) else { return };
        d.insert((ep, cluster, attr), value.clone());
        if let Some(e) = s.ears.get(&node) {
            let _ = e.send((node, Said::Value { ep, cluster, attr, value }));
        }
    }

    /// Quelqu'un appuie sur un bouton.
    #[cfg(test)]
    pub fn press(&self, node: u64, ep: u16, event: u32, value: Value) {
        let mut s = self.0.lock().unwrap();
        s.events += 1;
        let number = s.events;
        if let Some(e) = s.ears.get(&node) {
            let _ = e.send((node, Said::Event { ep, cluster: device::SWITCH, event, number, value }));
        }
    }

    /// Un appareil ne répond plus, ou de nouveau.
    #[cfg(test)]
    pub fn online(&self, node: u64, on: bool) {
        if let Some(e) = self.0.lock().unwrap().ears.get(&node) {
            let _ = e.send((node, Said::Online(on)));
        }
    }

    pub fn perform(&self, node: u64, steps: Vec<Step>) -> Result<()> {
        for s in steps {
            let changes = {
                let inside = self.0.lock().unwrap();
                let d = inside.devices.get(&node).ok_or_else(|| anyhow!("l'appareil ne répond pas"))?;
                obey(d, &s)?
            };
            changes.into_iter().for_each(|((ep, cluster, attr), v)| self.change(node, ep, cluster, attr, v));
        }
        Ok(())
    }
}

/// Ce qu'un message change chez l'appareil.
fn obey(d: &Attrs, s: &Step) -> Result<Attrs> {
    let json = |f: &Field| match f {
        Field::Uint(n) => json!(n),
        Field::Int(n) => json!(n),
        Field::Null => Value::Null,
    };
    let (ep, cluster, cmd, fields) = match s {
        Step::Write { ep, cluster, attr, value } => return Ok(Attrs::from([((*ep, *cluster, *attr), json(value))])),
        Step::Invoke { ep, cluster, cmd, fields } => (*ep, *cluster, *cmd, fields),
    };
    let arg = |n: usize| fields.get(n).map(|(_, f)| json(f)).unwrap_or(Value::Null);
    let set = |all: &[(u32, Value)]| all.iter().map(|(a, v)| ((ep, cluster, *a), v.clone())).collect::<Attrs>();
    if !d.contains_key(&(ep, 0x1D, 1)) {
        bail!("cette partie de l'appareil n'existe plus");
    }
    Ok(match (cluster, cmd) {
        (device::ON_OFF, 0 | 1) => set(&[(0, json!(cmd == 1))]),
        (device::LEVEL, 4) => {
            let mut c = set(&[(0, arg(0))]);
            c.insert((ep, device::ON_OFF, 0), json!(true));
            c
        }
        (device::COLOR, 6) => set(&[(0, arg(0)), (1, arg(1)), (8, json!(0))]),
        (device::COLOR, 0x0A) => set(&[(7, arg(0)), (8, json!(2))]),
        (0x54, 0) => {
            let mut c = set(&[(1, arg(0))]);
            c.insert((ep, 0x61, 4), json!(if arg(0) == json!(1) { 1 } else { 0x40 }));
            c
        }
        (0x55, 0) => set(&[(1, arg(0))]),
        (0x61, 0) => set(&[(4, json!(2))]),
        (0x61, 3) => set(&[(4, json!(1))]),
        (0x61, 0x80) => {
            let mut c = set(&[(4, json!(0x42))]);
            c.insert((ep, 0x54, 1), json!(0));
            c
        }
        (device::SMOKE | device::IDENTIFY, 0) => Attrs::new(),
        _ => bail!("l'appareil refuse ({})", key(ep, cluster, cmd)),
    })
}
