use crate::catalog;
use crate::models::ProgressEvent;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio::sync::broadcast;

const GITHUB_REPO: &str = "fsmirne/ns2-homebrew-manager";
const RELEASE_BASE_DEFAULT: &str =
    "https://github.com/fsmirne/ns2-homebrew-manager/releases/download";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SelfUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub release_url: String,
    pub available: bool,
    pub staged: bool,
}

#[derive(Debug, Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn platform_asset_name() -> Option<&'static str> {
    if cfg!(target_os = "windows") {
        Some("ns2-hbmgr-windows-x64.exe")
    } else if cfg!(target_os = "macos") {
        Some("ns2-hbmgr-macos-arm64")
    } else if cfg!(target_os = "linux") {
        Some("ns2-hbmgr-linux-x64")
    } else {
        None
    }
}

/// Remove any leftover `<exe>.old` file from a previous Windows self-update.
/// Retries briefly in the background in case the previous process is still exiting.
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_backup_path(&exe);
        if old.exists() && fs::remove_file(&old).is_err() {
            std::thread::spawn(move || {
                for _ in 0..15 {
                    std::thread::sleep(Duration::from_millis(200));
                    if !old.exists() || fs::remove_file(&old).is_ok() {
                        break;
                    }
                }
            });
        }
    }
}

/// Resolve the executable path to launch when restarting.
/// On Windows, if the running binary was already renamed to `<exe>.old`, strip `.old`.
pub fn resolve_current_exe_for_restart() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("Could not determine current executable path")?;
    #[cfg(windows)]
    {
        let s = exe.to_string_lossy();
        if let Some(stripped) = s.strip_suffix(".old") {
            let candidate = PathBuf::from(stripped);
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    Ok(exe)
}

fn build_restart_args<I, S>(orig_args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut args: Vec<OsString> = orig_args.into_iter().map(Into::into).collect();
    if !args.iter().any(|a| a == "--no-browser") {
        args.push(OsString::from("--no-browser"));
    }
    args
}

/// Launch the newly installed binary with the same CLI arguments plus `--no-browser`.
/// Must be called after the HTTP listener has been dropped so the port is free.
pub fn spawn_replacement(exe_path: &Path) -> Result<()> {
    let args = build_restart_args(std::env::args_os().skip(1));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new(exe_path).args(&args).exec();
        Err(anyhow!(
            "Failed to exec updated binary {}: {}",
            exe_path.display(),
            err
        ))
    }

    #[cfg(windows)]
    {
        Command::new(exe_path)
            .args(&args)
            .spawn()
            .with_context(|| format!("Failed to spawn updated binary {}", exe_path.display()))?;
        Ok(())
    }
}

fn old_backup_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

fn emit(tx: &broadcast::Sender<ProgressEvent>, kind: &str, msg: impl Into<String>) {
    let _ = tx.send(ProgressEvent {
        kind: kind.to_string(),
        message: msg.into(),
        current: None,
        total: None,
    });
}

/// Query GitHub Releases for the latest version of ns2-homebrew-manager.
pub async fn check_latest_release(client: &reqwest::Client) -> Result<SelfUpdateInfo> {
    let cur = current_version().to_string();
    let api_url = format!("https://api.github.com/repos/{}/releases/latest", GITHUB_REPO);
    let resp = client
        .get(&api_url)
        .header("User-Agent", format!("ns2-homebrew-manager/{}", cur))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?;

    let rel: GithubLatestRelease = resp.json().await?;
    if rel.draft || rel.prerelease || rel.tag_name.trim().is_empty() {
        return Ok(SelfUpdateInfo {
            current_version: cur,
            latest_version: String::new(),
            release_url: String::new(),
            available: false,
            staged: false,
        });
    }

    let latest = rel.tag_name.trim().to_string();
    let available = catalog::compare_versions(&latest, &cur) == Ordering::Greater;
    let release_url = if rel.html_url.is_empty() {
        format!("https://github.com/{}/releases/tag/{}", GITHUB_REPO, latest)
    } else {
        rel.html_url
    };

    Ok(SelfUpdateInfo {
        current_version: cur,
        latest_version: latest,
        release_url,
        available,
        staged: false,
    })
}

/// Parse standard `sha256sum` output ("<64hex>  <filename>" or "<64hex> *<filename>").
pub fn find_checksum_in_manifest(text: &str, filename: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.len() < 66 {
            continue;
        }
        let hex_part = &line[..64];
        if !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let rest = &line[64..];
        if !rest.starts_with(' ') && !rest.starts_with('\t') {
            continue;
        }
        let mut name = rest.trim_start_matches([' ', '\t']);
        if let Some(stripped) = name.strip_prefix('*') {
            name = stripped;
        }
        if let Some(stripped) = name.strip_prefix("./") {
            name = stripped;
        }
        if name.trim() == filename {
            return Some(hex_part.to_ascii_lowercase());
        }
    }
    None
}

