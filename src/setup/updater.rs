//! One-click updater checking GitHub Releases, downloading the verified
//! setup executable to `%TEMP%`, and launching `--update <install_dir>`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::net::Net;

const RELEASE_URL: &str = "https://api.github.com/repos/viettrieukhanh/DynamicSmooth/releases/latest";
pub const TEMP_PREFIX: &str = "DynamicSmooth-Update-";
const MIN_EXE_BYTES: usize = 500 * 1024;
const MAX_EXE_BYTES: u32 = 30 * 1024 * 1024;

static UPDATING: AtomicBool = AtomicBool::new(false);

struct UpdatingGuard;
impl Drop for UpdatingGuard {
    fn drop(&mut self) {
        UPDATING.store(false, Ordering::Release);
    }
}

pub fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let s = tag.trim().strip_prefix('v').or_else(|| tag.trim().strip_prefix('V')).unwrap_or(tag.trim());
    let mut parts = s.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_allowed_download_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    host.eq_ignore_ascii_case("github.com")
        || host.eq_ignore_ascii_case("objects.githubusercontent.com")
        || host.eq_ignore_ascii_case("release-assets.githubusercontent.com")
}

pub fn pick_release_exe(release: &serde_json::Value, current: (u32, u32, u32)) -> Result<Option<(String, String)>, String> {
    if release.get("draft").and_then(|v| v.as_bool()).unwrap_or(false)
        || release.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false)
    {
        return Ok(None);
    }
    let Some(tag) = release.get("tag_name").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    let Some(remote) = parse_semver(tag) else {
        return Ok(None);
    };
    if remote <= current {
        return Ok(None);
    }
    let assets = release.get("assets").and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or(&[]);
    let mut chosen: Option<(i32, String)> = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else { continue };
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else { continue };
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".exe") || !is_allowed_download_url(url) {
            continue;
        }
        let score = if lower.contains("dynamicsmooth") && lower.contains("setup") {
            3
        } else if lower.contains("setup") || lower.contains("dynamicsmooth") {
            2
        } else {
            1
        };
        if chosen.as_ref().is_none_or(|(best, _)| score > *best) {
            chosen = Some((score, url.to_string()));
        }
    }
    match chosen {
        Some((_, url)) => Ok(Some((tag.to_string(), url))),
        None => Err("Bản phát hành mới chưa đính kèm tệp cài .exe".into()),
    }
}

pub fn verify_pe_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < MIN_EXE_BYTES || bytes.len() > MAX_EXE_BYTES as usize || !bytes.starts_with(b"MZ") {
        return Err("Tệp cập nhật không hợp lệ".into());
    }
    Ok(())
}

fn is_dev_dir(dir: &Path) -> bool {
    let Some(last) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(parent) = dir.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) else {
        return false;
    };
    parent.eq_ignore_ascii_case("target") && (last.eq_ignore_ascii_case("debug") || last.eq_ignore_ascii_case("release"))
}

fn sanitize_tag(tag: &str) -> String {
    tag.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect()
}

