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
        &app.install_dir,
        &app.release_notes,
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
    // Apply hpak required_deletions safely (excluding newly installed or still-owned files)
    let mut protected_owned = other_owned.clone();
    protected_owned.extend(new_set.iter().cloned());
    apply_safe_deletions(
        sd_root,
        &app.required_deletions,
        &protected_owned,
        &mut state.deleted_files,
    );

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
        hpak_id: app.hpak_id.clone(),
        dependencies: app.dependencies.clone(),
        required_deletions: app.required_deletions.clone(),
        user_deletions: app.user_deletions.clone(),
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

    let files = install_artifact_to_sd(&tmp_file, safe_name, &id, install_type, "", "", sd_root)?;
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
        hpak_id: String::new(),
        dependencies: std::collections::HashMap::new(),
        required_deletions: Vec::new(),
        user_deletions: Vec::new(),
    };

    state.installed.insert(id, record.clone());
    save_state(library_dir, &state)?;
    emit(tx, "install_done", format!("Imported {} ({} files)", record.name, record.files.len()));
    Ok(record)
}

/// Enforces hpak-compatible deletion protection rules so a misconfigured package
/// can never delete critical Switch 2 SD card directories or system files.
pub fn is_safe_deletion_path(rel: &str) -> bool {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains(':') {
        return false;
    }
    let clean = trimmed.trim_matches('/');
    if clean.is_empty() {
        return false;
    }
    let parts: Vec<String> = clean.split('/').map(|s| s.to_ascii_lowercase()).collect();
    if parts.iter().any(|p| p.is_empty() || p == "." || p == "..") {
        return false;
    }
    let lower = parts.join("/");
    let protected_exact = [
        "switch",
        "config",
        "hbmenu.nro",
        "kaihen",
        "kaihen/bin",
        "kaihen/lib",
        "kaihen/plugins",
        "kaihen/system.json",
        "nintendo",
        "packages",
        "emummc",
        "atmosphere",
        "bootloader",
        "switch/hpak",
        "switch/hpak.nro",
    ];
    if protected_exact.contains(&lower.as_str()) {
        return false;
    }
    if parts[0] == "nintendo" || parts[0] == "packages" || parts[0] == "emummc" {
        return false;
    }
    if lower.starts_with("switch/hpak/") {
        return false;
    }
    if parts[0] == "kaihen" {
        // Only allow exact files/subtrees inside kaihen/lib/ or kaihen/plugins/
        return parts.len() >= 3 && (parts[1] == "lib" || parts[1] == "plugins");
    }
    true
}

fn apply_safe_deletions(
    sd_root: &Path,
    paths: &[String],
    still_owned: &HashSet<String>,
    deleted_files: &mut Vec<String>,
) {
    for raw in paths {
        let rel = raw.trim().trim_matches('/').to_string();
        if !is_safe_deletion_path(&rel) || still_owned.contains(&rel) {
            continue;
        }
        let abs = sd_root.join(&rel);
        if abs.is_file() {
            let _ = fs::remove_file(&abs);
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
            if !deleted_files.contains(&rel) {
                deleted_files.push(rel);
            }
        } else if abs.is_dir() {
            let mut sub_files: Vec<PathBuf> = Vec::new();
            for entry in walkdir::WalkDir::new(&abs).into_iter().flatten() {
                if entry.file_type().is_file() {
                    sub_files.push(entry.into_path());
                }
            }
            for fpath in sub_files {
                if let Ok(sub_rel) = fpath.strip_prefix(sd_root) {
                    let unix_rel = rel_to_unix_string(sub_rel);
                    if still_owned.contains(&unix_rel) || !is_safe_deletion_path(&unix_rel) {
                        continue;
                    }
                    let _ = fs::remove_file(&fpath);
                    if !deleted_files.contains(&unix_rel) {
                        deleted_files.push(unix_rel);
                    }
                }
            }
            // Remove empty directories bottom-up
            let mut dirs: Vec<PathBuf> = walkdir::WalkDir::new(&abs)
                .into_iter()
                .flatten()
                .filter(|e| e.file_type().is_dir())
                .map(|e| e.into_path())
                .collect();
            dirs.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
            for d in dirs {
                if d != sd_root {
                    let _ = fs::remove_dir(&d);
                }
            }
        } else if !deleted_files.contains(&rel) && Path::new(&rel).extension().is_some() {
            // File may exist on the Switch 2 SD card even if not present locally
            deleted_files.push(rel);
        }
    }
}

