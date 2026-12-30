use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSource {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub library_dir: String,
    #[serde(default)]
    pub sd_target_dir: String,
    #[serde(default)]
    pub direct_sd_mode: bool,
    #[serde(default = "default_true")]
    pub prune_uninstalled_on_sync: bool,
    #[serde(default = "default_true")]
    pub auto_open_browser: bool,
    #[serde(default)]
    pub sources: Vec<StoreSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub apps: Vec<CatalogApp>,
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogApp {
    pub id: String,
    pub name: String,
    pub filename: String,
    pub url: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub last_update: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_install_type")]
    pub install_type: String,
    #[serde(default)]
    pub install_dir: String,
    #[serde(default)]
    pub exclusive_group: String,
    #[serde(default)]
    pub fork_group: String,
    #[serde(default)]
    pub is_fork: bool,
    #[serde(default)]
    pub is_prerelease: bool,
    #[serde(default)]
    pub upstream_repo: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub checksum: String,
    #[serde(default)]
    pub icon_url: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub release_notes: String,
    #[serde(default)]
    pub source_id: String,
    #[serde(default)]
    pub source_name: String,
    #[serde(default)]
    pub hpak_id: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub dependencies: HashMap<String, String>,
    #[serde(default)]
    pub required_deletions: Vec<String>,
    #[serde(default)]
    pub user_deletions: Vec<String>,
    #[serde(default)]
    pub screenshots: Vec<String>,
    #[serde(default)]
    pub video_url: String,
}

fn default_category() -> String {
    "Uncategorized".to_string()
}

fn default_install_type() -> String {
    "zip_auto".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub last_update: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub checksum: String,
    #[serde(default)]
    pub icon_url: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_id: String,
    #[serde(default)]
    pub install_type: String,
    #[serde(default)]
    pub exclusive_group: String,
    #[serde(default)]
    pub is_prerelease: bool,
    pub installed_at: String,
    /// Relative paths inside the SD root (e.g. "switch/jksv-ns2/JKSV-NS2.nro")
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub hpak_id: String,
    #[serde(default)]
    pub dependencies: HashMap<String, String>,
    #[serde(default)]
    pub required_deletions: Vec<String>,
    #[serde(default)]
    pub user_deletions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryState {
    #[serde(default)]
    pub installed: HashMap<String, InstalledApp>,
    /// Files previously managed by ns2-hbmgr that have since been uninstalled,
    /// tracked so sync can safely prune them from SD / MTP without touching user files.
    #[serde(default)]
    pub deleted_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedCatalogApp {
    #[serde(flatten)]
    pub app: CatalogApp,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub update_available: bool,
    pub replaces_installed: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveInfo {
    pub path: String,
    pub label: String,
    pub removable: bool,
    pub has_switch_layout: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtpDeviceInfo {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
    pub storages: Vec<MtpStorageInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtpStorageInfo {
    pub id: String,
    pub name: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtpEntry {
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSummary {
    pub target: String,
    pub mode: String,
    pub copied: usize,
    pub skipped: usize,
    pub deleted: usize,
    pub bytes_transferred: u64,
    pub errors: Vec<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
}
