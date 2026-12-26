//! Le serveur MQTT intégré : un Tasmota, un ESPHome ou un Zigbee2MQTT s'y connecte sans autre
//! logiciel. Il ne sert que le réseau local, à qui a le mot de passe.
//!
//! Volontairement simple : les messages partent une fois, sans file d'attente pour un client absent
//! (à son retour, il retrouve les derniers messages « retenus »).

use super::wire::{matches, valid_filter, Codec, Connect, Packet, Publish, MAX};
use crate::native::port::Port;
use futures::{SinkExt, StreamExt};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Semaphore};
use tokio_util::codec::Framed;

pub const PORT: u16 = 1883;
/// Le nom d'utilisateur donné aux appareils.
pub const USER: &str = "homesmart";
const CLIENTS: usize = 300;
/// Messages en attente pour un client trop lent ; au-delà, il est déconnecté.
const QUEUE: usize = 5_000;
const RETAINED: usize = 20_000;
const RETAINED_BYTES: usize = 64 << 20;
/// Avant le mot de passe, rien n'oblige à lire davantage.
const HELLO_MAX: usize = 16 << 10;
const HELLO: Duration = Duration::from_secs(10);
/// Attente après un mauvais mot de passe.
const PENALTY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1_500 });

struct Client {
    name: String,
    filters: HashSet<String>,
    tx: mpsc::Sender<Arc<Publish>>,
}

#[derive(Default)]
struct State {
    clients: HashMap<u64, Client>,
    retained: BTreeMap<String, Arc<Publish>>,
    bytes: usize,
    next: u64,
    closed: bool,
}

#[derive(Clone)]
pub struct Broker {
    state: Arc<Mutex<State>>,
    password: Arc<str>,
}

/// D'où vient un client : du réseau, il doit donner le mot de passe ; HomeSmart lui-même, non.
#[derive(Clone, Copy, PartialEq)]
pub enum From {
    Network,
    Inside,
}

fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => local(IpAddr::V4(v4)),
            None => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80,
        },
    }
}

