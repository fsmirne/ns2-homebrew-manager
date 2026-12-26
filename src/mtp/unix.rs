use crate::models::{
    LibraryState, MtpDeviceInfo, MtpEntry, MtpStorageInfo, ProgressEvent, SyncSummary,
};
use crate::sync_sd;
use anyhow::{anyhow, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tokio::sync::broadcast;

/// On Linux, GVFS mounts MTP devices at `/run/user/<uid>/gvfs/mtp:host=...`.
/// On macOS/Linux without GVFS, we fall back to `libmtp` (`mtp-tools`).
fn find_gvfs_mtp_mounts() -> Vec<MtpDeviceInfo> {
    let mut devices = Vec::new();
    let uid = std::env::var("UID").ok().or_else(|| {
        Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    });

    if let Some(uid) = uid {
        let gvfs_dir = PathBuf::from(format!("/run/user/{}/gvfs", uid));
        if let Ok(entries) = fs::read_dir(&gvfs_dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !name.starts_with("mtp:") {
                    continue;
                }
                let dev_path = e.path();
                let mut storages = Vec::new();
                if let Ok(subs) = fs::read_dir(&dev_path) {
                    for s in subs.flatten() {
                        if s.path().is_dir() {
                            storages.push(MtpStorageInfo {
                                id: format!("gvfs:{}", s.path().to_string_lossy()),
                                name: s.file_name().to_string_lossy().to_string(),
                                free_bytes: 0,
                                total_bytes: 0,
                            });
                        }
                    }
                }
                devices.push(MtpDeviceInfo {
                    id: format!("gvfs:{}", dev_path.to_string_lossy()),
                    name: name.trim_start_matches("mtp:host=").replace("%20", " "),
                    manufacturer: "MTP (GVFS)".to_string(),
                    storages,
                });
            }
        }
    }
    devices
}

pub fn list_devices() -> Result<Vec<MtpDeviceInfo>> {
    let mut devices = find_gvfs_mtp_mounts();
    if !devices.is_empty() {
        return Ok(devices);
    }

    // Fallback to libmtp's `mtp-detect` CLI (available via `brew install libmtp` / `apt install mtp-tools`)
    let output = match Command::new("mtp-detect").output() {
        Ok(o) => o,
        Err(_) => return Ok(Vec::new()),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.contains("No raw devices found") || stdout.trim().is_empty() {
        return Ok(Vec::new());
    }

    let mut name = "Switch 2 (libmtp)".to_string();
    let mut manufacturer = String::new();
    let mut storages = Vec::new();
    let mut current_storage_id = String::new();

    for line in stdout.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Friendly name:") {
            name = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Manufacturer:") {
            manufacturer = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("StorageID:") {
            current_storage_id = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("StorageDescription:") {
            if !current_storage_id.is_empty() {
                storages.push(MtpStorageInfo {
                    id: format!("libmtp:{}", current_storage_id),
                    name: v.trim().to_string(),
                    free_bytes: 0,
                    total_bytes: 0,
                });
            }
        }
    }

    if storages.is_empty() {
        storages.push(MtpStorageInfo {
            id: "libmtp:0".to_string(),
            name: "SD Card".to_string(),
            free_bytes: 0,
            total_bytes: 0,
        });
    }

    devices.push(MtpDeviceInfo {
        id: "libmtp:0".to_string(),
        name,
        manufacturer,
        storages,
    });
    Ok(devices)
}

pub fn list_children(_device_id: &str, parent_id: &str) -> Result<Vec<MtpEntry>> {
    if let Some(path_str) = parent_id.strip_prefix("gvfs:") {
        let mut out = Vec::new();
        for e in fs::read_dir(path_str)? {
            let e = e?;
            let meta = e.metadata()?;
            out.push(MtpEntry {
                id: format!("gvfs:{}", e.path().to_string_lossy()),
                name: e.file_name().to_string_lossy().to_string(),
                is_dir: meta.is_dir(),
                size: if meta.is_file() { meta.len() } else { 0 },
            });
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
        return Ok(out);
    }
    Err(anyhow!(
        "Directory browsing over raw libmtp CLI is not available; mount via GVFS or use Sync."
    ))
}

pub fn sync_to_mtp(
    _device_id: &str,
    storage_id: &str,
    sd_root: &Path,
    state: &LibraryState,
    prune_uninstalled: bool,
    dry_run: bool,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<SyncSummary> {
    if let Some(path_str) = storage_id.strip_prefix("gvfs:") {
        let mut summary = sync_sd::sync_to_sd_directory(
            sd_root,
            Path::new(path_str),
            state,
            prune_uninstalled,
            dry_run,
            tx,
        )?;
        summary.mode = "mtp".to_string();
        return Ok(summary);
    }

    // Fallback: transfer via `mtp-sendfile` (requires `libmtp` / `mtp-tools`)
    let mut copied = 0usize;
    let mut bytes_transferred = 0u64;
    let mut errors = Vec::new();

    for entry in walkdir::WalkDir::new(sd_root).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry.path().strip_prefix(sd_root).unwrap_or(entry.path());
        let rel_unix = rel.to_string_lossy().replace('\\', "/");
        let size = fs::metadata(entry.path()).map(|m| m.len()).unwrap_or(0);
        let _ = tx.send(ProgressEvent {
            kind: "sync_mtp".to_string(),
            message: format!(
                "{} {}",
                if dry_run { "[dry-run] Would send" } else { "Sending via libmtp" },
                rel_unix
            ),
            current: None,
            total: None,
        });
        if !dry_run {
            let status = Command::new("mtp-sendfile")
                .arg(entry.path())
                .arg(&rel_unix)
                .status();
            match status {
                Ok(s) if s.success() => {
                    copied += 1;
                    bytes_transferred += size;
                }
                Ok(s) => errors.push(format!("mtp-sendfile {} exited with {}", rel_unix, s)),
                Err(e) => {
                    return Err(anyhow!(
                        "Failed to run mtp-sendfile (install libmtp / mtp-tools): {}",
                        e
                    ));
                }
            }
        } else {
            copied += 1;
            bytes_transferred += size;
        }
    }

    Ok(SyncSummary {
        target: storage_id.to_string(),
        mode: "mtp".to_string(),
        copied,
        skipped: 0,
        deleted: 0,
        bytes_transferred,
        errors,
        dry_run,
    })
}
