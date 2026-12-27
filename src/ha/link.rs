//! Dialogue avec l'hôte des intégrations : une ligne de JSON par message, sur son entrée et sa
//! sortie standard. Aucun port réseau, et les secrets ne passent ni par la ligne de commande ni par
//! l'environnement.

use super::sim::Sim;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

/// Le programme Python, livré dans l'exécutable.
const HOST: &str = include_str!("host.py");
/// Dernières lignes d'erreur gardées en mémoire (jamais au journal : une bibliothèque peut y écrire
/// un jeton).
const ERRORS_KEPT: usize = 60;
/// Temps laissé pour s'arrêter proprement.
const STOP_WITHIN: Duration = Duration::from_secs(15);

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub enum Link {
    Process(Process),
    Sim(Arc<Sim>),
}

pub struct Process {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    next: AtomicU64,
    child: tokio::sync::Mutex<Child>,
    errors: Arc<Mutex<VecDeque<String>>>,
}

/// Variables transmises au processus : de quoi trouver le système, rien des secrets du serveur.
const KEEP_ENV: [&str; 16] = [
    "PATH", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "PATHEXT", "TEMP", "TMP", "TMPDIR", "USERPROFILE", "PROGRAMDATA", "NUMBER_OF_PROCESSORS", "LANG", "HTTP_PROXY",
    "HTTPS_PROXY", "NO_PROXY",
];

/// Prépare une commande du module : environnement réduit, pas de fenêtre sous Windows.
pub(super) fn clean(cmd: &mut std::process::Command, module: &Path) {
    let kept: Vec<_> = std::env::vars_os().filter(|(k, _)| k.to_str().is_some_and(|k| KEEP_ENV.contains(&k.to_ascii_uppercase().as_str()))).collect();
    cmd.env_clear().envs(kept);
    // Tout reste dans le dossier du module, et uv ne lit la configuration de personne.
    cmd.env("UV_CACHE_DIR", module.join("cache")).env("UV_PYTHON_INSTALL_DIR", module.join("python")).env("UV_NO_CONFIG", "1").env("UV_NO_PROGRESS", "1");
    cmd.env("UV_PYTHON_PREFERENCE", "only-managed").env("HOME", module);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
}

impl Process {
    /// Lance l'hôte et lui donne ses données (`init`). Les événements arrivent par le canal rendu,
    /// qui se ferme quand le processus s'arrête.
    pub fn start(module: &Path, python: &Path, init: &Value) -> Result<(Process, mpsc::UnboundedReceiver<Value>)> {
        let script = module.join("host.py");
        if std::fs::read_to_string(&script).ok().as_deref() != Some(HOST) {
            std::fs::write(&script, HOST).with_context(|| format!("écriture de {}", script.display()))?;
        }
        let mut cmd = std::process::Command::new(python);
        clean(&mut cmd, module);
        // -I : ni dossier courant ni variables PYTHON* ; les bibliothèques viennent du module seul.
        cmd.args(["-I", "-X", "utf8"]).arg(&script).env("UV_PYTHON_DOWNLOADS", "never").current_dir(module);
        let mut child = Command::from(cmd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().context("lancement de Python")?;
        let mut stdin = child.stdin.take().context("entrée de l'hôte")?;
        let stdout = child.stdout.take().context("sortie de l'hôte")?;
        let stderr = child.stderr.take().context("messages de l'hôte")?;

        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let _ = tx.send(init.to_string());
        tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        let errors: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let kept = errors.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).split(b'\n');
            while let Ok(Some(line)) = lines.next_segment().await {
                let line = String::from_utf8_lossy(&line).trim_end().to_string();
                tracing::debug!(target: "homesmart::integrations", "{line}");
                let mut k = kept.lock().unwrap();
                if k.len() == ERRORS_KEPT {
                    k.pop_front();
                }
                k.push_back(line);
            }
        });

        let pending: Pending = Arc::default();
        let answers = pending.clone();
        let (events, heard) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).split(b'\n');
            while let Ok(Some(line)) = lines.next_segment().await {
                let Ok(mut m) = serde_json::from_slice::<Value>(&line) else { continue };
                if m.get("event").is_some() {
                    if events.send(m).is_err() {
                        break;
                    }
                    continue;
                }
                let Some(tx) = m.get("id").and_then(Value::as_u64).and_then(|id| answers.lock().unwrap().remove(&id)) else { continue };
                let _ = tx.send(match m.get("error").and_then(Value::as_str) {
                    Some(e) => Err(e.to_string()),
                    None => Ok(m["ok"].take()),
                });
            }
            // Processus terminé : personne ne répondra plus.
            answers.lock().unwrap().clear();
        });
        Ok((Process { tx, pending, next: AtomicU64::new(1), child: tokio::sync::Mutex::new(child), errors }, heard))
    }

    pub async fn call(&self, cmd: &str, args: Value, within: Duration) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut m = args;
        m["id"] = json!(id);
        m["cmd"] = json!(cmd);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if self.tx.send(m.to_string()).is_err() {
            self.pending.lock().unwrap().remove(&id);
            bail!("le module des intégrations s'est arrêté");
        }
        match tokio::time::timeout(within, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(anyhow!(e)),
            Ok(Err(_)) => bail!("le module des intégrations s'est arrêté"),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                bail!("l'intégration n'a pas répondu à temps")
            }
        }
    }

    /// Demande l'arrêt et l'attend ; coupe le processus s'il tarde.
    pub async fn stop(&self) {
        let _ = self.tx.send(json!({ "cmd": "stop" }).to_string());
        let mut child = self.child.lock().await;
        if tokio::time::timeout(STOP_WITHIN, child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }

    /// Dernière erreur écrite par l'hôte, pour dire pourquoi il s'est arrêté.
    pub fn last_error(&self) -> Option<String> {
        let k = self.errors.lock().unwrap();
        k.iter().rev().find(|l| !l.trim().is_empty() && !l.starts_with(' ')).cloned()
    }
}

impl Link {
    /// `args` : un objet JSON.
    pub async fn call(&self, cmd: &str, args: Value, within: Duration) -> Result<Value> {
        match self {
            Link::Process(p) => p.call(cmd, args, within).await,
            Link::Sim(s) => s.call(cmd, args).await,
        }
    }

    pub fn last_error(&self) -> Option<String> {
        match self {
            Link::Process(p) => p.last_error(),
            Link::Sim(_) => None,
        }
    }

    pub async fn stop(&self) {
        match self {
            Link::Process(p) => p.stop().await,
            Link::Sim(s) => s.stop(),
        }
    }
}
