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

#[derive(Debug, serde::Deserialize)]
struct HpakRepoFile {
    #[serde(default)]
    name: String,
    packages: Vec<HpakPackage>,
}

#[derive(Debug, serde::Deserialize)]
struct HpakPackage {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    details: String,
    #[serde(default)]
    license: String,
    #[serde(default)]
    changelog: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    file: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    direct_url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    size: u64,
    #[serde(default, alias = "UpdateDateTime", alias = "updated")]
    updated: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    dependencies: HashMap<String, String>,
    #[serde(default, alias = "requiredDeletion")]
    required_deletion: Vec<String>,
    #[serde(default, alias = "userDeletion")]
    user_deletion: Vec<String>,
    #[serde(default)]
    screenshots: Vec<String>,
    #[serde(default, alias = "video")]
    video_url: String,
}

fn normalize_hpak_sd_path(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace('\\', "/");
    for prefix in ["sdmc:", "SDMC:", "sd:", "SD:"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    let trimmed = s.trim_matches('/');
    if trimmed.is_empty() || trimmed.split('/').any(|part| part == "..") {
        return None;
    }
    Some(trimmed.to_string())
}

fn parse_hpak_date(raw: &str) -> String {
    let s = raw.trim();
    // DD/MM/YYYY ...
    if s.len() >= 10 && &s[2..3] == "/" && &s[5..6] == "/" {
        return format!("{}-{}-{}", &s[6..10], &s[3..5], &s[0..2]);
    }
    if s.len() >= 10 && &s[4..5] == "-" && &s[7..8] == "-" {
        return s[..10].to_string();
    }
    String::new()
}

fn parse_catalog_json(text: &str) -> Result<CatalogFile> {
    // 1. Check if this is an hpak repo.json (`{"packages": [...]}`)
    if let Ok(hpak) = serde_json::from_str::<HpakRepoFile>(text) {
        let mut apps = Vec::new();
        for pkg in hpak.packages {
            let dl_url = if !pkg.source.trim().is_empty() {
                pkg.source.trim().to_string()
            } else {
                pkg.direct_url.trim().to_string()
            };
            let filename = pkg.file.trim().to_string();
            if dl_url.is_empty() || filename.is_empty() {
                continue;
            }
            let lower_file = filename.to_ascii_lowercase();
            let install_type = if lower_file.ends_with(".zip") {
                "zip_sd_root"
            } else if lower_file.ends_with(".nro") {
                "nro"
            } else {
                "file"
            }
            .to_string();
            let install_dir = normalize_hpak_sd_path(&pkg.path).unwrap_or_default();
            let required_deletions = pkg
                .required_deletion
                .iter()
                .filter_map(|p| normalize_hpak_sd_path(p))
                .collect();
            let user_deletions = pkg
                .user_deletion
                .iter()
                .filter_map(|p| normalize_hpak_sd_path(p))
                .collect();
            let mut notes = String::new();
            if !pkg.details.trim().is_empty() {
                notes.push_str(pkg.details.trim());
            }
            if !pkg.changelog.trim().is_empty() && pkg.changelog.trim() != "N/A" {
                if !notes.is_empty() {
                    notes.push_str("\n\n");
                }
                notes.push_str(pkg.changelog.trim());
            }
            let id = pkg
                .name
                .trim()
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string();
            apps.push(CatalogApp {
                id: if id.is_empty() { pkg.name.clone() } else { id },
                name: if pkg.title.trim().is_empty() {
                    pkg.name.clone()
                } else {
                    pkg.title.trim().to_string()
                },
                filename,
                url: dl_url.clone(),
                version: pkg.version.trim().to_string(),
                last_update: parse_hpak_date(&pkg.updated),
                category: if pkg.category.trim().is_empty() {
                    "Tools".to_string()
                } else {
                    pkg.category.trim().to_string()
                },
                author: pkg.author.trim().to_string(),
                description: pkg.description.trim().to_string(),
                install_type,
                install_dir,
                exclusive_group: String::new(),
                fork_group: String::new(),
                is_fork: false,
                is_prerelease: false,
                upstream_repo: String::new(),
                size: pkg.size,
                checksum: pkg.sha256.trim().to_ascii_lowercase(),
                icon_url: pkg.icon.trim().to_string(),
                source: if pkg.url.trim().is_empty() {
                    dl_url
                } else {
                    pkg.url.trim().to_string()
                },
                release_notes: notes,
                source_id: String::new(),
                source_name: String::new(),
                hpak_id: pkg.name.trim().to_string(),
                license: pkg.license.trim().to_string(),
                dependencies: pkg.dependencies,
                required_deletions,
                user_deletions,
                screenshots: pkg.screenshots,
                video_url: pkg.video_url.trim().to_string(),
            });
        }
        return Ok(CatalogFile {
            schema_version: 1,
            name: if hpak.name.trim().is_empty() {
                "hpak Repository".to_string()
            } else {
                hpak.name.trim().to_string()
            },
            description: String::new(),
            updated_at: String::new(),
            apps,
        });
    }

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
            hpak_id: String::new(),
            license: String::new(),
            dependencies: HashMap::new(),
            required_deletions: Vec::new(),
            user_deletions: Vec::new(),
            screenshots: Vec::new(),
            video_url: String::new(),
        };
        normalize_category(&mut brewstore);
        assert_eq!(brewstore.category, "Stores");
    }

    #[test]
    fn parses_hpak_repo_json() {
        let raw = r#"{
            "name": "Ouncebrew Community",
            "packages": [
                {
                    "name": "dkc2recomp-nx",
                    "title": "DKC2 Recomp",
                    "author": "Community",
                    "description": "DKC2 port",
                    "license": "MIT",
                    "category": "Games",
                    "url": "https://github.com/example/dkc2",
                    "version": "1.0.0",
                    "file": "dkc2.nro",
                    "path": "sdmc:/switch/dkc2/",
                    "source": "https://github.com/example/dkc2/releases/download/v1.0.0/dkc2.nro",
                    "sha256": "ABCDEF",
                    "size": 1234,
                    "UpdateDateTime": "25/11/2026 12:00",
                    "dependencies": { "sdl3": "3.4.x.x" },
                    "requiredDeletion": ["sdmc:/kaihen/lib/old.so"],
                    "userDeletion": ["sdmc:/switch/dkc2/"]
                }
            ]
        }"#;
        let cat = parse_catalog_json(raw).unwrap();
        assert_eq!(cat.name, "Ouncebrew Community");
        assert_eq!(cat.apps.len(), 1);
        let app = &cat.apps[0];
        assert_eq!(app.id, "dkc2recomp-nx");
        assert_eq!(app.hpak_id, "dkc2recomp-nx");
        assert_eq!(app.install_dir, "switch/dkc2");
        assert_eq!(app.last_update, "2026-11-25");
        assert_eq!(app.checksum, "abcdef");
        assert_eq!(app.dependencies.get("sdl3").map(|s| s.as_str()), Some("3.4.x.x"));
        assert_eq!(app.required_deletions, vec!["kaihen/lib/old.so"]);
        assert_eq!(app.user_deletions, vec!["switch/dkc2"]);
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
