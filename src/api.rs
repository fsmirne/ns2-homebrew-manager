use crate::catalog;
use crate::config;
use crate::library;
use crate::models::{AppConfig, CatalogApp, ProgressEvent};
use crate::mtp;
use crate::self_update::{self, SelfUpdateInfo};
use crate::sync_sd;
use axum::{
    extract::{Multipart, Query, State},
    http::{header, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Json, Response,
    },
    routing::{get, post},
    Router,
};
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch, Mutex, RwLock};

const UI_HTML: &str = include_str!("../ui/index.html");
const UI_CSS: &str = include_str!("../ui/style.css");
const UI_JS: &str = include_str!("../ui/app.js");

pub struct SharedState {
    pub library_dir: PathBuf,
    pub config: RwLock<AppConfig>,
    pub catalog_apps: RwLock<Vec<CatalogApp>>,
    pub catalog_updated_at: RwLock<String>,
    pub catalog_errors: RwLock<Vec<String>>,
    pub self_update: RwLock<SelfUpdateInfo>,
    pub self_update_lock: Mutex<()>,
    pub client: reqwest::Client,
    pub events_tx: broadcast::Sender<ProgressEvent>,
    pub shutdown_tx: watch::Sender<bool>,
    pub restart_target: Mutex<Option<PathBuf>>,
}

pub fn build_router(state: Arc<SharedState>) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/style.css", get(serve_css))
        .route("/app.js", get(serve_js))
        .route("/api/status", get(api_status))
        .route("/api/catalog", get(api_catalog))
        .route("/api/catalog/refresh", post(api_catalog_refresh))
        .route("/api/installed", get(api_installed))
        .route("/api/install", post(api_install))
        .route("/api/update-all", post(api_update_all))
        .route("/api/uninstall", post(api_uninstall))
        .route("/api/upload", post(api_upload))
        .route("/api/drives", get(api_drives))
        .route("/api/sync/sd", post(api_sync_sd))
        .route("/api/mtp/devices", get(api_mtp_devices))
        .route("/api/mtp/browse", get(api_mtp_browse))
        .route("/api/sync/mtp", post(api_sync_mtp))
        .route("/api/config", get(api_get_config).post(api_save_config))
        .route("/api/self-update", post(api_self_update))
        .route("/api/restart", post(api_restart))
        .route("/api/events", get(api_events))
        .with_state(state)
}

async fn serve_index() -> Html<&'static str> {
    Html(UI_HTML)
}

async fn serve_css() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], UI_CSS).into_response()
}

async fn serve_js() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        UI_JS,
    )
        .into_response()
}

async fn api_status(State(st): State<Arc<SharedState>>) -> Json<serde_json::Value> {
    let cfg = st.config.read().await.clone();
    let sd_root = library::active_sd_root(&st.library_dir, &cfg);
    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let apps = st.catalog_apps.read().await;
    let enriched = catalog::enrich_catalog(&apps, &lib_state);
    let updates_count = enriched.iter().filter(|a| a.update_available).count();

    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "library_dir": st.library_dir.to_string_lossy(),
        "active_sd_root": sd_root.to_string_lossy(),
        "direct_sd_mode": cfg.direct_sd_mode,
        "sd_target_dir": cfg.sd_target_dir,
        "installed_count": lib_state.installed.len(),
        "catalog_count": apps.len(),
        "updates_available": updates_count,
        "catalog_updated_at": *st.catalog_updated_at.read().await,
        "catalog_errors": *st.catalog_errors.read().await,
        "self_update": *st.self_update.read().await,
    }))
}

async fn api_catalog(State(st): State<Arc<SharedState>>) -> Json<serde_json::Value> {
    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let apps = st.catalog_apps.read().await;
    let enriched = catalog::enrich_catalog(&apps, &lib_state);
    Json(json!({
        "updated_at": *st.catalog_updated_at.read().await,
        "errors": *st.catalog_errors.read().await,
        "apps": enriched,
    }))
}

async fn api_catalog_refresh(State(st): State<Arc<SharedState>>) -> Json<serde_json::Value> {
    let cfg = st.config.read().await.clone();
    let res = catalog::fetch_all_catalogs(&st.client, &cfg, &st.library_dir).await;
    *st.catalog_apps.write().await = res.apps.clone();
    *st.catalog_updated_at.write().await = res.updated_at.clone();
    *st.catalog_errors.write().await = res.errors.clone();

    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let enriched = catalog::enrich_catalog(&res.apps, &lib_state);
    Json(json!({
        "updated_at": res.updated_at,
        "errors": res.errors,
        "apps": enriched,
    }))
}

