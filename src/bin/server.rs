//! `homesmart-server` : le serveur HomeSmart, sans fenêtre (Linux de préférence, Windows possible).
//!
//! Il pilote les appareils, les caméras et l'IA, garde le journal et les secrets, et ne parle
//! qu'en HTTPS. Le client de bureau (`homesmart`) et la page web (`https://…:8130/admin`) s'y
//! connectent avec un compte (admin / admin au départ : à changer).
//!
//! Service Linux : `deploy/linux/install.sh` (utilisateur dédié, dossiers, clé du service, unité
//! systemd durcie). Voir `docs/SERVER.md`.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use homesmart::server::{ServerPaths, ServerSettings};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "homesmart-server", version, about = "Serveur HomeSmart : appareils, caméras et IA en local, accès HTTPS avec comptes")]
struct Args {
    /// Dossier des données (configuration, secrets, comptes, certificat, modèles d'IA).
    /// Linux (service) : /var/lib/homesmart. Par défaut : celui de l'utilisateur.
    #[arg(long, global = true, env = "HOMESMART_DATA")]
    data: Option<PathBuf>,
    /// Réglages du serveur (server.json). Linux (service) : /etc/homesmart/server.json.
    #[arg(long, global = true, env = "HOMESMART_SETTINGS")]
    settings: Option<PathBuf>,
    /// Dossier du journal des connexions. Linux (service) : /var/log/homesmart.
    #[arg(long, global = true, env = "HOMESMART_LOGS")]
    logs: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Lance le serveur (par défaut).
    Run {
        /// Appareils et caméras simulés (essais, démonstration).
        #[arg(long)]
        demo: bool,
        /// Adresse d'écoute, à la place de celle des réglages (ex. 127.0.0.1:8130).
        #[arg(long)]
        listen: Vec<String>,
    },
    /// Remet le compte administrateur à admin / admin (identifiant ou mot de passe perdu).
    /// Ferme ses sessions. À lancer sur la machine du serveur, avec le compte du service.
    ResetAdmin,
    /// Affiche l'empreinte du certificat, à comparer à celle que montre le client à la première
    /// connexion.
    Fingerprint,
    /// Prépare le déménagement vers un autre serveur : un seul fichier, chiffré par une phrase
    /// secrète, avec la configuration, les clés, l'énergie, le journal et les visages.
    Export {
        /// Fichier à écrire.
        out: PathBuf,
    },
    /// Installe un fichier `export` sur ce serveur (les secrets sont rechiffrés ici).
    Import {
        file: PathBuf,
        /// Remplace la configuration existante.
        #[arg(long)]
        force: bool,
    },
    /// Mises à jour par les releases signées.
    Update {
        #[command(subcommand)]
        cmd: UpdateCmd,
    },
}

#[derive(Subcommand)]
enum UpdateCmd {
    /// Regarde la dernière release (signature vérifiée) et la compare à ce programme.
    Check,
    /// Installe la dernière release (root ; c'est ce que fait le service homesmart-update, ou
    /// `sudo homesmart-admin update`). Garde l'ancienne version et la remet si la nouvelle ne tient pas.
    Apply,
}

fn paths(args: &Args) -> ServerPaths {
    let mut p = ServerPaths::user_default();
    if let Some(d) = &args.data {
        p.data = d.clone();
        p.settings = d.join("server.json");
        p.logs = d.clone();
    }
    if let Some(s) = &args.settings {
        p.settings = s.clone();
    }
    if let Some(l) = &args.logs {
        p.logs = l.clone();
    }
    p
}

/// Dossier de données explicite : tout y est rangé (configuration, modèles, captures, exports),
/// rien dans le dossier personnel du compte du service.
fn use_data_dir(dir: &std::path::Path) {
    let set = |k: &str, v: PathBuf| {
        if std::env::var_os(k).is_none_or(|x| x.is_empty()) {
            std::env::set_var(k, v);
        }
    };
    set("HOMESMART_CONFIG", dir.join("homesmart.json"));
    set("HOMESMART_MODELS", dir.join("models"));
    set("HOMESMART_INTEGRATIONS", dir.join("homeassistant"));
    set("HOMESMART_CAPTURES", dir.join("captures"));
    set("HOMESMART_RECORDINGS", dir.join("recordings"));
    set("HOMESMART_FOOTAGE", dir.join("footage"));
}

