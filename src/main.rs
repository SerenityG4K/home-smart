//! HomeSmart : le client de bureau (Windows / Linux). Il ne pilote rien lui-même : il se connecte
//! au serveur HomeSmart (`homesmart-server`) avec un compte, affiche la maison et envoie les
//! commandes. Aucun appareil, aucune clé ni aucun mot de passe d'appareil n'est gardé ici.

// Pas de console noire derrière la fenêtre sous Windows (en version optimisée).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;

use clap::Parser;
use homesmart::client::{Profile, Remote};

#[derive(Parser)]
#[command(name = "homesmart", version, about = "Client HomeSmart : la maison, depuis le serveur HomeSmart (HTTPS, avec un compte)")]
struct Args {
    /// Adresse du serveur, à la place de celle retenue (ex. https://192.168.1.10:8130).
    #[arg(long)]
    server: Option<String>,
    /// Démonstration : un serveur local avec des appareils simulés, connexion automatique.
    #[arg(long)]
    demo: bool,
    /// Démarre réduite (lancement automatique à l'ouverture de session).
    #[arg(long)]
    minimized: bool,
}

/// Port du serveur de démonstration (à part du vrai).
const DEMO_PORT: u16 = 8131;

/// Serveur de démonstration lancé par le client, arrêté avec lui.
struct DemoServer(std::process::Child);

impl Drop for DemoServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Dossier de données du serveur de démonstration (son certificat y est rangé).
fn demo_data_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("homesmart-demo-serveur")
}

fn start_demo_server() -> anyhow::Result<DemoServer> {
    let exe = std::env::current_exe()?.with_file_name(if cfg!(windows) { "homesmart-server.exe" } else { "homesmart-server" });
    let data = demo_data_dir();
    let _ = std::fs::remove_dir_all(&data);
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["run", "--demo", "--listen", &format!("127.0.0.1:{DEMO_PORT}"), "--data"]).arg(&data);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    let child = cmd.spawn().map_err(|e| anyhow::anyhow!("serveur de démonstration ({}) : {e}", exe.display()))?;
    Ok(DemoServer(child))
}

fn main() -> eframe::Result {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    // Le réseau tourne sur un runtime tokio en arrière-plan ; l'interface sur le fil principal.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime tokio");
    let _guard = rt.enter();

    let mut notice = None;
    let mut demo_server = None;
    let mut profile = if args.demo {
        // Profil à part : la démo n'oublie pas le vrai serveur ni sa session.
        let dir = std::env::temp_dir().join("homesmart-demo-client");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("HOMESMART_CLIENT_DIR", &dir);
        match start_demo_server() {
            Ok(s) => demo_server = Some(s),
            Err(e) => notice = Some(format!("{e:#}")),
        }
        Profile { server: format!("https://127.0.0.1:{DEMO_PORT}"), user: "admin".into(), remember: false, ..Profile::default() }
    } else {
        Profile::load()
    };
    if let Some(s) = args.server {
        profile.server = s;
    }
    let server = profile.server.clone();
    let remote = Remote::new(rt.handle().clone(), profile);
    if args.demo {
        remote.never_start_server();
        // Le certificat du serveur de démonstration, lu dans son dossier : accepté sans question.
        remote.allow_local_certificate(demo_data_dir().join("tls").join("cert.pem"));
        let _ = remote.login(&server, "admin", "admin", false);
    }

    // HOMESMART_SIZE=900x600 : taille de départ de la fenêtre (captures d'écran, essais de mise en page).
    let size = std::env::var("HOMESMART_SIZE")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.parse().ok()?, h.parse().ok()?])
        })
        .unwrap_or([1200.0, 780.0]);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("HomeSmart")
            .with_app_id("homesmart")
            .with_inner_size(size)
            .with_min_inner_size([780.0, 520.0])
            .with_icon(gui::theme::window_icon()),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let handle = rt.handle().clone();
    let demo = args.demo;
    let minimized = args.minimized;
    let r = eframe::run_native(
        "HomeSmart",
        options,
        Box::new(move |cc| Ok(Box::new(gui::App::new(cc, handle, remote, demo, notice, minimized)))),
    );
    drop(demo_server);
    r
}