/// Checks GitHub Releases on a background thread and applies an update if available.
pub fn start_manual_update(on_status: impl Fn(String, bool) + Send + Sync + 'static) {
    if crate::store::STORE {
        on_status("Bản Microsoft Store tự cập nhật qua Store".into(), false);
        return;
    }
    if UPDATING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    crate::net::spawn("updater", move || {
        let _guard = UpdatingGuard;
        let Some(install_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else {
            on_status("Không tìm thấy thư mục cài đặt".into(), true);
            return;
        };
        if is_dev_dir(&install_dir) {
            on_status("Không thể cập nhật từ bản phát triển".into(), true);
            return;
        }
        if !install_dir.join(super::install::EXE).is_file() {
            on_status("Không tìm thấy thư mục cài đặt".into(), true);
            return;
        }
        on_status("Đang kiểm tra bản cập nhật…".into(), false);
        let Ok(net) = Net::new() else {
            on_status("Không thể kết nối GitHub".into(), true);
            return;
        };
        let Ok(Some(json)) = net.json(RELEASE_URL) else {
            on_status("Không thể kết nối GitHub".into(), true);
            return;
        };
        let current = parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0));
        let (tag, url) = match pick_release_exe(&json, current) {
            Ok(Some(v)) => v,
            Ok(None) => {
                on_status(format!("Đã là bản mới nhất (v{})", env!("CARGO_PKG_VERSION")), false);
                return;
            }
            Err(e) => {
                on_status(e, true);
                return;
            }
        };
        on_status(format!("Đang tải {tag}…"), false);
        let Ok(Some(bytes)) = net.bytes_up_to(&url, MAX_EXE_BYTES) else {
            on_status("Tải bản cập nhật thất bại".into(), true);
            return;
        };
        if let Err(e) = verify_pe_bytes(&bytes) {
            on_status(e, true);
            return;
        }
        let tmp = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}.exe", sanitize_tag(&tag)));
        if let Err(e) = std::fs::write(&tmp, &bytes) {
            on_status(format!("Không thể lưu tệp tạm: {e}"), true);
            return;
        }
        on_status(format!("Đang cài đặt {tag}…"), false);
        if let Err(e) = super::install::start_setup(&tmp, super::UPDATE, &install_dir) {
            let _ = std::fs::remove_file(&tmp);
            on_status(format!("Cài đặt thất bại: {e}"), true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_semver_tags_strictly() {
        assert_eq!(parse_semver("v1.2.7"), Some((1, 2, 7)));
        assert_eq!(parse_semver("1.2.6"), Some((1, 2, 6)));
        assert_eq!(parse_semver(" V2.0.10 "), Some((2, 0, 10)));
        assert_eq!(parse_semver("v1.2.7-beta.1"), None);
        assert_eq!(parse_semver("1.2"), None);
    }

    #[test]
    fn allows_only_github_https_downloads() {
        assert!(is_allowed_download_url("https://github.com/viettrieukhanh/DynamicSmooth/releases/download/v1.2.7/DynamicSmooth-Setup.exe"));
        assert!(is_allowed_download_url("https://objects.githubusercontent.com/github-production-release-asset/123"));
        assert!(is_allowed_download_url("https://release-assets.githubusercontent.com/123"));
        assert!(!is_allowed_download_url("http://github.com/foo.exe"));
        assert!(!is_allowed_download_url("https://evil.example.com/Setup.exe"));
    }

    #[test]
    fn picks_best_exe_or_reports_up_to_date() {
        let up_to_date = json!({
            "tag_name": "v1.2.6",
            "draft": false,
            "prerelease": false,
            "assets": [{ "name": "DynamicSmooth-Setup.exe", "browser_download_url": "https://github.com/a/b.exe" }]
        });
        assert_eq!(pick_release_exe(&up_to_date, (1, 2, 6)), Ok(None));

        let draft = json!({
            "tag_name": "v1.2.7",
            "draft": true,
            "prerelease": false,
            "assets": [{ "name": "DynamicSmooth-Setup.exe", "browser_download_url": "https://github.com/a/b.exe" }]
        });
        assert_eq!(pick_release_exe(&draft, (1, 2, 6)), Ok(None));

        let newer = json!({
            "tag_name": "v1.2.7",
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "DynamicSmooth-v1.2.7-Setup.zip", "browser_download_url": "https://github.com/a/b.zip" },
                { "name": "helper.exe", "browser_download_url": "https://github.com/a/helper.exe" },
                { "name": "DynamicSmooth-Setup.exe", "browser_download_url": "https://github.com/a/DynamicSmooth-Setup.exe" }
            ]
        });
        assert_eq!(
            pick_release_exe(&newer, (1, 2, 6)),
            Ok(Some(("v1.2.7".into(), "https://github.com/a/DynamicSmooth-Setup.exe".into())))
        );

        let no_exe = json!({
            "tag_name": "v1.2.7",
            "draft": false,
            "prerelease": false,
            "assets": [{ "name": "DynamicSmooth-v1.2.7-Setup.zip", "browser_download_url": "https://github.com/a/b.zip" }]
        });
        assert!(pick_release_exe(&no_exe, (1, 2, 6)).is_err());
    }

    #[test]
    fn verifies_pe_header_and_size() {
        assert!(verify_pe_bytes(b"MZshort").is_err());
        let mut not_mz = vec![0u8; MIN_EXE_BYTES];
        not_mz[0] = b'X';
        assert!(verify_pe_bytes(&not_mz).is_err());
        let mut valid = vec![0u8; MIN_EXE_BYTES];
        valid[0] = b'M';
        valid[1] = b'Z';
        assert!(verify_pe_bytes(&valid).is_ok());
    }
}
