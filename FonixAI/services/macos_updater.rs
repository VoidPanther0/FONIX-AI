// Port of FONIX-GEN1/Fonix/services/macos-updater.js.
//
// The parts of the macOS updater that stand alone: parsing electron-builder's
// latest-mac.yml, comparing versions, reading the feed URL and deriving the
// running .app bundle path.
// Not ported: HTTP download, SHA512 verification, ditto extraction, the .app
// swap and relaunch (they need Electron, the network and macOS).

use std::path::{Path, PathBuf};

pub const DEFAULT_FEED_URL: &str = "";
pub const CHANNEL_FILE: &str = "latest-mac.yml";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInfo {
    pub version: String,
    pub zip_url: String,
    pub zip_sha: String,
    pub zip_size: u64,
}

/// Feed URL from resources/app-update.yml (packaged apps carry it there).
pub fn get_feed_url(resources_path: Option<&Path>) -> String {
    if let Some(resources) = resources_path {
        if let Ok(text) = std::fs::read_to_string(resources.join("app-update.yml")) {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("url:") {
                    let token = rest.trim().split_whitespace().next().unwrap_or("");
                    let value = token.replace(|c: char| c == '\'' || c == '"', "");
                    let value = value.trim_end_matches('/');
                    if !value.is_empty() {
                        return value.to_string();
                    }
                }
            }
        }
    }
    DEFAULT_FEED_URL.to_string()
}

/// Minimal parser for latest-mac.yml: version + the .zip entry (url, sha512, size).
pub fn parse_channel_yml(text: &str) -> Result<ChannelInfo, String> {
    let version = text
        .lines()
        .find_map(|line| line.strip_prefix("version:").map(str::trim))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "latest-mac.yml: version missing".to_string())?
        .to_string();

    let mut zip_url: Option<String> = None;
    let mut zip_sha = String::new();
    let mut zip_size = 0u64;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(after_dash) = line.trim_start().strip_prefix('-') else { continue };
        let Some(url_part) = after_dash.trim_start().strip_prefix("url:") else { continue };
        let url = url_part.trim();
        let mut sha = String::new();
        let mut size = 0u64;
        while let Some(next) = lines.peek().copied() {
            let trimmed = next.trim_start();
            if let Some(value) = trimmed.strip_prefix("sha512:") {
                sha = value.trim().to_string();
            } else if let Some(value) = trimmed.strip_prefix("size:") {
                size = value.trim().parse().unwrap_or(0);
            } else {
                break;
            }
            lines.next();
        }
        if url.ends_with(".zip") && !sha.is_empty() {
            zip_url = Some(url.to_string());
            zip_sha = sha;
            zip_size = size;
            break;
        }
    }

    // Older layouts keep path/sha512 at the top level.
    if zip_url.is_none() {
        let path = text
            .lines()
            .find_map(|line| line.strip_prefix("path:").map(str::trim))
            .unwrap_or("");
        let sha = text
            .lines()
            .find_map(|line| line.strip_prefix("sha512:").map(str::trim))
            .unwrap_or("");
        if path.ends_with(".zip") {
            zip_url = Some(path.to_string());
            zip_sha = sha.to_string();
        }
    }

    let zip_url = zip_url.ok_or_else(|| "latest-mac.yml: no .zip entry found".to_string())?;
    Ok(ChannelInfo { version, zip_url, zip_sha, zip_size })
}

/// parseInt: leading digits only, anything else counts as 0.
fn js_parse_int(text: &str) -> i64 {
    let text = text.trim_start();
    let (sign, rest) = if let Some(rest) = text.strip_prefix('-') {
        (-1, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (1, rest)
    } else {
        (1, text)
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let value = digits.parse::<i64>().unwrap_or(0);
    if value == 0 { 0 } else { sign * value }
}

/// Equal is not newer, so there are no downgrades either.
pub fn is_newer_version(remote: &str, local: &str) -> bool {
    let a: Vec<i64> = remote.split('.').map(js_parse_int).collect();
    let b: Vec<i64> = local.split('.').map(js_parse_int).collect();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x > y {
            return true;
        }
        if x < y {
            return false;
        }
    }
    false
}

fn app_bundle_path_from(exe: &Path) -> Option<PathBuf> {
    // .../Fonix.app/Contents/MacOS/Fonix → .../Fonix.app
    let text = exe.to_string_lossy();
    let index = text.find(".app/Contents/")?;
    Some(PathBuf::from(&text[..index + 4]))
}

/// Running .app bundle path, derived from the executable path.
pub fn current_app_bundle_path() -> Option<PathBuf> {
    app_bundle_path_from(&std::env::current_exe().ok()?)
}

// ── Public wiring (mirrors the renderer contract) ───────────────────────

fn unavailable() -> Result<(), String> {
    Err("macOS updater is not available in this build".to_string())
}

/// Electron IPC handlers, `update-status` events and the first check.
pub fn setup_mac_updater() -> Result<(), String> {
    unavailable()
}

pub fn set_mac_auto_download(_enabled: bool) -> Result<(), String> {
    unavailable()
}

pub fn mac_download_update() -> Result<(), String> {
    unavailable()
}

pub fn quit_and_install() -> Result<(), String> {
    unavailable()
}

#[cfg(test)]
mod tests {
    use super::*;

    const YML: &str = "version: 1.4.2\nfiles:\n  - url: Fonix-1.4.2-arm64.dmg\n    sha512: ZG1n\n    size: 11\n  - url: Fonix-1.4.2-arm64.zip\n    sha512: WipTaA==\n    size: 2222\npath: Fonix-1.4.2-arm64.zip\nsha512: WipTaA==\nreleaseDate: '2026-12-21T10:00:00.000Z'\n";

    #[test]
    fn channel_yml_picks_the_zip_entry() {
        let info = parse_channel_yml(YML).unwrap();
        assert_eq!(info.version, "1.4.2");
        assert_eq!(info.zip_url, "Fonix-1.4.2-arm64.zip");
        assert_eq!(info.zip_sha, "WipTaA==");
        assert_eq!(info.zip_size, 2222);
        assert!(parse_channel_yml("files: []\n").unwrap_err().contains("version missing"));
        assert!(parse_channel_yml("version: 1.0.0\n").unwrap_err().contains("no .zip entry"));
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer_version("1.10.0", "1.9.9"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.1"));
        assert!(is_newer_version("2", "1.9.9"));
    }

    #[test]
    fn app_bundle_is_cut_at_the_bundle() {
        let exe = Path::new("/Applications/Fonix.app/Contents/MacOS/Fonix");
        assert_eq!(app_bundle_path_from(exe), Some(PathBuf::from("/Applications/Fonix.app")));
        assert_eq!(app_bundle_path_from(Path::new("/usr/bin/tool")), None);
    }
}
