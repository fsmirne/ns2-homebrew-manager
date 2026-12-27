use crate::models::{AppConfig, CatalogApp, InstalledApp, LibraryState, ProgressEvent};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use tokio::sync::broadcast;
use zip::ZipArchive;

/// Root directory where Switch 2 SD layout is stored.
/// In normal mode: `<library_dir>/sd`.
/// In Direct SD mode (when `sd_target_dir` is set): `<sd_target_dir>`.
pub fn active_sd_root(library_dir: &Path, cfg: &AppConfig) -> PathBuf {
    if cfg.direct_sd_mode && !cfg.sd_target_dir.trim().is_empty() {
        PathBuf::from(cfg.sd_target_dir.trim())
    } else {
        library_dir.join("sd")
    }
}

pub fn state_path(library_dir: &Path) -> PathBuf {
    library_dir.join("state.json")
}

pub fn load_state(library_dir: &Path) -> Result<LibraryState> {
    let path = state_path(library_dir);
    if !path.exists() {
        return Ok(LibraryState::default());
    }
    let raw = fs::read_to_string(&path)?;
    let state: LibraryState = serde_json::from_str(&raw)?;
    Ok(state)
}

pub fn save_state(library_dir: &Path, state: &LibraryState) -> Result<()> {
    fs::create_dir_all(library_dir)?;
    let path = state_path(library_dir);
    let tmp = library_dir.join("state.json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(state)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

fn emit(tx: &broadcast::Sender<ProgressEvent>, kind: &str, msg: impl Into<String>) {
    let _ = tx.send(ProgressEvent {
        kind: kind.to_string(),
        message: msg.into(),
        current: None,
        total: None,
    });
}

fn sanitize_rel_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn rel_to_unix_string(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Download a catalog app, verify SHA-256 (if provided), install into `sd_root`,
/// and update `LibraryState`.
pub async fn install_catalog_app(
    client: &reqwest::Client,
    library_dir: &Path,
    sd_root: &Path,
    app: &CatalogApp,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<InstalledApp> {
    emit(tx, "install", format!("Downloading {} ({})...", app.name, app.version));

    let downloads_dir = library_dir.join("downloads");
    fs::create_dir_all(&downloads_dir)?;
    let safe_filename = Path::new(&app.filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin");
    let tmp_file = downloads_dir.join(format!("{}_{}.part", app.id, safe_filename));

    let resp = client
        .get(&app.url)
        .header("User-Agent", "ns2-homebrew-manager/0.1")
        .send()
        .await
        .with_context(|| format!("Failed to download {}", app.url))?
        .error_for_status()
        .with_context(|| format!("HTTP error downloading {}", app.url))?;

    let mut file = File::create(&tmp_file)?;
    let mut hasher = Sha256::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        hasher.update(&bytes);
        file.write_all(&bytes)?;
    }
    file.flush()?;
    drop(file);

    let computed_sha = hex::encode(hasher.finalize());
    if !app.checksum.is_empty() && !app.checksum.eq_ignore_ascii_case(&computed_sha) {
        let _ = fs::remove_file(&tmp_file);
        return Err(anyhow!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            app.name,
            app.checksum,
            computed_sha
        ));
    }

    emit(tx, "install", format!("Installing {} into SD library...", app.name));

    let mut state = load_state(library_dir)?;
    let mut prev_files: HashSet<String> = state
        .installed
        .get(&app.id)
        .map(|a| a.files.iter().cloned().collect())
        .unwrap_or_default();

    // Auto-replace any mutually exclusive installed variant (e.g. kaiHEN vs kaiHEN fork)
    if !app.exclusive_group.is_empty() {
        let conflicting_ids: Vec<String> = state
            .installed
            .values()
            .filter(|other| other.id != app.id && other.exclusive_group == app.exclusive_group)
            .map(|other| other.id.clone())
            .collect();
        for cid in conflicting_ids {
            if let Some(removed) = state.installed.remove(&cid) {
                emit(
                    tx,
                    "install",
                    format!("Replacing conflicting package {} with {}...", removed.name, app.name),
                );
                for f in removed.files {
                    prev_files.insert(f);
                }
            }
        }
    }

    let installed_files = install_artifact_to_sd(
        &tmp_file,
        safe_filename,
        &app.id,
        &app.install_type,
        sd_root,
    )?;

    let _ = fs::remove_file(&tmp_file);

    // Clean up any obsolete files from a previous version or replaced variant,
    // while preserving any file still owned by another installed app.
    let new_set: HashSet<String> = installed_files.iter().cloned().collect();
    let other_owned: HashSet<String> = state
        .installed
        .iter()
        .filter(|(id, _)| id.as_str() != app.id.as_str())
        .flat_map(|(_, a)| a.files.iter().cloned())
        .collect();
    for old_rel in prev_files.difference(&new_set) {
        if other_owned.contains(old_rel) {
            continue;
        }
        let old_abs = sd_root.join(old_rel);
        let _ = fs::remove_file(&old_abs);
        let mut cur = old_abs.parent();
        while let Some(dir) = cur {
            if dir == sd_root {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            cur = dir.parent();
        }
        if !state.deleted_files.contains(old_rel) {
            state.deleted_files.push(old_rel.clone());
        }
    }
    // Remove newly installed files from deleted_files tombstone list
    state.deleted_files.retain(|f| !new_set.contains(f));

    let record = InstalledApp {
        id: app.id.clone(),
        name: app.name.clone(),
        version: app.version.clone(),
        last_update: app.last_update.clone(),
        category: app.category.clone(),
        author: app.author.clone(),
        description: app.description.clone(),
        filename: safe_filename.to_string(),
        checksum: computed_sha,
        icon_url: app.icon_url.clone(),
        source: app.source.clone(),
        source_id: app.source_id.clone(),
        install_type: app.install_type.clone(),
        exclusive_group: app.exclusive_group.clone(),
        is_prerelease: app.is_prerelease,
        installed_at: Utc::now().to_rfc3339(),
        files: installed_files,
    };

    state.installed.insert(app.id.clone(), record.clone());
    save_state(library_dir, &state)?;

    emit(
        tx,
        "install_done",
        format!("Installed {} {} ({} files)", record.name, record.version, record.files.len()),
    );
    Ok(record)
}

/// Install a locally uploaded `.nro` or `.zip` file into `sd_root`.
pub fn install_local_upload(
    library_dir: &Path,
    sd_root: &Path,
    filename: &str,
    data: &[u8],
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<InstalledApp> {
    let safe_name = Path::new(filename)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("Invalid filename"))?;

    let stem = Path::new(safe_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("local-homebrew");
    let id: String = stem
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let id = if id.is_empty() { "local-app".to_string() } else { format!("local-{}", id) };

    let mut hasher = Sha256::new();
    hasher.update(data);
    let checksum = hex::encode(hasher.finalize());

    let downloads_dir = library_dir.join("downloads");
    fs::create_dir_all(&downloads_dir)?;
    let tmp_file = downloads_dir.join(format!("upload_{}", safe_name));
    fs::write(&tmp_file, data)?;

    let install_type = if safe_name.to_lowercase().ends_with(".zip") {
        "zip_auto"
    } else {
        "nro"
    };

    let files = install_artifact_to_sd(&tmp_file, safe_name, &id, install_type, sd_root)?;
    let _ = fs::remove_file(&tmp_file);

    let mut state = load_state(library_dir)?;
    let new_set: HashSet<String> = files.iter().cloned().collect();
    state.deleted_files.retain(|f| !new_set.contains(f));

    let record = InstalledApp {
        id: id.clone(),
        name: stem.to_string(),
        version: "local".to_string(),
        last_update: Utc::now().format("%Y-%m-%d").to_string(),
        category: "Local Import".to_string(),
        author: "Local".to_string(),
        description: format!("Imported locally from {}", safe_name),
        filename: safe_name.to_string(),
        checksum,
        icon_url: String::new(),
        source: String::new(),
        source_id: "local".to_string(),
        install_type: install_type.to_string(),
        exclusive_group: String::new(),
        is_prerelease: false,
        installed_at: Utc::now().to_rfc3339(),
        files,
    };

    state.installed.insert(id, record.clone());
    save_state(library_dir, &state)?;
    emit(tx, "install_done", format!("Imported {} ({} files)", record.name, record.files.len()));
    Ok(record)
}

pub fn uninstall_app(
    library_dir: &Path,
    sd_root: &Path,
    app_id: &str,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<()> {
    let mut state = load_state(library_dir)?;
    let app = state
        .installed
        .remove(app_id)
        .ok_or_else(|| anyhow!("App '{}' is not installed", app_id))?;

    let still_owned: HashSet<String> = state
        .installed
        .values()
        .flat_map(|a| a.files.iter().cloned())
        .collect();

    for rel in &app.files {
        if still_owned.contains(rel) {
            continue;
        }
        let abs = sd_root.join(rel);
        if abs.exists() {
            let _ = fs::remove_file(&abs);
            // Clean up empty parent directories up to sd_root
            let mut cur = abs.parent();
            while let Some(dir) = cur {
                if dir == sd_root {
                    break;
                }
                if fs::remove_dir(dir).is_err() {
                    break;
                }
                cur = dir.parent();
            }
        }
        if !state.deleted_files.contains(rel) {
            state.deleted_files.push(rel.clone());
        }
    }

    save_state(library_dir, &state)?;
    emit(tx, "uninstall", format!("Uninstalled {}", app.name));
    Ok(())
}

/// Extracts a `.zip` or places an `.nro` into the proper Nintendo Switch 2 SD card hierarchy.
fn install_artifact_to_sd(
    artifact_path: &Path,
    filename: &str,
    app_id: &str,
    install_type: &str,
    sd_root: &Path,
) -> Result<Vec<String>> {
    fs::create_dir_all(sd_root)?;
    let lower = filename.to_lowercase();
    let mut installed_files = Vec::new();

    if lower.ends_with(".nro") || lower.ends_with(".ovl") {
        let rel = if lower.ends_with(".ovl") {
            PathBuf::from("switch").join(".overlays").join(filename)
        } else {
            PathBuf::from("switch").join(app_id).join(filename)
        };
        let dest = sd_root.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(artifact_path, &dest)?;
        installed_files.push(rel_to_unix_string(&rel));
        return Ok(installed_files);
    }

    if lower.ends_with(".zip") {
        let f = File::open(artifact_path)?;
        let mut archive = ZipArchive::new(f)?;

        let sd_root_markers = [
            "switch",
            "kaihen",
            "iz2s",
            "atmosphere",
            "bootloader",
            "config",
            "hbmenu.nro",
            "s2",
            "retroarch",
        ];
        let sd_container_names = ["sdcard", "sd", "sdmc", "microsd"];

        // Collect all sanitized file paths first so we can inspect archive layout cleanly
        let mut all_paths: Vec<PathBuf> = Vec::new();
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let Some(clean) = sanitize_rel_path(Path::new(entry.name())) else {
                continue;
            };
            let first_lower = clean
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if first_lower == "__macosx" || clean.file_name().and_then(|s| s.to_str()) == Some(".DS_Store") {
                continue;
            }
            all_paths.push(clean);
        }

        // 1. Check if the archive contains an explicit `sdcard/` (or `sd/`, `sdmc/`, `microsd/`) subtree
        //    (e.g. kaiHEN zips have `sdcard/kaihen/...` + `licenses/...`).
        //    If found, extract ONLY that subtree to sd_root and strip its prefix!
        let mut required_prefix: Option<PathBuf> = None;
        for p in &all_paths {
            let comps: Vec<String> = p
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect();
            if comps.len() >= 2 && sd_container_names.contains(&comps[0].to_lowercase().as_str()) {
                required_prefix = Some(PathBuf::from(&comps[0]));
                break;
            }
            if comps.len() >= 3 && sd_container_names.contains(&comps[1].to_lowercase().as_str()) {
                required_prefix = Some(PathBuf::from(&comps[0]).join(&comps[1]));
                break;
            }
        }

        let mut has_sd_root_layout = required_prefix.is_some() || install_type == "zip_sd_root";
        let mut strip_prefix: Option<PathBuf> = required_prefix.clone();

        if required_prefix.is_none() {
            let mut top_components: HashSet<String> = HashSet::new();
            for p in &all_paths {
                if let Some(first) = p.components().next() {
                    let s = first.as_os_str().to_string_lossy().to_string();
                    if sd_root_markers.contains(&s.to_lowercase().as_str()) {
                        has_sd_root_layout = true;
                    }
                    top_components.insert(s);
                }
            }

            // If all entries share a single wrapper folder (e.g. "MyApp-v1.0/switch/..."), strip it
            if !has_sd_root_layout && top_components.len() == 1 {
                let wrapper = top_components.into_iter().next().unwrap();
                for p in &all_paths {
                    if let Ok(rest) = p.strip_prefix(&wrapper) {
                        if let Some(first) = rest.components().next() {
                            let s = first.as_os_str().to_string_lossy().to_lowercase();
                            if sd_root_markers.contains(&s.as_str()) {
                                has_sd_root_layout = true;
                                strip_prefix = Some(PathBuf::from(&wrapper));
                                break;
                            }
                        }
                    }
                }
            }
        }

        let is_sd_root_clutter = |rel: &Path| -> bool {
            let Some(first) = rel.components().next() else {
                return true;
            };
            let first_lower = first.as_os_str().to_string_lossy().to_lowercase();
            // Never filter out known Switch directories
            if sd_root_markers.contains(&first_lower.as_str()) {
                return false;
            }
            // Skip top-level license/readme/doc folders and loose root .txt/.md files
            if first_lower.contains("license")
                || first_lower.contains("readme")
                || first_lower.contains("leia")
                || first_lower.contains("copying")
                || first_lower.contains("notice")
                || first_lower.contains("changelog")
                || first_lower == "docs"
            {
                return true;
            }
            // Standalone root text/markdown docs (not inside a folder)
            if rel.components().count() == 1
                && (first_lower.ends_with(".txt") || first_lower.ends_with(".md"))
            {
                return true;
            }
            false
        };

        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let Some(mut rel) = sanitize_rel_path(Path::new(entry.name())) else {
                continue;
            };
            let first_lower = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if first_lower == "__macosx" || rel.file_name().and_then(|s| s.to_str()) == Some(".DS_Store") {
                continue;
            }

            // If we found an `sdcard/` subtree, ignore everything outside it (e.g. `licenses/`)
            if let Some(ref req) = required_prefix {
                match rel.strip_prefix(req) {
                    Ok(stripped) => rel = stripped.to_path_buf(),
                    Err(_) => continue,
                }
            } else if let Some(ref prefix) = strip_prefix {
                if let Ok(stripped) = rel.strip_prefix(prefix) {
                    rel = stripped.to_path_buf();
                }
            }
            if rel.as_os_str().is_empty() {
                continue;
            }

            if has_sd_root_layout && is_sd_root_clutter(&rel) {
                continue;
            }

            let target_rel = if has_sd_root_layout {
                rel
            } else {
                PathBuf::from("switch").join(app_id).join(rel)
            };

            let dest = sd_root.join(&target_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&dest)?;
            io::copy(&mut entry, &mut out)?;
            installed_files.push(rel_to_unix_string(&target_rel));
        }

        return Ok(installed_files);
    }

    // Fallback: place into switch/<app_id>/
    let rel = PathBuf::from("switch").join(app_id).join(filename);
    let dest = sd_root.join(&rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(artifact_path, &dest)?;
    installed_files.push(rel_to_unix_string(&rel));
    Ok(installed_files)
}
