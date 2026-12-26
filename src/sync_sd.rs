use crate::models::{DriveInfo, LibraryState, ProgressEvent, SyncSummary};
use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use tokio::sync::broadcast;
use walkdir::WalkDir;

/// Enumerate removable / mounted drives that could be a Switch 2 microSD card.
pub fn detect_sd_drives() -> Vec<DriveInfo> {
    let mut drives = Vec::new();

    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
        const DRIVE_REMOVABLE: u32 = 2;
        const DRIVE_FIXED: u32 = 3;

        for letter in b'A'..=b'Z' {
            let root_str = format!("{}:\\", letter as char);
            let wide: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();
            let dtype = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
            if dtype == DRIVE_REMOVABLE || (dtype == DRIVE_FIXED && letter != b'C') {
                let mut vol_name = [0u16; 261];
                let ok = unsafe {
                    GetVolumeInformationW(
                        PCWSTR(wide.as_ptr()),
                        Some(&mut vol_name),
                        None,
                        None,
                        None,
                        None,
                    )
                    .is_ok()
                };
                if !ok && dtype != DRIVE_REMOVABLE {
                    continue;
                }
                let label_len = vol_name.iter().position(|&c| c == 0).unwrap_or(0);
                let label = String::from_utf16_lossy(&vol_name[..label_len]);
                let root_path = Path::new(&root_str);
                let has_switch_layout = root_path.join("switch").exists()
                    || root_path.join("kaihen").exists()
                    || root_path.join("Nintendo").exists()
                    || root_path.join("atmosphere").exists();

                if dtype == DRIVE_REMOVABLE || has_switch_layout {
                    drives.push(DriveInfo {
                        path: root_str,
                        label: if label.is_empty() {
                            format!("Drive {}:", letter as char)
                        } else {
                            label
                        },
                        removable: dtype == DRIVE_REMOVABLE,
                        has_switch_layout,
                    });
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = fs::read_dir("/Volumes") {
            for e in entries.flatten() {
                let path = e.path();
                if !path.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().to_string();
                if name == "Macintosh HD" {
                    continue;
                }
                let has_switch_layout = path.join("switch").exists()
                    || path.join("kaihen").exists()
                    || path.join("Nintendo").exists();
                drives.push(DriveInfo {
                    path: path.to_string_lossy().to_string(),
                    label: name,
                    removable: true,
                    has_switch_layout,
                });
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let mut roots = vec![PathBuf::from("/media"), PathBuf::from("/run/media"), PathBuf::from("/mnt")];
        if let Ok(user) = std::env::var("USER") {
            roots.push(PathBuf::from(format!("/media/{}", user)));
            roots.push(PathBuf::from(format!("/run/media/{}", user)));
        }
        let mut seen = std::collections::HashSet::new();
        for base in roots {
            if let Ok(entries) = fs::read_dir(&base) {
                for e in entries.flatten() {
                    let path = e.path();
                    if !path.is_dir() || !seen.insert(path.clone()) {
                        continue;
                    }
                    let name = e.file_name().to_string_lossy().to_string();
                    let has_switch_layout = path.join("switch").exists()
                        || path.join("kaihen").exists()
                        || path.join("Nintendo").exists();
                    drives.push(DriveInfo {
                        path: path.to_string_lossy().to_string(),
                        label: name,
                        removable: true,
                        has_switch_layout,
                    });
                }
            }
        }
    }

    drives.sort_by(|a, b| b.has_switch_layout.cmp(&a.has_switch_layout).then(a.path.cmp(&b.path)));
    drives
}

fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    // For small/medium files compare SHA-256; for huge files (>50MB) compare size + mtime
    if ma.len() > 50 * 1024 * 1024 {
        if let (Ok(ta), Ok(tb)) = (ma.modified(), mb.modified()) {
            return ta <= tb;
        }
    }
    hash_file(a).ok() == hash_file(b).ok()
}

fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Differential sync from local PC `sd_root` to a target SD card directory.
/// Only copies new/modified files, and optionally removes files that were
/// explicitly uninstalled in the manager (never deletes unmanaged user files!).
pub fn sync_to_sd_directory(
    sd_root: &Path,
    target_dir: &Path,
    state: &LibraryState,
    prune_uninstalled: bool,
    dry_run: bool,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<SyncSummary> {
    if !target_dir.exists() {
        return Err(anyhow!(
            "Target SD card directory does not exist: {}",
            target_dir.display()
        ));
    }
    if sd_root.canonicalize().ok() == target_dir.canonicalize().ok() {
        return Err(anyhow!(
            "Source library and target SD directory are the same path (already in Direct SD mode)."
        ));
    }

    let mut files_to_sync: Vec<(PathBuf, PathBuf)> = Vec::new();
    if sd_root.exists() {
        for entry in WalkDir::new(sd_root).into_iter().filter_map(|e| e.ok()) {
            if entry.file_type().is_file() {
                if let Ok(rel) = entry.path().strip_prefix(sd_root) {
                    files_to_sync.push((entry.path().to_path_buf(), rel.to_path_buf()));
                }
            }
        }
    }

    let total = files_to_sync.len();
    let mut copied = 0usize;
    let mut skipped = 0usize;
    let mut deleted = 0usize;
    let mut bytes_transferred = 0u64;
    let mut errors = Vec::new();

    for (idx, (src, rel)) in files_to_sync.iter().enumerate() {
        let dest = target_dir.join(rel);
        if dest.exists() && files_identical(src, &dest) {
            skipped += 1;
            continue;
        }
        let size = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        let _ = tx.send(ProgressEvent {
            kind: "sync_sd".to_string(),
            message: format!(
                "{} {}",
                if dry_run { "[dry-run] Would copy" } else { "Copying" },
                rel.to_string_lossy().replace('\\', "/")
            ),
            current: Some(idx + 1),
            total: Some(total),
        });

        if !dry_run {
            if let Some(parent) = dest.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    errors.push(format!("mkdir {}: {}", parent.display(), e));
                    continue;
                }
            }
            if let Err(e) = fs::copy(src, &dest) {
                errors.push(format!("copy {}: {}", rel.display(), e));
                continue;
            }
        }
        copied += 1;
        bytes_transferred += size;
    }

    if prune_uninstalled {
        for rel in &state.deleted_files {
            let dest = target_dir.join(rel);
            if dest.exists() {
                let _ = tx.send(ProgressEvent {
                    kind: "sync_sd".to_string(),
                    message: format!(
                        "{} {}",
                        if dry_run { "[dry-run] Would remove" } else { "Removing uninstalled" },
                        rel
                    ),
                    current: None,
                    total: None,
                });
                if !dry_run {
                    if let Err(e) = fs::remove_file(&dest) {
                        errors.push(format!("remove {}: {}", rel, e));
                        continue;
                    }
                }
                deleted += 1;
            }
        }
    }

    let _ = tx.send(ProgressEvent {
        kind: "sync_done".to_string(),
        message: format!(
            "SD Sync complete: {} copied, {} unchanged, {} removed",
            copied, skipped, deleted
        ),
        current: Some(total),
        total: Some(total),
    });

    Ok(SyncSummary {
        target: target_dir.to_string_lossy().to_string(),
        mode: "sd".to_string(),
        copied,
        skipped,
        deleted,
        bytes_transferred,
        errors,
        dry_run,
    })
}
