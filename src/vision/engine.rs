//! Moteur d'inférence : ONNX Runtime (crate `ort`), choisi à l'exécution.
//!
//! - **Windows** : DirectML d'abord, qui accélère sur toute carte graphique DirectX 12 (NVIDIA,
//!   AMD, Intel), sans rien installer ; s'il échoue (pas de carte compatible, pilote), repli sur
//!   le processeur.
//! - **Ailleurs** : le processeur (ONNX Runtime y est très bien optimisé), avec la bibliothèque de
//!   Microsoft, prise au premier usage (`models::runtime`) : le serveur démarre sans elle, sur
//!   n'importe quel processeur.
//!
//! Le réglage « processeur seulement » force le repli (machines où la carte graphique est prise).

use anyhow::{anyhow, Result};
use ort::environment::{Environment, EnvironmentBuilder};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// Où faire tourner les modèles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Accel {
    /// Carte graphique si possible, sinon processeur.
    #[default]
    Auto,
    /// Processeur seulement.
    Cpu,
}

/// Une session prête, et ce qui la fait tourner (pour l'affichage).
pub struct Loaded {
    pub session: Session,
    pub backend: &'static str,
}

#[cfg(windows)]
fn builder() -> Result<EnvironmentBuilder> {
    Ok(ort::init())
}

#[cfg(not(windows))]
fn builder() -> Result<EnvironmentBuilder> {
    let lib = super::models::runtime_library()?;
    ort::init_from(&lib).map_err(|e| anyhow!("{} : {e}", lib.display()))
}

/// Environnement ONNX Runtime du processus (créé une fois). Un échec n'est pas retenu : la
/// bibliothèque absente faute d'Internet se redemande au prochain essai.
fn environment() -> Result<&'static Environment> {
    static ENV: OnceLock<Environment> = OnceLock::new();
    static MAKING: Mutex<()> = Mutex::new(());
    let _one = MAKING.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(e) = ENV.get() {
        return Ok(e);
    }
    let env = builder().and_then(|b| Ok(b.build()?)).map_err(|e| anyhow!("ONNX Runtime indisponible : {e:#}"))?;
    Ok(ENV.get_or_init(|| env))
}

/// Fils de calcul par session sur processeur : la moitié des cœurs (plusieurs caméras et
/// l'interface tournent en même temps).
fn cpu_threads() -> usize {
    std::thread::available_parallelism().map(|n| (n.get() / 2).max(1)).unwrap_or(2)
}

/// Charge un modèle. `fixed` : dimensions dynamiques à fixer (ex. `("batch", 1)`) — DirectML
/// est bien plus rapide quand toutes les tailles sont connues d'avance.
pub fn load(path: &Path, accel: Accel, fixed: &[(&str, i64)]) -> Result<Loaded> {
    let env = environment()?;
    let err = |e: ort::Error<ort::session::builder::SessionBuilder>| anyhow!("{e}");
    #[cfg(windows)]
    if accel == Accel::Auto {
        let gpu = (|| -> Result<Session> {
            let mut b = Session::builder(env)?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(err)?
                // Avertissements de forme des modèles (ex. SFace, exporté avec un ancien outil) : sans intérêt ici.
                .with_log_level(ort::logging::LogLevel::Error)
                .map_err(err)?
                // DirectML n'accepte ni l'exécution parallèle ni les motifs mémoire.
                .with_parallel_execution(false)
                .map_err(err)?
                .with_memory_pattern(false)
                .map_err(err)?;
            for (name, size) in fixed {
                b = b.with_dimension_override(name, *size).map_err(err)?;
            }
            let mut b = b.with_execution_providers([ort::ep::DirectML::default().build().error_on_failure()]).map_err(err)?;
            Ok(b.commit_from_file(path)?)
        })();
        match gpu {
            Ok(session) => return Ok(Loaded { session, backend: "carte graphique (DirectML)" }),
            Err(e) => tracing::info!("DirectML indisponible pour {} ({e:#}) : processeur", path.display()),
        }
    }
    let _ = accel;
    let mut b = Session::builder(env)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(err)?
        // Avertissements de forme des modèles (ex. SFace, exporté avec un ancien outil) : sans intérêt ici.
        .with_log_level(ort::logging::LogLevel::Error)
        .map_err(err)?
        .with_intra_threads(cpu_threads())
        .map_err(err)?;
    for (name, size) in fixed {
        b = b.with_dimension_override(name, *size).map_err(err)?;
    }
    Ok(Loaded { session: b.commit_from_file(path)?, backend: "processeur" })
}

/// Entrées et sorties d'un modèle (nom et type), pour vérifier ce qu'on lui donne.
pub fn describe(session: &Session) -> String {
    let fmt = |o: &[ort::value::Outlet]| o.iter().map(|x| format!("{} {:?}", x.name(), x.dtype())).collect::<Vec<_>>().join(" ; ");
    format!("entrées : {} — sorties : {}", fmt(session.inputs()), fmt(session.outputs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Champ protobuf de longueur variable.
    fn field(n: u8, bytes: &[u8]) -> Vec<u8> {
        [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat()
    }

    /// Modèle ONNX minuscule : `y = x + x`, sur 4 nombres.
    fn tiny_model() -> Vec<u8> {
        let value = |name: &[u8]| {
            let shape = field(2, &field(1, &[1 << 3, 4]));
            let tensor = [vec![1 << 3, 1], shape].concat();
            [field(1, name), field(2, &field(1, &tensor))].concat()
        };
        let node = [field(1, b"x"), field(1, b"x"), field(2, b"y"), field(4, b"Add")].concat();
        let graph = [field(1, &node), field(2, b"g"), field(11, &value(b"x")), field(12, &value(b"y"))].concat();
        [vec![1 << 3, 8], field(7, &graph), field(8, &[2 << 3, 13])].concat()
    }

    /// Le moteur, en vrai. Hors de Windows, il télécharge la bibliothèque : lancé à part par le
    /// workflow des releases, aussi sur un processeur simulé sans AVX.
    #[test]
    #[cfg_attr(not(windows), ignore = "télécharge ONNX Runtime (11 Mo)")]
    fn engine_runs_a_model() {
        let path = std::env::temp_dir().join(format!("homesmart-moteur-{}.onnx", std::process::id()));
        std::fs::write(&path, tiny_model()).unwrap();
        let mut l = load(&path, Accel::Cpu, &[]).unwrap();
        let input = [1.0f32, 2.0, 3.0, -4.0];
        let out = l.session.run(ort::inputs!["x" => ort::value::TensorRef::from_array_view(([4usize], &input[..])).unwrap()]).unwrap();
        let (_, y) = out["y"].try_extract_tensor::<f32>().unwrap();
        assert_eq!(y, [2.0, 4.0, 6.0, -8.0]);
        let _ = std::fs::remove_file(path);
    }
}