fn passphrase(confirm: bool) -> Result<String> {
    if let Ok(p) = std::env::var("HOMESMART_TRANSFER_PASSPHRASE") {
        return Ok(p);
    }
    let p = rpassword::prompt_password("Phrase secrète du transfert : ").context("saisie de la phrase secrète")?;
    if confirm && rpassword::prompt_password("Encore une fois : ")? != p {
        bail!("les deux saisies diffèrent");
    }
    Ok(p)
}

fn main() -> Result<()> {
    let args = Args::parse();
    // rustls recopie au journal chaque nom invalide demandé par un visiteur, jusqu'à 64 Ko, sans compte :
    // de quoi en chasser tout le reste.
    let wanted = std::env::var("RUST_LOG").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "info".into());
    let wanted = if wanted.contains("rustls") { wanted } else { format!("{wanted},rustls=error") };
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_new(&wanted).unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,rustls=error")))
        .with_target(false)
        .init();
    let paths = paths(&args);
    // Mises à jour : rien à préparer dans le dossier de données (root ne doit rien y créer).
    if let Some(Cmd::Update { cmd }) = &args.command {
        return update(cmd, &paths);
    }
    if args.data.is_some() {
        use_data_dir(&paths.data);
    }
    std::fs::create_dir_all(&paths.data).with_context(|| format!("dossier de données {}", paths.data.display()))?;
    let config_path = homesmart::config::default_path();
    match args.command.unwrap_or(Cmd::Run { demo: false, listen: Vec::new() }) {
        Cmd::ResetAdmin => {
            let _lock = paths.lock()?;
            let log = homesmart::server::connlog::ConnLog::open(Some(paths.connections_log()));
            homesmart::server::auth::reset_admin(&paths.accounts(), &log)?;
            homesmart::journal::append_to_file(
                &config_path.with_file_name("journal.jsonl"),
                &homesmart::journal::Entry::new(homesmart::hub::Level::Warning, homesmart::hub::Source::Security, "", "", "Identifiants remis à admin / admin depuis la machine du serveur (homesmart-server reset-admin) : toutes les sessions de l'administrateur sont fermées"),
            );
            println!("Compte administrateur remis à admin / admin. Change-le dès la prochaine connexion.");
            Ok(())
        }
        Cmd::Fingerprint => {
            let settings = ServerSettings::effective(&paths)?;
            println!("{}", homesmart::server::tls::fingerprint_of(&settings.tls, &paths.data)?);
            Ok(())
        }
        Cmd::Export { out } => {
            let p = passphrase(true)?;
            let n = homesmart::server::transfer::export(&config_path, &out, &p)?;
            println!("Données de {} rangées dans {} ({n} secret(s)), chiffrées par ta phrase secrète.", config_path.display(), out.display());
            let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            println!("Sur le nouveau serveur Linux : sudo homesmart-admin import /tmp/{name} (docs/SERVER.md, « Moving from the Windows PC »)");
            Ok(())
        }
        Cmd::Import { file, force } => {
            let _lock = paths.lock()?;
            let p = passphrase(false)?;
            let n = homesmart::server::transfer::import(&file, &config_path, &p, force)?;
            println!("Configuration installée dans {} ({n} secret(s) rechiffré(s) sur cette machine).", config_path.display());
            Ok(())
        }
        Cmd::Run { demo, listen } => run(paths, config_path, demo, listen),
        Cmd::Update { .. } => unreachable!("traité plus haut"),
    }
}