async fn api_installed(State(st): State<Arc<SharedState>>) -> Json<serde_json::Value> {
    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let mut list: Vec<_> = lib_state.installed.values().cloned().collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let mut dependents: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for app in &list {
        let deps = library::find_dependents(&app.id, &lib_state);
        if !deps.is_empty() {
            dependents.insert(app.id.clone(), deps);
        }
    }
    Json(json!({
        "apps": list,
        "deleted_files": lib_state.deleted_files,
        "dependents": dependents,
    }))
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct InstallReq {
    id: String,
    #[serde(default = "default_true")]
    install_dependencies: bool,
}

#[derive(Deserialize)]
struct UninstallReq {
    id: String,
    #[serde(default)]
    delete_user_data: bool,
}

async fn api_install(
    State(st): State<Arc<SharedState>>,
    Json(req): Json<InstallReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let (app, all_apps) = {
        let apps = st.catalog_apps.read().await;
        let found = apps.iter().find(|a| a.id == req.id).cloned();
        (found, apps.clone())
    };
    let app = app.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("App '{}' not found in catalog", req.id) })),
        )
    })?;

    let cfg = st.config.read().await.clone();
    let sd_root = library::active_sd_root(&st.library_dir, &cfg);

    let mut installed_deps: Vec<String> = Vec::new();
    let mut unresolved_deps: Vec<String> = Vec::new();
    if req.install_dependencies && !app.dependencies.is_empty() {
        let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
        let (deps_to_install, unresolved) =
            library::resolve_missing_dependencies(&app, &all_apps, &lib_state);
        unresolved_deps = unresolved;
        for dep in deps_to_install {
            let _ = st.events_tx.send(ProgressEvent {
                kind: "install".to_string(),
                message: format!("Installing dependency {} for {}...", dep.name, app.name),
                current: None,
                total: None,
            });
            match library::install_catalog_app(
                &st.client,
                &st.library_dir,
                &sd_root,
                &dep,
                &st.events_tx,
            )
            .await
            {
                Ok(rec) => installed_deps.push(rec.name),
                Err(e) => {
                    return Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "error": format!("Failed to install dependency {}: {}", dep.name, e)
                        })),
                    ));
                }
            }
        }
    }

    match library::install_catalog_app(&st.client, &st.library_dir, &sd_root, &app, &st.events_tx)
        .await
    {
        Ok(installed) => Ok(Json(json!({
            "ok": true,
            "app": installed,
            "installed_dependencies": installed_deps,
            "unresolved_dependencies": unresolved_deps,
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

async fn api_update_all(
    State(st): State<Arc<SharedState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let cfg = st.config.read().await.clone();
    let sd_root = library::active_sd_root(&st.library_dir, &cfg);
    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let to_update: Vec<CatalogApp> = {
        let apps = st.catalog_apps.read().await;
        catalog::enrich_catalog(&apps, &lib_state)
            .into_iter()
            .filter(|e| e.update_available)
            .map(|e| e.app)
            .collect()
    };

    let mut updated = Vec::new();
    let mut errors = Vec::new();
    for app in to_update {
        match library::install_catalog_app(
            &st.client,
            &st.library_dir,
            &sd_root,
            &app,
            &st.events_tx,
        )
        .await
        {
            Ok(rec) => updated.push(rec.id),
            Err(e) => errors.push(format!("{}: {}", app.name, e)),
        }
    }

    Ok(Json(json!({
        "ok": errors.is_empty(),
        "updated": updated,
        "errors": errors,
    })))
}

async fn api_uninstall(
    State(st): State<Arc<SharedState>>,
    Json(req): Json<UninstallReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let cfg = st.config.read().await.clone();
    let sd_root = library::active_sd_root(&st.library_dir, &cfg);

    match library::uninstall_app(
        &st.library_dir,
        &sd_root,
        &req.id,
        req.delete_user_data,
        &st.events_tx,
    ) {
        Ok(()) => Ok(Json(json!({ "ok": true }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

async fn api_upload(
    State(st): State<Arc<SharedState>>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let cfg = st.config.read().await.clone();
    let sd_root = library::active_sd_root(&st.library_dir, &cfg);

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
    })? {
        let filename = field.file_name().unwrap_or("homebrew.nro").to_string();
        let data = field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
        match library::install_local_upload(&st.library_dir, &sd_root, &filename, &data, &st.events_tx)
        {
            Ok(rec) => return Ok(Json(json!({ "ok": true, "app": rec }))),
            Err(e) => {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": e.to_string() })),
                ));
            }
        }
    }

    Err((
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": "No file provided" })),
    ))
}

async fn api_drives() -> Json<serde_json::Value> {
    let drives = tokio::task::spawn_blocking(sync_sd::detect_sd_drives)
        .await
        .unwrap_or_default();
    Json(json!({ "drives": drives }))
}

#[derive(Deserialize)]
struct SyncSdReq {
    target_dir: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    prune_uninstalled: Option<bool>,
}

async fn api_sync_sd(
    State(st): State<Arc<SharedState>>,
    Json(req): Json<SyncSdReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let cfg = st.config.read().await.clone();
    let sd_root = st.library_dir.join("sd");
    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let target = PathBuf::from(req.target_dir.trim());
    let prune = req.prune_uninstalled.unwrap_or(cfg.prune_uninstalled_on_sync);
    let tx = st.events_tx.clone();

    let res = tokio::task::spawn_blocking(move || {
        sync_sd::sync_to_sd_directory(&sd_root, &target, &lib_state, prune, req.dry_run, &tx)
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    match res {
        Ok(summary) => {
            if !req.dry_run && summary.errors.is_empty() && prune {
                if let Ok(mut s) = library::load_state(&st.library_dir) {
                    s.deleted_files.clear();
                    let _ = library::save_state(&st.library_dir, &s);
                }
            }
            Ok(Json(json!({ "ok": true, "summary": summary })))
        }
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

async fn api_mtp_devices() -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)>
{
    let res = tokio::task::spawn_blocking(mtp::list_devices)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    match res {
        Ok(devices) => Ok(Json(json!({ "devices": devices }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Deserialize)]
struct MtpBrowseQuery {
    device_id: String,
    parent_id: String,
}

async fn api_mtp_browse(
    Query(q): Query<MtpBrowseQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let res = tokio::task::spawn_blocking(move || mtp::list_children(&q.device_id, &q.parent_id))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    match res {
        Ok(entries) => Ok(Json(json!({ "entries": entries }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Deserialize)]
struct SyncMtpReq {
    device_id: String,
    storage_id: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    prune_uninstalled: Option<bool>,
}

async fn api_sync_mtp(
    State(st): State<Arc<SharedState>>,
    Json(req): Json<SyncMtpReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let cfg = st.config.read().await.clone();
    let sd_root = st.library_dir.join("sd");
    let lib_state = library::load_state(&st.library_dir).unwrap_or_default();
    let prune = req.prune_uninstalled.unwrap_or(cfg.prune_uninstalled_on_sync);
    let tx = st.events_tx.clone();

    let res = tokio::task::spawn_blocking(move || {
        mtp::sync_to_mtp(
            &req.device_id,
            &req.storage_id,
            &sd_root,
            &lib_state,
            prune,
            req.dry_run,
            &tx,
        )
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    match res {
        Ok(summary) => Ok(Json(json!({ "ok": true, "summary": summary }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

async fn api_get_config(State(st): State<Arc<SharedState>>) -> Json<AppConfig> {
    Json(st.config.read().await.clone())
}

async fn api_save_config(
    State(st): State<Arc<SharedState>>,
    Json(mut new_cfg): Json<AppConfig>,
) -> Result<Json<AppConfig>, (StatusCode, Json<serde_json::Value>)> {
    new_cfg.library_dir = st.library_dir.to_string_lossy().to_string();
    config::save_config(&st.library_dir, &new_cfg).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    *st.config.write().await = new_cfg.clone();
    Ok(Json(new_cfg))
}

async fn schedule_restart(st: &Arc<SharedState>, exe_override: Option<PathBuf>) -> Result<(), String> {
    let exe_path = match exe_override {
        Some(p) => p,
        None => self_update::resolve_current_exe_for_restart().map_err(|e| e.to_string())?,
    };
    *st.restart_target.lock().await = Some(exe_path);
    let shutdown_tx = st.shutdown_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = shutdown_tx.send(true);
    });
    Ok(())
}

async fn api_self_update(
    State(st): State<Arc<SharedState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let _guard = st.self_update_lock.try_lock().map_err(|_| {
        (
            StatusCode::CONFLICT,
            Json(json!({ "error": "Self-update is already in progress" })),
        )
    })?;

    {
        let current = st.self_update.read().await;
        if current.staged {
            let info = current.clone();
            drop(current);
            let restarting = schedule_restart(&st, None).await.is_ok();
            return Ok(Json(json!({
                "ok": true,
                "restarting": restarting,
                "restart_required": true,
                "self_update": info,
            })));
        }
    }

    match self_update::perform_self_update(&st.client, &st.events_tx).await {
        Ok((info, exe_path)) => {
            *st.self_update.write().await = info.clone();
            let restarting = schedule_restart(&st, Some(exe_path)).await.is_ok();
            Ok(Json(json!({
                "ok": true,
                "restarting": restarting,
                "restart_required": true,
                "self_update": info,
            })))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

async fn api_restart(
    State(st): State<Arc<SharedState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    schedule_restart(&st, None).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
    })?;
    Ok(Json(json!({
        "ok": true,
        "restarting": true,
    })))
}

async fn api_events(
    State(st): State<Arc<SharedState>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = st.events_tx.subscribe();
    let shutdown_rx = st.shutdown_tx.subscribe();
    let stream = stream::unfold((rx, shutdown_rx), |(mut rx, mut shutdown_rx)| async move {
        if *shutdown_rx.borrow() {
            return None;
        }
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return None;
                    }
                }
                msg = rx.recv() => {
                    match msg {
                        Ok(ev) => {
                            let data = serde_json::to_string(&ev).unwrap_or_default();
                            return Some((Ok(Event::default().data(data)), (rx, shutdown_rx)));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}