/// Download the latest release binary for the current OS, verify its SHA-256
/// against `checksums.txt`, and replace the running executable in place.
pub async fn perform_self_update(
    client: &reqwest::Client,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<(SelfUpdateInfo, PathBuf)> {
    let asset_name = platform_asset_name()
        .ok_or_else(|| anyhow!("Self-update is not supported on this platform"))?;

    let exe_path = std::env::current_exe()
        .context("Could not determine current executable path for self-update")?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| anyhow!("Invalid executable directory"))?;

    emit(tx, "self_update", "Checking latest NS2 Homebrew Manager release...");
    let info = check_latest_release(client)
        .await
        .context("Failed to check latest GitHub release")?;

    if !info.available {
        return Err(anyhow!(
            "Already up to date (v{})",
            info.current_version
        ));
    }

    let tag = &info.latest_version;
    let base = std::env::var("NS2_HBMGR_RELEASE_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| RELEASE_BASE_DEFAULT.to_string());
    let base = base.trim_end_matches('/');

    let checksums_url = format!("{}/{}/checksums.txt", base, tag);
    let binary_url = format!("{}/{}/{}", base, tag, asset_name);

    emit(tx, "self_update", format!("Fetching checksums for {}...", tag));
    let checksums_text = client
        .get(&checksums_url)
        .header("User-Agent", format!("ns2-homebrew-manager/{}", current_version()))
        .send()
        .await
        .with_context(|| format!("Failed to fetch {}", checksums_url))?
        .error_for_status()
        .with_context(|| {
            format!(
                "Release {} artifacts are not published yet. Please try again in a minute.",
                tag
            )
        })?
        .text()
        .await?;

    let expected_sha = find_checksum_in_manifest(&checksums_text, asset_name).ok_or_else(|| {
        anyhow!(
            "checksums.txt for {} does not contain an entry for {}",
            tag,
            asset_name
        )
    })?;

    // Stage into the executable's own directory so atomic rename stays on the same filesystem
    let tmp_path = exe_dir.join(format!(".ns2-hbmgr-update-{}.part", std::process::id()));
    let mut tmp_file = File::create(&tmp_path).with_context(|| {
        format!(
            "Cannot write to {} (check folder permissions)",
            exe_dir.display()
        )
    })?;

    emit(tx, "self_update", format!("Downloading {} ({})...", asset_name, tag));
    let download_res: Result<String> = async {
        let resp = client
            .get(&binary_url)
            .header("User-Agent", format!("ns2-homebrew-manager/{}", current_version()))
            .send()
            .await
            .with_context(|| format!("Failed to download {}", binary_url))?
            .error_for_status()
            .with_context(|| format!("HTTP error downloading {}", binary_url))?;

        let mut hasher = Sha256::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            hasher.update(&bytes);
            tmp_file.write_all(&bytes)?;
        }
        tmp_file.flush()?;
        Ok(hex::encode(hasher.finalize()))
    }
    .await;

    drop(tmp_file);

    let actual_sha = match download_res {
        Ok(sha) => sha,
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };

    if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
        let _ = fs::remove_file(&tmp_path);
        return Err(anyhow!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            asset_name,
            expected_sha,
            actual_sha
        ));
    }

    emit(tx, "self_update", format!("Installing {}...", tag));
    if let Err(e) = replace_executable(&tmp_path, &exe_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    emit(
        tx,
        "self_update_done",
        format!(
            "Updated NS2 Homebrew Manager to {}. Restarting...",
            tag
        ),
    );

    Ok((
        SelfUpdateInfo {
            staged: true,
            ..info
        },
        exe_path,
    ))
}

fn replace_executable(new_tmp: &Path, exe_path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let old_path = old_backup_path(exe_path);
        if old_path.exists() {
            let _ = fs::remove_file(&old_path);
        }
        fs::rename(exe_path, &old_path).with_context(|| {
            format!(
                "Failed to move running executable {} to .old",
                exe_path.display()
            )
        })?;
        if let Err(e) = fs::rename(new_tmp, exe_path) {
            // Roll back on failure
            let _ = fs::rename(&old_path, exe_path);
            return Err(anyhow!("Failed to place new executable: {}", e));
        }
        Ok(())
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(new_tmp, fs::Permissions::from_mode(0o755))
            .context("Failed to mark updated binary executable")?;
        fs::rename(new_tmp, exe_path).with_context(|| {
            format!("Failed to replace executable {}", exe_path.display())
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_checksums_manifest() {
        let manifest = "\
0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  ns2-hbmgr-windows-x64.exe
fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210 *./ns2-hbmgr-linux-x64
";
        assert_eq!(
            find_checksum_in_manifest(manifest, "ns2-hbmgr-windows-x64.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            find_checksum_in_manifest(manifest, "ns2-hbmgr-linux-x64").as_deref(),
            Some("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210")
        );
        assert_eq!(
            find_checksum_in_manifest(manifest, "ns2-hbmgr-macos-arm64"),
            None
        );
    }

    #[test]
    fn restart_args_append_no_browser_once() {
        let args = build_restart_args(["--port", "9000"]);
        assert_eq!(
            args,
            vec![
                OsString::from("--port"),
                OsString::from("9000"),
                OsString::from("--no-browser"),
            ]
        );

        let already = build_restart_args(["--no-browser", "--port", "9000"]);
        assert_eq!(
            already,
            vec![
                OsString::from("--no-browser"),
                OsString::from("--port"),
                OsString::from("9000"),
            ]
        );
    }
}