fn is_dep_installed(dep_key: &str, state: &LibraryState) -> bool {
    let needle = dep_key.trim().to_ascii_lowercase();
    state.installed.values().any(|inst| {
        inst.id.eq_ignore_ascii_case(&needle)
            || (!inst.hpak_id.is_empty() && inst.hpak_id.eq_ignore_ascii_case(&needle))
    })
}

fn find_catalog_by_dep<'a>(dep_key: &str, catalog: &'a [CatalogApp]) -> Option<&'a CatalogApp> {
    let needle = dep_key.trim().to_ascii_lowercase();
    catalog
        .iter()
        .find(|a| !a.is_prerelease && a.id.eq_ignore_ascii_case(&needle))
        .or_else(|| {
            catalog
                .iter()
                .find(|a| !a.is_prerelease && !a.hpak_id.is_empty() && a.hpak_id.eq_ignore_ascii_case(&needle))
        })
        .or_else(|| {
            catalog
                .iter()
                .find(|a| a.id.eq_ignore_ascii_case(&needle) || a.hpak_id.eq_ignore_ascii_case(&needle))
        })
}

/// Recursively resolves missing dependencies in topological order (dependencies first).
pub fn resolve_missing_dependencies(
    target: &CatalogApp,
    catalog: &[CatalogApp],
    state: &LibraryState,
) -> (Vec<CatalogApp>, Vec<String>) {
    let mut ordered: Vec<CatalogApp> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut visiting: HashSet<String> = HashSet::new();
    let mut added: HashSet<String> = HashSet::new();

    fn dfs(
        app: &CatalogApp,
        catalog: &[CatalogApp],
        state: &LibraryState,
        visiting: &mut HashSet<String>,
        added: &mut HashSet<String>,
        ordered: &mut Vec<CatalogApp>,
        unresolved: &mut Vec<String>,
    ) {
        let self_key = app.id.to_ascii_lowercase();
        if !visiting.insert(self_key.clone()) {
            return;
        }
        let mut dep_keys: Vec<&String> = app.dependencies.keys().collect();
        dep_keys.sort();
        for dep_key in dep_keys {
            if is_dep_installed(dep_key, state) {
                continue;
            }
            if let Some(dep_app) = find_catalog_by_dep(dep_key, catalog) {
                let dep_id = dep_app.id.to_ascii_lowercase();
                if !added.contains(&dep_id) && !visiting.contains(&dep_id) {
                    dfs(dep_app, catalog, state, visiting, added, ordered, unresolved);
                    if added.insert(dep_id) {
                        ordered.push(dep_app.clone());
                    }
                }
            } else if !unresolved.contains(dep_key) {
                unresolved.push(dep_key.clone());
            }
        }
        visiting.remove(&self_key);
    }

    dfs(
        target,
        catalog,
        state,
        &mut visiting,
        &mut added,
        &mut ordered,
        &mut unresolved,
    );
    (ordered, unresolved)
}

/// Returns names of other installed apps that declare a dependency on `app_id`.
pub fn find_dependents(app_id: &str, state: &LibraryState) -> Vec<String> {
    let target_hpak = state
        .installed
        .get(app_id)
        .map(|a| a.hpak_id.to_ascii_lowercase())
        .unwrap_or_default();
    let target_id = app_id.to_ascii_lowercase();
    let mut dependents: Vec<String> = state
        .installed
        .values()
        .filter(|other| other.id != app_id)
        .filter(|other| {
            other.dependencies.keys().any(|k| {
                let kl = k.to_ascii_lowercase();
                kl == target_id || (!target_hpak.is_empty() && kl == target_hpak)
            })
        })
        .map(|other| other.name.clone())
        .collect();
    dependents.sort();
    dependents
}

