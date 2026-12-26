use crate::models::{LibraryState, MtpDeviceInfo, MtpEntry, ProgressEvent, SyncSummary};
use anyhow::Result;
use std::path::Path;
use tokio::sync::broadcast;

#[cfg(windows)]
mod windows;
#[cfg(unix)]
mod unix;

pub fn list_devices() -> Result<Vec<MtpDeviceInfo>> {
    #[cfg(windows)]
    {
        windows::list_devices()
    }
    #[cfg(unix)]
    {
        unix::list_devices()
    }
}

pub fn list_children(device_id: &str, parent_id: &str) -> Result<Vec<MtpEntry>> {
    #[cfg(windows)]
    {
        windows::list_children(device_id, parent_id)
    }
    #[cfg(unix)]
    {
        unix::list_children(device_id, parent_id)
    }
}

pub fn sync_to_mtp(
    device_id: &str,
    storage_id: &str,
    sd_root: &Path,
    state: &LibraryState,
    prune_uninstalled: bool,
    dry_run: bool,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<SyncSummary> {
    #[cfg(windows)]
    {
        windows::sync_to_mtp(device_id, storage_id, sd_root, state, prune_uninstalled, dry_run, tx)
    }
    #[cfg(unix)]
    {
        unix::sync_to_mtp(device_id, storage_id, sd_root, state, prune_uninstalled, dry_run, tx)
    }
}
