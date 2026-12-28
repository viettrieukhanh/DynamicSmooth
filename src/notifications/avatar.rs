//! Reads notification sender avatars/images read-only from Windows'
//! `wpndatabase.db` using the built-in `winsqlite3.dll` (no extra crate).
//! Falls back silently to an empty map if the DLL or database is absent.

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_NOMUTEX: c_int = 0x0000_8000;

fn decode_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn percent_decode_utf8(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize_local_image(raw: &str) -> Option<String> {
    let unescaped = decode_xml_entities(raw.trim());
    let lower = unescaped.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ms-appx://")
        || lower.starts_with("ms-appdata://")
        || lower.starts_with("ms-resource:")
    {
        return None;
    }
    let path = if let Some(rest) = unescaped.strip_prefix("file:///").or_else(|| unescaped.strip_prefix("FILE:///")) {
        let decoded = percent_decode_utf8(rest).replace('/', "\\");
        decoded.split(['?', '#']).next().unwrap_or(&decoded).to_string()
    } else {
        unescaped
    };
    (!path.is_empty()).then_some(path)
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{name}=");
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&needle) {
        let abs = from + pos;
        let prev_ok = abs == 0 || tag.as_bytes()[abs - 1].is_ascii_whitespace();
        if !prev_ok {
            from = abs + needle.len();
            continue;
        }
        let val_start = abs + needle.len();
        let rest = &tag[val_start..];
        let quote = rest.as_bytes().first().copied()?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        let inner = &rest[1..];
        let end = inner.find(quote as char)?;
        return Some(inner[..end].to_string());
    }
    None
}

/// Extracts a local avatar/image path from a Windows toast XML payload,
/// preferring `placement="appLogoOverride"` over other `<image>` tags.
pub fn extract_toast_image_path(xml: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    let lower = xml.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("<image") {
        let start = from + pos;
        let Some(rel_end) = xml[start..].find('>') else { break };
        let tag = &xml[start..start + rel_end + 1];
        if let Some(src) = extract_attr(tag, "src").and_then(|s| normalize_local_image(&s)) {
            let placement = extract_attr(tag, "placement").unwrap_or_default();
            if placement.eq_ignore_ascii_case("appLogoOverride") {
                return Some(src);
            }
            if fallback.is_none() {
                fallback = Some(src);
            }
        }
        from = start + rel_end + 1;
    }
    fallback
}

fn wpndb_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("Microsoft").join("Windows").join("Notifications").join("wpndatabase.db"))
}

type SqliteDb = c_void;
type SqliteStmt = c_void;
type OpenV2Fn = unsafe extern "C" fn(*const c_char, *mut *mut SqliteDb, c_int, *const c_char) -> c_int;
type BusyTimeoutFn = unsafe extern "C" fn(*mut SqliteDb, c_int) -> c_int;
type PrepareV2Fn = unsafe extern "C" fn(*mut SqliteDb, *const c_char, c_int, *mut *mut SqliteStmt, *mut *const c_char) -> c_int;
type BindIntFn = unsafe extern "C" fn(*mut SqliteStmt, c_int, c_int) -> c_int;
type StepFn = unsafe extern "C" fn(*mut SqliteStmt) -> c_int;
type ColBlobFn = unsafe extern "C" fn(*mut SqliteStmt, c_int) -> *const c_void;
type ColBytesFn = unsafe extern "C" fn(*mut SqliteStmt, c_int) -> c_int;
type FinalizeFn = unsafe extern "C" fn(*mut SqliteStmt) -> c_int;
type CloseFn = unsafe extern "C" fn(*mut SqliteDb) -> c_int;

