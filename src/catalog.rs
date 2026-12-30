use crate::models::{AppConfig, CatalogApp, CatalogFile, EnrichedCatalogApp, LibraryState};
use anyhow::Result;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Embedded fallback catalog bundled at compile time so the app works offline
/// or before the official GitHub repo URL is published.
pub const BUNDLED_CATALOG_JSON: &str = include_str!("../data/bundled_catalog.json");

#[derive(Debug, Clone, serde::Serialize)]
pub struct CatalogRefreshResult {
    pub apps: Vec<CatalogApp>,
    pub errors: Vec<String>,
    pub updated_at: String,
}

pub async fn fetch_all_catalogs(
    client: &reqwest::Client,
    cfg: &AppConfig,
    library_dir: &Path,
) -> CatalogRefreshResult {
    let mut merged: Vec<CatalogApp> = Vec::new();
    let mut seen_ids: HashMap<String, usize> = HashMap::new();
    let mut errors: Vec<String> = Vec::new();
    let mut latest_updated = String::new();

    for src in cfg.sources.iter().filter(|s| s.enabled) {
        let fetched = fetch_single_source(client, &src.url, library_dir).await;
        match fetched {
            Ok(cat) => {
                if cat.updated_at > latest_updated {
                    latest_updated = cat.updated_at.clone();
                }
                let src_name = if cat.name.is_empty() {
                    src.name.clone()
                } else {
                    cat.name.clone()
                };
                for mut app in cat.apps {
                    app.source_id = src.id.clone();
                    app.source_name = src_name.clone();
                    normalize_category(&mut app);
                    if let Some(&idx) = seen_ids.get(&app.id) {
                        merged[idx] = app;
                    } else {
                        seen_ids.insert(app.id.clone(), merged.len());
                        merged.push(app);
                    }
                }
            }
            Err(e) => {
                errors.push(format!("{}: {}", src.name, e));
            }
        }
    }

    // Fallback to bundled catalog if nothing was fetched from remote sources
    if merged.is_empty() {
        if let Ok(bundled) = serde_json::from_str::<CatalogFile>(BUNDLED_CATALOG_JSON) {
            if latest_updated.is_empty() {
                latest_updated = bundled.updated_at.clone();
            }
            for mut app in bundled.apps {
                app.source_id = "bundled".to_string();
                app.source_name = if bundled.name.is_empty() {
                    "Bundled Official Store".to_string()
                } else {
                    bundled.name.clone()
                };
                normalize_category(&mut app);
                merged.push(app);
            }
        }
    }

    // Cache merged catalog to disk
    let cache_path = library_dir.join("catalog_cache.json");
    let cache_doc = CatalogFile {
        schema_version: 1,
        name: "Merged Cache".to_string(),
        description: String::new(),
        updated_at: latest_updated.clone(),
        apps: merged.clone(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&cache_doc) {
        let _ = fs::write(cache_path, json);
    }

    CatalogRefreshResult {
        apps: merged,
        errors,
        updated_at: latest_updated,
    }
}

fn cache_busted_url(url: &str, ts: i64) -> String {
    let (base, frag) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url, None),
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    match frag {
        Some(f) => format!("{base}{sep}t={ts}#{f}"),
        None => format!("{base}{sep}t={ts}"),
    }
}

async fn fetch_single_source(
    client: &reqwest::Client,
    url: &str,
    _library_dir: &Path,
) -> Result<CatalogFile> {
    if url.starts_with("http://") || url.starts_with("https://") {
        let req_url = cache_busted_url(url, chrono::Utc::now().timestamp());
        let resp = client
            .get(&req_url)
            .header("User-Agent", "ns2-homebrew-manager/0.1")
            .header("Cache-Control", "no-cache")
            .send()
            .await?
            .error_for_status()?;
        let text = resp.text().await?;
        parse_catalog_json(&text)
    } else {
        // Allow local file path as a custom source
        let text = fs::read_to_string(url)?;
        parse_catalog_json(&text)
    }
}