pub fn uninstall_app(
    library_dir: &Path,
    sd_root: &Path,
    app_id: &str,
    delete_user_data: bool,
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

    apply_safe_deletions(
        sd_root,
        &app.required_deletions,
        &still_owned,
        &mut state.deleted_files,
    );
    if delete_user_data {
        apply_safe_deletions(
            sd_root,
            &app.user_deletions,
            &still_owned,
            &mut state.deleted_files,
        );
    }

    save_state(library_dir, &state)?;
    emit(tx, "uninstall", format!("Uninstalled {}", app.name));
    Ok(())
}

/// Normalize an explicit SD-relative install directory (e.g. `sdmc:/switch/abreloaded/` -> `switch/abreloaded`).
fn normalize_install_dir(raw: &str) -> Option<PathBuf> {
    let mut s = raw.trim();
    for prefix in ["sdmc:/", "sdmc:\\", "sd:/", "sd:\\", "SDMC:/", "SD:/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    let s = s.trim_start_matches(['/', '\\']).trim_end_matches(['/', '\\']);
    if s.is_empty() {
        return None;
    }
    sanitize_rel_path(Path::new(s))
}

/// Detect an explicit `switch/<folder>/` target directory mentioned in release notes
/// (e.g. `sdmc:/switch/abreloaded/` or `switch/openrct2/openrct2.nro`).
fn detect_switch_dir_from_notes(notes: &str) -> Option<PathBuf> {
    let bytes = notes.as_bytes();
    let needle = b"switch/";
    if bytes.len() < needle.len() {
        return None;
    }

    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        let matched = bytes[i..i + needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b);

        if matched {
            let valid_boundary = i == 0
                || matches!(
                    bytes[i - 1],
                    b'/' | b'\\' | b':' | b' ' | b'\t' | b'\n' | b'\r' | b'`' | b'"' | b'\'' | b'('
                );

            // Skip matches inside URLs like https://github.com/user/switch/blob/...
            let mut token_start = i;
            while token_start > 0
                && !matches!(
                    bytes[token_start - 1],
                    b' ' | b'\t' | b'\n' | b'\r' | b'`' | b'"' | b'\'' | b'(' | b'['
                )
            {
                token_start -= 1;
            }
            let token_prefix = &notes[token_start..i];
            let in_url = token_prefix.starts_with("http://") || token_prefix.starts_with("https://");

            if valid_boundary && !in_url {
                let seg_start = i + needle.len();
                let mut seg_end = seg_start;
                while seg_end < bytes.len() {
                    let c = bytes[seg_end];
                    if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.') {
                        seg_end += 1;
                    } else {
                        break;
                    }
                }
                let followed_by_slash =
                    seg_end < bytes.len() && matches!(bytes[seg_end], b'/' | b'\\');
                if followed_by_slash && seg_end > seg_start {
                    let seg = &notes[seg_start..seg_end];
                    let seg_lower = seg.to_ascii_lowercase();
                    let is_generic = seg.starts_with('.')
                        || seg_lower == "apps"
                        || seg_lower.ends_with(".nro")
                        || seg_lower.ends_with(".ovl")
                        || seg_lower.ends_with(".zip");
                    if !is_generic {
                        if let Some(clean) = sanitize_rel_path(Path::new(&format!("switch/{}", seg))) {
                            return Some(clean);
                        }
                    }
                }
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    None
}

/// Resolve the SD-relative target directory for an app when it does not extract directly to SD root.
fn resolve_install_dir(
    app_id: &str,
    filename: &str,
    install_dir: &str,
    release_notes: &str,
) -> PathBuf {
    if let Some(explicit) = normalize_install_dir(install_dir) {
        return explicit;
    }

    let lower = filename.to_lowercase();
    if lower.ends_with(".ovl") {
        return PathBuf::from("switch").join(".overlays");
    }

    if lower.ends_with(".nro") {
        if let Some(detected) = detect_switch_dir_from_notes(release_notes) {
            return detected;
        }
    }

    let base_id = app_id.strip_suffix("-prerelease").unwrap_or(app_id);
    PathBuf::from("switch").join(base_id)
}

/// Extracts a `.zip` or places an `.nro` into the proper Nintendo Switch 2 SD card hierarchy.
fn install_artifact_to_sd(
    artifact_path: &Path,
    filename: &str,
    app_id: &str,
    install_type: &str,
    install_dir: &str,
    release_notes: &str,
    sd_root: &Path,
) -> Result<Vec<String>> {
    fs::create_dir_all(sd_root)?;
    let lower = filename.to_lowercase();
    let mut installed_files = Vec::new();
    let default_target_dir = resolve_install_dir(app_id, filename, install_dir, release_notes);

    if lower.ends_with(".nro") || lower.ends_with(".ovl") {
        let rel = default_target_dir.join(filename);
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

        // Detect kaiHEN archives where `bootstrap.bin` sits at the zip root (outside `sdcard/`)
        // instead of `sdcard/kaihen/bin/bootstrap.bin` (e.g. official kaiHEN 1.0.0).
        let mut has_kaihen_dir = false;
        let mut has_kaihen_bootstrap = false;
        for p in &all_paths {
            let effective = if let Some(ref req) = required_prefix {
                match p.strip_prefix(req) {
                    Ok(s) => s,
                    Err(_) => continue,
                }
            } else if let Some(ref prefix) = strip_prefix {
                p.strip_prefix(prefix).unwrap_or(p)
            } else {
                p.as_path()
            };
            let comps: Vec<String> = effective
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect();
            if comps.first().map(|s| s.as_str()) == Some("kaihen") {
                has_kaihen_dir = true;
                if comps.len() == 3 && comps[1] == "bin" && comps[2] == "bootstrap.bin" {
                    has_kaihen_bootstrap = true;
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

            // If we found an `sdcard/` subtree, ignore everything outside it (e.g. `licenses/`),
            // except a root-level `bootstrap.bin` in kaiHEN archives that omit it from `sdcard/kaihen/bin/`.
            if let Some(ref req) = required_prefix {
                match rel.strip_prefix(req) {
                    Ok(stripped) => rel = stripped.to_path_buf(),
                    Err(_) => {
                        let parent_rel = req
                            .parent()
                            .filter(|p| !p.as_os_str().is_empty())
                            .and_then(|p| rel.strip_prefix(p).ok())
                            .unwrap_or(rel.as_path());
                        let is_root_bootstrap = parent_rel.components().count() == 1
                            && parent_rel
                                .file_name()
                                .and_then(|s| s.to_str())
                                .map(|s| s.eq_ignore_ascii_case("bootstrap.bin"))
                                .unwrap_or(false);
                        if has_kaihen_dir && !has_kaihen_bootstrap && is_root_bootstrap {
                            rel = PathBuf::from("kaihen").join("bin").join("bootstrap.bin");
                        } else {
                            continue;
                        }
                    }
                }
            } else if let Some(ref prefix) = strip_prefix {
                if let Ok(stripped) = rel.strip_prefix(prefix) {
                    rel = stripped.to_path_buf();
                }
            }
            if rel.as_os_str().is_empty() {
                continue;
            }
            if has_sd_root_layout
                && has_kaihen_dir
                && !has_kaihen_bootstrap
                && rel.components().count() == 1
                && rel
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("bootstrap.bin"))
                    .unwrap_or(false)
            {
                rel = PathBuf::from("kaihen").join("bin").join("bootstrap.bin");
            }

            if has_sd_root_layout && is_sd_root_clutter(&rel) {
                continue;
            }

            let target_rel = if has_sd_root_layout {
                rel
            } else {
                default_target_dir.join(rel)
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

    // Fallback: place into resolved install directory
    let rel = default_target_dir.join(filename);
    let dest = sd_root.join(&rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(artifact_path, &dest)?;
    installed_files.push(rel_to_unix_string(&rel));
    Ok(installed_files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_explicit_install_dir() {
        assert_eq!(
            resolve_install_dir("angry-birds-reloaded", "abreloaded_nx.nro", "switch/abreloaded", ""),
            PathBuf::from("switch/abreloaded")
        );
        assert_eq!(
            resolve_install_dir("angry-birds-reloaded", "abreloaded_nx.nro", "sdmc:/switch/abreloaded/", ""),
            PathBuf::from("switch/abreloaded")
        );
        // Rejects path traversal
        assert_eq!(
            resolve_install_dir("bad", "app.nro", "../escape", ""),
            PathBuf::from("switch/bad")
        );
    }

    #[test]
    fn detects_install_dir_from_release_notes() {
        let ab_notes = "Setup: copy `abreloaded_nx.nro` to `sdmc:/switch/abreloaded/`, together with your own game files.";
        assert_eq!(
            resolve_install_dir("angry-birds-reloaded", "abreloaded_nx.nro", "", ab_notes),
            PathBuf::from("switch/abreloaded")
        );

        let melee_notes = "### Updating\nReplace the NRO in `sdmc:/switch/melee/`. Your settings carry over.";
        assert_eq!(
            resolve_install_dir("super-smash-bros-melee", "melee-switch2-port.nro", "", melee_notes),
            PathBuf::from("switch/melee")
        );

        let openrct2_notes = "Copy NRO to switch/openrct2/openrct2.nro\nCopy game files to switch/openrct2/";
        assert_eq!(
            resolve_install_dir("openrct2", "openrct2.nro", "", openrct2_notes),
            PathBuf::from("switch/openrct2")
        );

        let pksm_notes = "Copy it to `/switch/` on the SD card. It downloads sprites to `/switch/PKSM/assets`. Submodules `core` and `switch/Plutonium`.";
        assert_eq!(
            resolve_install_dir("pksm", "PKSM-hen.nro", "", pksm_notes),
            PathBuf::from("switch/PKSM")
        );

        // Standalone /switch/<file>.nro falls back to switch/<app_id>
        let seedswap_notes = "Copy seedswap.nro to `SD:/switch/seedswap.nro` and start kaiHEN.";
        assert_eq!(
            resolve_install_dir("seedswap", "seedswap.nro", "", seedswap_notes),
            PathBuf::from("switch/seedswap")
        );

        // URLs containing /switch/ are ignored
        let url_notes = "See https://github.com/user/switch/blob/main/README.md for details.";
        assert_eq!(
            resolve_install_dir("my-app", "app.nro", "", url_notes),
            PathBuf::from("switch/my-app")
        );

        // Pre-release IDs strip -prerelease suffix
        assert_eq!(
            resolve_install_dir("sw2nes-prerelease", "sw2nes.nro", "", ""),
            PathBuf::from("switch/sw2nes")
        );

        // Overlays still go to switch/.overlays
        assert_eq!(
            resolve_install_dir("ovl-app", "test.ovl", "", ""),
            PathBuf::from("switch/.overlays")
        );
    }

    #[test]
    fn installs_root_bootstrap_bin_for_official_kaihen_zip() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let tmp = std::env::temp_dir().join(format!(
            "ns2_hm_kaihen_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let zip_path = tmp.join("kaihen_1_0_0.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();

            zw.start_file("licenses/LICENSE", opts).unwrap();
            zw.write_all(b"license").unwrap();
            zw.start_file("sdcard/hbmenu.nro", opts).unwrap();
            zw.write_all(b"hbmenu").unwrap();
            zw.start_file("sdcard/kaihen/bin/hen/main", opts).unwrap();
            zw.write_all(b"hen").unwrap();
            zw.start_file("bootstrap.bin", opts).unwrap();
            zw.write_all(b"bootstrap-1.0.0").unwrap();
            zw.finish().unwrap();
        }

        let sd_root = tmp.join("sd");
        let files = install_artifact_to_sd(
            &zip_path,
            "kaihen_1_0_0.zip",
            "kaihen",
            "zip_sd_root",
            "",
            "",
            &sd_root,
        )
        .unwrap();

        assert!(files.contains(&"kaihen/bin/bootstrap.bin".to_string()));
        assert!(files.contains(&"hbmenu.nro".to_string()));
        assert!(files.contains(&"kaihen/bin/hen/main".to_string()));
        assert!(!files.iter().any(|f| f == "bootstrap.bin" || f.starts_with("licenses/")));
        assert_eq!(
            fs::read(sd_root.join("kaihen/bin/bootstrap.bin")).unwrap(),
            b"bootstrap-1.0.0"
        );
        assert!(!sd_root.join("bootstrap.bin").exists());

        // When sdcard/kaihen/bin/bootstrap.bin already exists, root bootstrap.bin is ignored
        let zip_path2 = tmp.join("kaihen_fork.zip");
        {
            let file = File::create(&zip_path2).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();

            zw.start_file("sdcard/kaihen/bin/bootstrap.bin", opts).unwrap();
            zw.write_all(b"bootstrap-sdcard").unwrap();
            zw.start_file("bootstrap.bin", opts).unwrap();
            zw.write_all(b"bootstrap-root").unwrap();
            zw.finish().unwrap();
        }

        let sd_root2 = tmp.join("sd2");
        let files2 = install_artifact_to_sd(
            &zip_path2,
            "kaihen_fork.zip",
            "kaihen-seanheuc",
            "zip_sd_root",
            "",
            "",
            &sd_root2,
        )
        .unwrap();

        assert_eq!(
            files2.iter().filter(|f| f.as_str() == "kaihen/bin/bootstrap.bin").count(),
            1
        );
        assert_eq!(
            fs::read(sd_root2.join("kaihen/bin/bootstrap.bin")).unwrap(),
            b"bootstrap-sdcard"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn protected_deletion_paths_are_blocked() {
        assert!(!is_safe_deletion_path(""));
        assert!(!is_safe_deletion_path(".."));
        assert!(!is_safe_deletion_path("switch/../Nintendo"));
        assert!(!is_safe_deletion_path("Nintendo"));
        assert!(!is_safe_deletion_path("Nintendo/Contents/registered"));
        assert!(!is_safe_deletion_path("kaihen"));
        assert!(!is_safe_deletion_path("kaihen/bin/bootstrap.bin"));
        assert!(!is_safe_deletion_path("kaihen/system.json"));
        assert!(!is_safe_deletion_path("switch"));
        assert!(!is_safe_deletion_path("hbmenu.nro"));
        assert!(!is_safe_deletion_path("switch/hpak.nro"));
        assert!(!is_safe_deletion_path("packages/foo"));

        assert!(is_safe_deletion_path("kaihen/lib/libdrako3d.so.1"));
        assert!(is_safe_deletion_path("kaihen/plugins/myplugin/myplugin.nso"));
        assert!(is_safe_deletion_path("retroarch"));
        assert!(is_safe_deletion_path("switch/dkc2"));
    }

    #[test]
    fn resolves_transitive_dependencies_in_order() {
        let make_app = |id: &str, hpak_id: &str, deps: &[(&str, &str)]| CatalogApp {
            id: id.to_string(),
            name: id.to_string(),
            filename: format!("{id}.nro"),
            url: String::new(),
            version: "1.0.0".to_string(),
            last_update: String::new(),
            category: "Tools".to_string(),
            author: String::new(),
            description: String::new(),
            install_type: "nro".to_string(),
            install_dir: String::new(),
            exclusive_group: String::new(),
            fork_group: String::new(),
            is_fork: false,
            is_prerelease: false,
            upstream_repo: String::new(),
            size: 0,
            checksum: String::new(),
            icon_url: String::new(),
            source: String::new(),
            release_notes: String::new(),
            source_id: String::new(),
            source_name: String::new(),
            hpak_id: hpak_id.to_string(),
            license: String::new(),
            dependencies: deps.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            required_deletions: Vec::new(),
            user_deletions: Vec::new(),
            screenshots: Vec::new(),
            video_url: String::new(),
        };

        let lib_a = make_app("lib-a", "liba", &[]);
        let lib_b = make_app("lib-b", "libb", &[("liba", "1.x")]);
        let game = make_app("game", "game", &[("libb", "1.x"), ("missing-lib", "1.0")]);

        let catalog = vec![lib_a, lib_b, game.clone()];
        let state = LibraryState::default();
        let (ordered, unresolved) = resolve_missing_dependencies(&game, &catalog, &state);
        let ids: Vec<String> = ordered.into_iter().map(|a| a.id).collect();
        assert_eq!(ids, vec!["lib-a", "lib-b"]);
        assert_eq!(unresolved, vec!["missing-lib"]);
    }
}
