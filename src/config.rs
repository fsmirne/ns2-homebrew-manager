use crate::models::{AppConfig, StoreSource};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_OFFICIAL_STORE_URL: &str =
    "https://raw.githubusercontent.com/fsmirne/ns2-homebrew-store/main/catalog.json";

pub fn default_config(library_dir: &Path, sd_target_dir: Option<&Path>) -> AppConfig {
    AppConfig {
        library_dir: library_dir.to_string_lossy().to_string(),
        sd_target_dir: sd_target_dir
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        direct_sd_mode: false,
        prune_uninstalled_on_sync: true,
        auto_open_browser: true,
        sources: vec![StoreSource {
            id: "official".to_string(),
            name: "Switch 2 Homebrew Store (Official)".to_string(),
            url: DEFAULT_OFFICIAL_STORE_URL.to_string(),
            enabled: true,
        }],
    }
}

pub fn config_path(library_dir: &Path) -> PathBuf {
    library_dir.join("config.json")
}

pub fn load_or_create_config(library_dir: &Path, sd_target_dir: Option<&Path>) -> Result<AppConfig> {
    fs::create_dir_all(library_dir)
        .with_context(|| format!("Failed to create library dir {}", library_dir.display()))?;
    let path = config_path(library_dir);
    if path.exists() {
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        let mut cfg: AppConfig = serde_json::from_str(&raw)
            .with_context(|| format!("Invalid JSON in {}", path.display()))?;
        cfg.library_dir = library_dir.to_string_lossy().to_string();
        if let Some(sd) = sd_target_dir {
            cfg.sd_target_dir = sd.to_string_lossy().to_string();
        }
        if cfg.sources.is_empty() {
            cfg.sources = default_config(library_dir, sd_target_dir).sources;
        }
        Ok(cfg)
    } else {
        let cfg = default_config(library_dir, sd_target_dir);
        save_config(library_dir, &cfg)?;
        Ok(cfg)
    }
}

pub fn save_config(library_dir: &Path, cfg: &AppConfig) -> Result<()> {
    fs::create_dir_all(library_dir)?;
    let path = config_path(library_dir);
    let data = serde_json::to_string_pretty(cfg)?;
    fs::write(&path, data).with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}