fn parse_catalog_json(text: &str) -> Result<CatalogFile> {
    if let Ok(cat) = serde_json::from_str::<CatalogFile>(text) {
        return Ok(cat);
    }
    // Also support bare JSON array of apps
    let apps: Vec<CatalogApp> = serde_json::from_str(text)?;
    Ok(CatalogFile {
        schema_version: 1,
        name: String::new(),
        description: String::new(),
        updated_at: String::new(),
        apps,
    })
}

pub fn load_cached_or_bundled_catalog(library_dir: &Path) -> CatalogFile {
    let cache_path = library_dir.join("catalog_cache.json");
    if let Ok(raw) = fs::read_to_string(&cache_path) {
        if let Ok(mut cat) = serde_json::from_str::<CatalogFile>(&raw) {
            if !cat.apps.is_empty() {
                for app in &mut cat.apps {
                    normalize_category(app);
                }
                return cat;
            }
        }
    }
    let mut cat = serde_json::from_str::<CatalogFile>(BUNDLED_CATALOG_JSON).unwrap_or(CatalogFile {
        schema_version: 1,
        name: "Switch 2 Homebrew Store".to_string(),
        description: String::new(),
        updated_at: String::new(),
        apps: Vec::new(),
    });
    for app in &mut cat.apps {
        normalize_category(app);
    }
    cat
}

/// Separate on-console homebrew storefronts from game/.nup launchers and general tools
/// so remote or cached catalogs consistently place stores in their own "Stores" category.
pub fn normalize_category(app: &mut CatalogApp) {
    let id = app.id.trim().to_ascii_lowercase();
    if matches!(
        id.as_str(),
        "brewstore" | "iz2s-cheese" | "sw2-store" | "switch2homebrew-store"
    ) {
        app.category = "Stores".to_string();
        return;
    }

    if app.category.eq_ignore_ascii_case("Launchers") || app.category.eq_ignore_ascii_case("Tools") {
        let name = app.name.to_ascii_lowercase();
        let desc = app.description.to_ascii_lowercase();
        if name.contains("store")
            || desc.contains("storefront")
            || desc.contains("homebrew store")
        {
            app.category = "Stores".to_string();
        }
    }
}