/// Comparaison qui prend le même temps que le mot de passe soit presque juste ou tout faux.
fn same(a: &[u8], b: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    let (a, b) = (Sha256::digest(a), Sha256::digest(b));
    a.iter().zip(b.iter()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

impl Broker {
    pub fn new(password: &str) -> Self {
        Broker { state: Arc::default(), password: password.into() }
    }

    /// Appareils et logiciels connectés, HomeSmart non compris.
    pub fn clients(&self) -> usize {
        self.state.lock().unwrap().clients.len().saturating_sub(1)
    }

    /// Déconnecte tout le monde : les appareils se reconnecteront au prochain démarrage.
    pub fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.closed = true;
        s.clients.clear();
    }

    /// Accepte le réseau local jusqu'à la fin du serveur.
    pub async fn listen(self, socket: TcpListener) {
        let room = Arc::new(Semaphore::new(CLIENTS));
        loop {
            let (s, from) = match socket.accept().await {
                Ok(x) => x,
                Err(e) => {
                    tracing::debug!("mqtt : {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if !local(from.ip()) {
                continue;
            }
            let Ok(seat) = room.clone().try_acquire_owned() else { continue };
            s.set_nodelay(true).ok();
            let b = self.clone();
            tokio::spawn(async move {
                b.serve(Box::new(s), From::Network).await;
                drop(seat);
            });
        }
    }

    /// Une liaison directe avec le serveur, sans passer par le réseau.
    pub fn inside(&self, from: From) -> Box<dyn Port> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let b = self.clone();
        tokio::spawn(async move { b.serve(Box::new(theirs), from).await });
        Box::new(ours)
    }

    /// S'occupe d'un client jusqu'à son départ.
    async fn serve(&self, port: Box<dyn Port>, from: From) {
        let mut io = Framed::new(port, Codec { max: HELLO_MAX });
        let Ok(Some(Ok(Packet::Connect(hello)))) = tokio::time::timeout(HELLO, io.next()).await else { return };
        if let Err(code) = self.admit(&hello, from) {
            tokio::time::sleep(PENALTY).await;
            let _ = io.send(Packet::ConnAck { present: false, code }).await;
            return;
        }
        io.codec_mut().max = MAX;
        if io.send(Packet::ConnAck { present: false, code: 0 }).await.is_err() {
            return;
        }
        let (tx, mut rx) = mpsc::channel(QUEUE);
        let me = {
            let mut s = self.state.lock().unwrap();
            if s.closed {
                return;
            }
            // Le même appareil qui revient remplace sa connexion d'avant.
            s.clients.retain(|_, c| hello.client.is_empty() || c.name != hello.client);
            s.next += 1;
            let id = s.next;
            s.clients.insert(id, Client { name: hello.client.clone(), filters: HashSet::new(), tx });
            id
        };
        let silence = match hello.keep_alive {
            0 => Duration::from_secs(24 * 3600),
            k => Duration::from_secs(u64::from(k) * 3 / 2),
        };
        let mut farewell = false;
        // Messages « une seule fois » déjà reçus, en attente de leur conclusion.
        let mut held = HashSet::new();
        loop {
            let packet = tokio::select! {
                out = rx.recv() => match out {
                    Some(p) => {
                        if io.send(Packet::Publish(Publish { qos: 0, id: 0, dup: false, ..(*p).clone() })).await.is_err() { break }
                        continue;
                    }
                    None => break,
                },
                r = tokio::time::timeout(silence, io.next()) => match r {
                    Ok(Some(Ok(p))) => p,
                    _ => break,
                },
            };
            let answer = match packet {
                Packet::Publish(p) => {
                    let (qos, id) = (p.qos, p.id);
                    if qos < 2 || held.insert(id) {
                        self.publish(p);
                    }
                    match qos {
                        0 => continue,
                        1 => Packet::PubAck(id),
                        _ => Packet::PubRec(id),
                    }
                }
                Packet::PubRel(id) => {
                    held.remove(&id);
                    Packet::PubComp(id)
                }
                Packet::Subscribe { id, filters } => {
                    let codes = filters.iter().map(|(f, _)| if valid_filter(f) { 0 } else { 0x80 }).collect();
                    if io.send(Packet::SubAck { id, codes }).await.is_err() {
                        break;
                    }
                    let mut dead = false;
                    for p in self.subscribe(me, filters) {
                        dead |= io.feed(Packet::Publish(Publish { qos: 0, id: 0, dup: false, retain: true, ..(*p).clone() })).await.is_err();
                    }
                    if dead || io.flush().await.is_err() {
                        break;
                    }
                    continue;
                }
                Packet::Unsubscribe { id, filters } => {
                    if let Some(c) = self.state.lock().unwrap().clients.get_mut(&me) {
                        c.filters.retain(|f| !filters.contains(f));
                    }
                    Packet::UnsubAck(id)
                }
                Packet::PingReq => Packet::PingResp,
                Packet::Disconnect => {
                    farewell = true;
                    break;
                }
                Packet::PubAck(_) | Packet::PubRec(_) | Packet::PubComp(_) => continue,
                _ => break,
            };
            if io.send(answer).await.is_err() {
                break;
            }
        }
        self.state.lock().unwrap().clients.remove(&me);
        if let Some(will) = hello.will.filter(|_| !farewell) {
            self.publish(will);
        }
    }

    fn admit(&self, c: &Connect, from: From) -> Result<(), u8> {
        if c.level > 4 || c.level < 3 {
            return Err(1);
        }
        if from == From::Inside {
            return Ok(());
        }
        // Les deux sont toujours comparés : le temps de réponse n'apprend pas lequel est faux.
        let user = same(c.user.as_deref().unwrap_or_default().as_bytes(), USER.as_bytes());
        let password = same(c.password.as_deref().unwrap_or_default(), self.password.as_bytes());
        if user & password { Ok(()) } else { Err(4) }
    }

    fn subscribe(&self, me: u64, filters: Vec<(String, u8)>) -> Vec<Arc<Publish>> {
        let mut s = self.state.lock().unwrap();
        let filters: Vec<String> = filters.into_iter().map(|(f, _)| f).filter(|f| valid_filter(f)).collect();
        let kept = s.retained.iter().filter(|(t, _)| filters.iter().any(|f| matches(f, t))).map(|(_, p)| p.clone()).collect();
        if let Some(c) = s.clients.get_mut(&me) {
            c.filters.extend(filters);
        }
        kept
    }

    fn publish(&self, p: Publish) {
        let mut s = self.state.lock().unwrap();
        if p.retain {
            // Un message retenu vide efface le précédent.
            if let Some(old) = s.retained.remove(&p.topic) {
                s.bytes -= old.payload.len() + old.topic.len();
            }
            let size = p.payload.len() + p.topic.len();
            if !p.payload.is_empty() && s.retained.len() < RETAINED && s.bytes + size <= RETAINED_BYTES {
                s.bytes += size;
                s.retained.insert(p.topic.clone(), Arc::new(p.clone()));
            }
        }
        // « Retenu » ne s'affiche qu'à l'abonnement : en direct, c'est un message comme un autre.
        let p = Arc::new(Publish { retain: false, ..p });
        s.clients.retain(|_, c| !c.filters.iter().any(|f| matches(f, &p.topic)) || c.tx.try_send(p.clone()).is_ok());
    }
}
