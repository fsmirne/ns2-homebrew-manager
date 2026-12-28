mod api;
mod catalog;
mod config;
mod library;
mod models;
mod mtp;
mod self_update;
mod sync_sd;

use anyhow::Result;
use clap::Parser;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch, Mutex, RwLock};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "ns2-hbmgr",
    version,
    about = "Nintendo Switch 2 Homebrew Manager — PC Library, SD Card & MTP Sync"
)]
struct Cli {
    /// Local PC directory to store the managed Switch 2 homebrew library & config
    #[arg(long, default_value = "./ns2_library")]
    library_dir: PathBuf,

    /// Optional mounted SD card root directory (e.g. E:\ or /Volumes/SWITCH2SD)
    #[arg(long)]
    sd_dir: Option<PathBuf>,

    /// Port to serve the local web dashboard on
    #[arg(long, default_value_t = 8085)]
    port: u16,

    /// Do not automatically open the browser on startup
    #[arg(long, default_value_t = false)]
    no_browser: bool,
}

fn clean_display_path(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", unc));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    p
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    self_update::cleanup_old_binary();
    std::fs::create_dir_all(&cli.library_dir)?;
    let library_dir = clean_display_path(
        std::fs::canonicalize(&cli.library_dir).unwrap_or(cli.library_dir),
    );

    let cfg = config::load_or_create_config(&library_dir, cli.sd_dir.as_deref())?;
    let auto_open = !cli.no_browser && cfg.auto_open_browser;

    let cached_cat = catalog::load_cached_or_bundled_catalog(&library_dir);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let (events_tx, _) = broadcast::channel(256);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let state = Arc::new(api::SharedState {
        library_dir: library_dir.clone(),
        config: RwLock::new(cfg),
        catalog_apps: RwLock::new(cached_cat.apps),
        catalog_updated_at: RwLock::new(cached_cat.updated_at),
        catalog_errors: RwLock::new(Vec::new()),
        self_update: RwLock::new(self_update::SelfUpdateInfo {
            current_version: self_update::current_version().to_string(),
            ..Default::default()
        }),
        self_update_lock: Mutex::new(()),
        client,
        events_tx,
        shutdown_tx,
        restart_target: Mutex::new(None),
    });

    // Background refresh of remote store catalogs on startup
    let bg_state = Arc::clone(&state);
    tokio::spawn(async move {
        let cfg = bg_state.config.read().await.clone();
        let res = catalog::fetch_all_catalogs(&bg_state.client, &cfg, &bg_state.library_dir).await;
        *bg_state.catalog_apps.write().await = res.apps;
        *bg_state.catalog_updated_at.write().await = res.updated_at;
        *bg_state.catalog_errors.write().await = res.errors;
    });

    // Background check for NS2 Homebrew Manager self-update
    let upd_state = Arc::clone(&state);
    tokio::spawn(async move {
        if let Ok(info) = self_update::check_latest_release(&upd_state.client).await {
            let mut slot = upd_state.self_update.write().await;
            if !slot.staged {
                let notify = info.available;
                let latest = info.latest_version.clone();
                *slot = info;
                drop(slot);
                if notify {
                    let _ = upd_state.events_tx.send(models::ProgressEvent {
                        kind: "self_update_available".to_string(),
                        message: format!("NS2 Homebrew Manager {} is available.", latest),
                        current: None,
                        total: None,
                    });
                }
            }
        }
    });

    let post_state = Arc::clone(&state);
    let app = api::build_router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], cli.port));
    let url = format!("http://127.0.0.1:{}", cli.port);

    tracing::info!("NS2 Homebrew Manager running at {}", url);
    tracing::info!("Library directory: {}", library_dir.display());

    let listener = bind_with_retry(addr).await?;
    if auto_open {
        let _ = open::that(&url);
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await?;

    if let Some(exe_path) = post_state.restart_target.lock().await.take() {
        tracing::info!("Restarting NS2 Homebrew Manager from {}", exe_path.display());
        self_update::spawn_replacement(&exe_path)?;
    }

    Ok(())
}

async fn bind_with_retry(addr: SocketAddr) -> Result<tokio::net::TcpListener> {
    let mut last_err = None;
    for attempt in 0..35 {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == ErrorKind::AddrInUse && attempt < 34 => {
                last_err = Some(e);
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(last_err
        .map(Into::into)
        .unwrap_or_else(|| anyhow::anyhow!("Failed to bind {}", addr)))
}