unsafe fn sym<T>(lib: windows::Win32::Foundation::HMODULE, name: PCSTR) -> Option<T> {
    let ptr = unsafe { GetProcAddress(lib, name) }?;
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

/// Looks up local avatar/image file paths for notification `ids` in `wpndatabase.db`.
pub fn lookup_avatars(ids: &[u32]) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let Some(db_path) = wpndb_path().filter(|p| p.is_file()) else {
        return out;
    };
    let Ok(c_path) = CString::new(db_path.to_string_lossy().as_bytes()) else {
        return out;
    };
    let Ok(lib) = (unsafe { LoadLibraryW(w!("winsqlite3.dll")) }) else {
        return out;
    };

    unsafe {
        let res = (|| -> Option<()> {
            let open_v2: OpenV2Fn = sym(lib, PCSTR(c"sqlite3_open_v2".as_ptr().cast()))?;
            let busy_timeout: BusyTimeoutFn = sym(lib, PCSTR(c"sqlite3_busy_timeout".as_ptr().cast()))?;
            let prepare_v2: PrepareV2Fn = sym(lib, PCSTR(c"sqlite3_prepare_v2".as_ptr().cast()))?;
            let bind_int: BindIntFn = sym(lib, PCSTR(c"sqlite3_bind_int".as_ptr().cast()))?;
            let step: StepFn = sym(lib, PCSTR(c"sqlite3_step".as_ptr().cast()))?;
            let col_blob: ColBlobFn = sym(lib, PCSTR(c"sqlite3_column_blob".as_ptr().cast()))?;
            let col_bytes: ColBytesFn = sym(lib, PCSTR(c"sqlite3_column_bytes".as_ptr().cast()))?;
            let finalize: FinalizeFn = sym(lib, PCSTR(c"sqlite3_finalize".as_ptr().cast()))?;
            let close: CloseFn = sym(lib, PCSTR(c"sqlite3_close".as_ptr().cast()))?;

            let mut db: *mut SqliteDb = std::ptr::null_mut();
            if open_v2(c_path.as_ptr(), &mut db, SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX, std::ptr::null()) != SQLITE_OK || db.is_null() {
                if !db.is_null() {
                    close(db);
                }
                return None;
            }
            busy_timeout(db, 100);

            let sql = c"SELECT Payload FROM Notification WHERE Id = ?1";
            let mut stmt: *mut SqliteStmt = std::ptr::null_mut();
            if prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null() {
                for &id in ids {
                    if bind_int(stmt, 1, id as c_int) == SQLITE_OK && step(stmt) == SQLITE_ROW {
                        let ptr = col_blob(stmt, 0);
                        let len = col_bytes(stmt, 0);
                        if !ptr.is_null() && len > 0 {
                            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize);
                            let xml = String::from_utf8_lossy(bytes);
                            if let Some(img) = extract_toast_image_path(&xml)
                                && Path::new(&img).is_file()
                            {
                                out.insert(id, img);
                            }
                        }
                    }
                    // Re-prepare next iteration cleanly without needing sqlite3_reset.
                    finalize(stmt);
                    stmt = std::ptr::null_mut();
                    if prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) != SQLITE_OK {
                        break;
                    }
                }
                if !stmt.is_null() {
                    finalize(stmt);
                }
            }
            close(db);
            Some(())
        })();
        let _ = res;
        let _ = FreeLibrary(lib);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_app_logo_override_first_and_decodes_file_uris() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><image src="https://example.com/banner.png"/><image placement="appLogoOverride" src="file:///C:/Users/me/AppData/Local/pic%201.png?v=1&amp;x=2"/></binding></visual></toast>"#;
        assert_eq!(
            extract_toast_image_path(xml).as_deref(),
            Some(r"C:\Users\me\AppData\Local\pic 1.png")
        );
    }

    #[test]
    fn rejects_remote_and_package_uris_and_falls_back_to_first_local_image() {
        let remote = r#"<toast><visual><binding><image placement="appLogoOverride" src="https://cdn.site/a.png"/></binding></visual></toast>"#;
        assert_eq!(extract_toast_image_path(remote), None);

        let local = r#"<toast><visual><binding><image src="C:\Temp\avatar.jpg"/></binding></visual></toast>"#;
        assert_eq!(extract_toast_image_path(local).as_deref(), Some(r"C:\Temp\avatar.jpg"));
        assert_eq!(extract_toast_image_path("<broken"), None);
    }
}