pub fn enrich_catalog(apps: &[CatalogApp], state: &LibraryState) -> Vec<EnrichedCatalogApp> {
    apps.iter()
        .map(|app| {
            if let Some(inst) = state.installed.get(&app.id) {
                let update_available = is_newer_version(
                    &app.version,
                    &app.last_update,
                    &app.checksum,
                    &inst.version,
                    &inst.last_update,
                    &inst.checksum,
                );
                EnrichedCatalogApp {
                    app: app.clone(),
                    installed: true,
                    installed_version: Some(inst.version.clone()),
                    update_available,
                    replaces_installed: None,
                }
            } else {
                let replaces_installed = if !app.exclusive_group.is_empty() {
                    state
                        .installed
                        .values()
                        .find(|other| {
                            other.id != app.id && other.exclusive_group == app.exclusive_group
                        })
                        .map(|other| other.name.clone())
                } else {
                    None
                };
                EnrichedCatalogApp {
                    app: app.clone(),
                    installed: false,
                    installed_version: None,
                    update_available: false,
                    replaces_installed,
                }
            }
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Num(u64),
    Alpha(String),
}

fn tokenize_version(v: &str) -> Vec<Token> {
    let s = v.trim().trim_start_matches(['v', 'V']);
    let mut tokens = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut num_str = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    num_str.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(Token::Num(num_str.parse::<u64>().unwrap_or(0)));
        } else if c.is_ascii_alphabetic() {
            let mut alpha = String::new();
            while let Some(&a) = chars.peek() {
                if a.is_ascii_alphabetic() {
                    alpha.push(a.to_ascii_lowercase());
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(Token::Alpha(alpha));
        } else {
            chars.next();
        }
    }
    tokens
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let ta = tokenize_version(a);
    let tb = tokenize_version(b);
    let len = ta.len().max(tb.len());
    for i in 0..len {
        match (ta.get(i), tb.get(i)) {
            (Some(Token::Num(x)), Some(Token::Num(y))) => match x.cmp(y) {
                Ordering::Equal => continue,
                ord => return ord,
            },
            (Some(Token::Alpha(x)), Some(Token::Alpha(y))) => match x.cmp(y) {
                Ordering::Equal => continue,
                ord => return ord,
            },
            (Some(Token::Num(_)), Some(Token::Alpha(_))) => return Ordering::Greater,
            (Some(Token::Alpha(_)), Some(Token::Num(_))) => return Ordering::Less,
            (Some(Token::Num(_)), None) => return Ordering::Greater,
            (Some(Token::Alpha(_)), None) => return Ordering::Less,
            (None, Some(Token::Num(_))) => return Ordering::Less,
            (None, Some(Token::Alpha(_))) => return Ordering::Greater,
            (None, None) => break,
        }
    }
    Ordering::Equal
}

pub fn is_newer_version(
    remote_ver: &str,
    remote_date: &str,
    remote_checksum: &str,
    local_ver: &str,
    local_date: &str,
    local_checksum: &str,
) -> bool {
    match compare_versions(remote_ver, local_ver) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => {
            if !remote_date.is_empty() && !local_date.is_empty() && remote_date > local_date {
                return true;
            }
            if !remote_checksum.is_empty()
                && !local_checksum.is_empty()
                && !remote_checksum.eq_ignore_ascii_case(local_checksum)
            {
                return true;
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_stores_out_of_launchers() {
        let mut cat: CatalogFile =
            serde_json::from_str(BUNDLED_CATALOG_JSON).expect("bundled catalog should parse");
        for app in &mut cat.apps {
            normalize_category(app);
        }

        let by_id: HashMap<&str, &str> = cat
            .apps
            .iter()
            .map(|a| (a.id.as_str(), a.category.as_str()))
            .collect();

        assert_eq!(by_id.get("brewstore"), Some(&"Stores"));
        assert_eq!(by_id.get("iz2s-cheese"), Some(&"Stores"));
        assert_eq!(by_id.get("sw2-store"), Some(&"Stores"));
        assert_eq!(by_id.get("switch2homebrew-store"), Some(&"Stores"));

        assert_eq!(by_id.get("n-launcher"), Some(&"Launchers"));
        assert_eq!(by_id.get("nx2-flow"), Some(&"Launchers"));
        assert_eq!(by_id.get("nx2-brerun"), Some(&"Launchers"));
        assert_eq!(by_id.get("seedswap"), Some(&"Launchers"));
        assert_eq!(by_id.get("sphaira"), Some(&"Launchers"));
    }

    #[test]
    fn normalizes_remote_launchers_categorized_stores() {
        let mut brewstore = CatalogApp {
            id: "brewstore".to_string(),
            name: "Brewstore".to_string(),
            filename: "brewstore.nro".to_string(),
            url: String::new(),
            version: "1.6.2".to_string(),
            last_update: "2026-12-15".to_string(),
            category: "Launchers".to_string(),
            author: String::new(),
            description: "Browse and download homebrew from configured repositories.".to_string(),
            install_type: "zip_auto".to_string(),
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
        };
        normalize_category(&mut brewstore);
        assert_eq!(brewstore.category, "Stores");
    }

    #[test]
    fn appends_cache_buster_to_catalog_urls() {
        assert_eq!(
            cache_busted_url("https://raw.githubusercontent.com/fsmirne/ns2-homebrew-store/main/catalog.json", 12345),
            "https://raw.githubusercontent.com/fsmirne/ns2-homebrew-store/main/catalog.json?t=12345"
        );
        assert_eq!(
            cache_busted_url("https://example.com/catalog.json?foo=1", 12345),
            "https://example.com/catalog.json?foo=1&t=12345"
        );
        assert_eq!(
            cache_busted_url("https://example.com/catalog.json#top", 12345),
            "https://example.com/catalog.json?t=12345#top"
        );
    }
}
