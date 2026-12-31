//! One-click updater checking GitHub Releases, verifying SHA-256 integrity
//! (from asset `digest` or companion `.sha256` file), and launching `--update`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptHash, BCryptOpenAlgorithmProvider,
};

use crate::net::Net;

const RELEASE_URL: &str = "https://api.github.com/repos/viettrieukhanh/Vellun/releases/latest";
pub const TEMP_PREFIX: &str = "Vellun-Update-";
const MIN_EXE_BYTES: usize = 500 * 1024;
const MAX_EXE_BYTES: u32 = 30 * 1024 * 1024;
const MAX_SHA_BYTES: u32 = 4096;

static UPDATING: AtomicBool = AtomicBool::new(false);

struct UpdatingGuard;
impl Drop for UpdatingGuard {
    fn drop(&mut self) {
        UPDATING.store(false, Ordering::Release);
    }
}

/// Verified release asset target returned by `pick_release_exe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseTarget {
    pub tag: String,
    pub exe_url: String,
    /// Expected lowercase 64-hex SHA-256 from GitHub `asset.digest`, if present.
    pub digest_sha256: Option<String>,
    /// Optional companion `.sha256` URL when `asset.digest` is absent.
    pub sha_url: Option<String>,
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

/// Parses a `"sha256:<64 hex>"` digest or a plain `<64 hex>  filename` line.
pub fn parse_sha256(text: &str) -> Option<String> {
    let s = text.trim();
    let token = s.strip_prefix("sha256:").or_else(|| s.strip_prefix("SHA256:")).unwrap_or(s);
    let hex = token.split_whitespace().next()?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Computes lowercase hex SHA-256 using Windows CNG (`BCryptHash`).
pub fn sha256_hex(bytes: &[u8]) -> Result<String, String> {
    let mut alg = BCRYPT_ALG_HANDLE::default();
    let mut hash = [0u8; 32];
    unsafe {
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, None, Default::default())
            .ok()
            .map_err(|e| format!("Lỗi khởi tạo SHA-256: {e}"))?;
        let status = BCryptHash(alg, None, bytes, &mut hash);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        status.ok().map_err(|e| format!("Lỗi tính SHA-256: {e}"))?;
    }
    Ok(hash.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), String> {
    let expected = parse_sha256(expected_hex).ok_or_else(|| "Mã kiểm tra SHA-256 không hợp lệ".to_string())?;
    let actual = sha256_hex(bytes)?;
    if actual != expected {
        return Err("Tệp cập nhật không khớp SHA-256".into());
    }
    Ok(())
}

pub fn pick_release_exe(release: &serde_json::Value, current: (u32, u32, u32)) -> Result<Option<ReleaseTarget>, String> {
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
    let mut chosen: Option<(i32, String, Option<String>)> = None;
    let mut sha_url: Option<String> = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else { continue };
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else { continue };
        let lower = name.to_ascii_lowercase();
        if !is_allowed_download_url(url) {
            continue;
        }
        if lower.ends_with(".sha256") && lower.contains("setup") {
            sha_url = Some(url.to_string());
            continue;
        }
        if !lower.ends_with(".exe") {
            continue;
        }
        let digest = asset.get("digest").and_then(|v| v.as_str()).and_then(parse_sha256);
        let score = if lower.contains("vellun") && lower.contains("setup") {
            4
        } else if lower.contains("dynamicsmooth") && lower.contains("setup") {
            3
        } else if lower.contains("setup") || lower.contains("vellun") || lower.contains("dynamicsmooth") {
            2
        } else {
            1
        };
        if chosen.as_ref().is_none_or(|(best, _, _)| score > *best) {
            chosen = Some((score, url.to_string(), digest));
        }
    }
    match chosen {
        Some((_, exe_url, digest_sha256)) => Ok(Some(ReleaseTarget { tag: tag.to_string(), exe_url, digest_sha256, sha_url })),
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

/// Checks GitHub Releases on a background thread and applies a SHA-256 verified update.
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
        let target = match pick_release_exe(&json, current) {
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
        let expected_sha = match (target.digest_sha256, target.sha_url) {
            (Some(d), _) => d,
            (None, Some(url)) => {
                let Some(raw) = net.bytes_up_to(&url, MAX_SHA_BYTES).ok().flatten() else {
                    on_status("Không tải được tệp SHA-256 kiểm tra".into(), true);
                    return;
                };
                let Some(h) = std::str::from_utf8(&raw).ok().and_then(parse_sha256) else {
                    on_status("Tệp SHA-256 không hợp lệ".into(), true);
                    return;
                };
                h
            }
            (None, None) => {
                on_status("Bản phát hành thiếu mã SHA-256 kiểm tra".into(), true);
                return;
            }
        };
        on_status(format!("Đang tải {}…", target.tag), false);
        let Ok(Some(bytes)) = net.bytes_up_to(&target.exe_url, MAX_EXE_BYTES) else {
            on_status("Tải bản cập nhật thất bại".into(), true);
            return;
        };
        if let Err(e) = verify_pe_bytes(&bytes).and_then(|()| verify_sha256(&bytes, &expected_sha)) {
            on_status(e, true);
            return;
        }
        let tmp = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}.exe", sanitize_tag(&target.tag)));
        if let Err(e) = std::fs::write(&tmp, &bytes) {
            on_status(format!("Không thể lưu tệp tạm: {e}"), true);
            return;
        }
        on_status(format!("Đang cài đặt {}…", target.tag), false);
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
    fn parses_and_verifies_sha256_digests() {
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(parse_sha256(&format!("sha256:{hex}")).as_deref(), Some(hex));
        assert_eq!(parse_sha256(&format!("{hex}  Vellun-Setup.exe")).as_deref(), Some(hex));
        assert_eq!(parse_sha256("sha256:short"), None);
        assert_eq!(sha256_hex(b"abc").as_deref(), Ok(hex));
        assert!(verify_sha256(b"abc", hex).is_ok());
        assert!(verify_sha256(b"abd", hex).is_err());
    }

    #[test]
    fn allows_only_github_https_downloads() {
        assert!(is_allowed_download_url("https://github.com/viettrieukhanh/Vellun/releases/download/v1.2.8/Vellun-Setup.exe"));
        assert!(is_allowed_download_url("https://objects.githubusercontent.com/github-production-release-asset/123"));
        assert!(is_allowed_download_url("https://release-assets.githubusercontent.com/123"));
        assert!(!is_allowed_download_url("http://github.com/foo.exe"));
        assert!(!is_allowed_download_url("https://evil.example.com/Setup.exe"));
    }

    #[test]
    fn picks_best_exe_with_digest_or_sha_asset() {
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let up_to_date = json!({
            "tag_name": "v1.2.7",
            "draft": false,
            "prerelease": false,
            "assets": [{ "name": "Vellun-Setup.exe", "browser_download_url": "https://github.com/a/b.exe" }]
        });
        assert_eq!(pick_release_exe(&up_to_date, (1, 2, 7)), Ok(None));

        let newer = json!({
            "tag_name": "v1.2.8",
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "Vellun-Setup.exe.sha256", "browser_download_url": "https://github.com/a/b.exe.sha256" },
                { "name": "helper.exe", "browser_download_url": "https://github.com/a/helper.exe" },
                {
                    "name": "Vellun-Setup.exe",
                    "browser_download_url": "https://github.com/a/Vellun-Setup.exe",
                    "digest": format!("sha256:{hex}")
                }
            ]
        });
        assert_eq!(
            pick_release_exe(&newer, (1, 2, 7)),
            Ok(Some(ReleaseTarget {
                tag: "v1.2.8".into(),
                exe_url: "https://github.com/a/Vellun-Setup.exe".into(),
                digest_sha256: Some(hex.into()),
                sha_url: Some("https://github.com/a/b.exe.sha256".into()),
            }))
        );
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