fn update(cmd: &UpdateCmd, paths: &ServerPaths) -> Result<()> {
    use homesmart::update as release;
    match cmd {
        UpdateCmd::Check => {
            let m = release::fetch_manifest(&release::Source::from_env())?;
            println!("Installée : {} ; dernière release : {} ({}), signature valide.", release::CURRENT, m.version, m.published);
            if m.is_newer() {
                println!("Une version plus récente existe : {}", m.page());
                match homesmart::server::update::how() {
                    homesmart::server::update::How::Page => println!("Pour l'installer : sudo homesmart-admin update (ou depuis la page d'administration, section Serveur)."),
                    h => println!("Pour l'installer : {}.", homesmart::server::update::not_from_page(h)),
                }
            } else {
                println!("À jour.");
            }
            Ok(())
        }
        UpdateCmd::Apply => {
            #[cfg(target_os = "linux")]
            {
                let a = homesmart::server::update::apply(&paths.data)?;
                println!("{}", a.message);
                if !a.ok {
                    bail!("mise à jour non installée : {}", a.message);
                }
                Ok(())
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = paths;
                bail!("sous Windows, le serveur se met à jour avec le client de bureau HomeSmart")
            }
        }
    }
}

fn run(paths: ServerPaths, config_path: PathBuf, demo: bool, listen: Vec<String>) -> Result<()> {
    let _lock = paths.lock()?;
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        // Écouté dès maintenant : un certificat renouvelé pendant le démarrage arrêterait le serveur.
        let hangups = hangups()?;
        let mut settings = ServerSettings::effective(&paths)?;
        if !listen.is_empty() {
            settings.listen = listen;
        }
        let config_path = if demo { homesmart::demo::prepare().await? } else { config_path };
        // Une seule instance sur les vrais appareils (ils refusent souvent une deuxième connexion).
        let _instance = if demo { None } else { homesmart::instance::acquire() };
        if !demo && _instance.is_none() {
            tracing::warn!("{}", homesmart::instance::ALREADY_RUNNING);
        }
        let hub = homesmart::hub::Hub::new(config_path).context("configuration du hub")?;
        if demo {
            homesmart::demo::seed_energy(&hub);
            hub.set_fast_detection(true);
        }
        hub.start(true);
        if demo {
            homesmart::demo::seed_schedules(&hub);
            if std::env::var_os("HOMESMART_DEMO_PANNES").is_some() {
                tokio::spawn(homesmart::demo::incidents(hub.clone()));
            }
        }
        let server = homesmart::server::Server::new(hub.clone(), settings, paths, demo)?;
        if !demo {
            tokio::spawn(homesmart::server::update::watch(server.clone()));
        }
        let info = server.security_info();
        println!("HomeSmart {} : https://{} — empreinte du certificat {}", info.version, info.listen.join(", https://"), info.fingerprint);
        if info.default_credentials {
            println!("ATTENTION : identifiants par défaut admin / admin encore en service ; change-les depuis le client ou https://…/admin");
        }
        tokio::spawn(signals(hangups, server.clone()));
        let serve = server.clone();
        tokio::select! {
            r = serve.serve() => {
                hub.shutdown_all().await;
                r
            }
            _ = shutdown_signal() => {
                hub.shutdown_all().await;
                Ok(())
            }
        }
    })
}

#[cfg(unix)]
type Hangups = tokio::signal::unix::Signal;
#[cfg(not(unix))]
type Hangups = ();

#[cfg(unix)]
fn hangups() -> Result<Hangups> {
    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).context("SIGHUP")
}
#[cfg(not(unix))]
fn hangups() -> Result<Hangups> {
    Ok(())
}

/// SIGHUP : relire le certificat (renouvellement Let's Encrypt).
#[cfg(unix)]
async fn signals(mut hangups: Hangups, server: std::sync::Arc<homesmart::server::Server>) {
    while hangups.recv().await.is_some() {
        server.reload_certificate();
    }
}
#[cfg(not(unix))]
async fn signals(_: Hangups, _: std::sync::Arc<homesmart::server::Server>) {}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
