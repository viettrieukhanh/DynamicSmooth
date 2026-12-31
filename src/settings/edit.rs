//! Changes single keys in config.toml text, keeping everything else (the
//! user's comments, order and own themes) exactly as it was.

/// `text` with `key = value` set inside `[table]` ("" = top level).
/// `value` is already TOML (`true`, `250`, `"glass"`, `["a"]`).
pub fn set_value(text: &str, table: &str, key: &str, value: &str) -> String {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let entry = format!("{key} = {value}");
    let is_header = |l: &str| l.trim_start().starts_with('[') && !l.contains('=');
    // The table's line range: after its header up to the next header.
    let start = if table.is_empty() {
        Some(0)
    } else {
        let h = format!("[{table}]");
        lines.iter().position(|l| l.trim() == h).map(|i| i + 1)
    };
    let Some(start) = start else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        if !out.trim().is_empty() {
            out.push_str(nl);
        }
        out.push_str(&format!("[{table}]{nl}{entry}{nl}"));
        return out;
    };
    let end = lines[start..].iter().position(|l| is_header(l)).map_or(lines.len(), |i| start + i);
    let found = (start..end).find(|&i| key_of(&lines[i]) == Some(key));
    match found {
        Some(i) => {
            let last = value_end(&lines, i);
            let indent: String = lines[i].chars().take_while(|c| c.is_whitespace()).collect();
            lines.splice(i..=last, [format!("{indent}{entry}")]);
        }
        None => {
            // After the table's last non-blank line (top level: before the first table).
            let at = if table.is_empty() {
                end
            } else {
                (start..end).rev().find(|&i| !lines[i].trim().is_empty()).map_or(start, |i| i + 1)
            };
            lines.insert(at, entry);
        }
    }
    let mut out = lines.join(nl);
    out.push_str(nl);
    out
}

/// Removes `key` from `[table]` when present, preserving comments and other keys.
pub fn remove_key(text: &str, table: &str, key: &str) -> String {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let is_header = |l: &str| l.trim_start().starts_with('[') && !l.contains('=');
    let start = if table.is_empty() {
        Some(0)
    } else {
        let h = format!("[{table}]");
        lines.iter().position(|l| l.trim() == h).map(|i| i + 1)
    };
    let Some(start) = start else { return text.to_string() };
    let end = lines[start..].iter().position(|l| is_header(l)).map_or(lines.len(), |i| start + i);
    let Some(i) = (start..end).find(|&i| key_of(&lines[i]) == Some(key)) else {
        return text.to_string();
    };
    let last = value_end(&lines, i);
    lines.drain(i..=last);
    let mut out = lines.join(nl);
    if !out.is_empty() {
        out.push_str(nl);
    }
    out
}

/// Removes machine-specific `taskbar.pinned` from `imported`, preserving any
/// existing `taskbar.pinned` already configured on this PC in `current`.
/// Returns `(merged_toml, skipped_imported_pins)`.
pub fn merge_settings_only(imported: &str, current: &str) -> (String, bool) {
    let had_imported_pins = crate::config::parse(imported).ok().and_then(|c| c.taskbar.pinned).is_some();
    let mut out = remove_key(imported, "taskbar", "pinned");
    if let Ok(cur_cfg) = crate::config::parse(current)
        && let Some(existing_pins) = cur_cfg.taskbar.pinned
        && !existing_pins.is_empty()
    {
        out = set_value(&out, "taskbar", "pinned", &toml_array(&existing_pins));
    }
    (out, had_imported_pins)
}

/// The key a `key = value` line sets, if it is one.
fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    Some(t.split_once('=')?.0.trim())
}

/// The last line of the value starting on line `i` (multi-line arrays).
fn value_end(lines: &[String], i: usize) -> usize {
    let mut depth = 0i32;
    for (j, l) in lines.iter().enumerate().skip(i) {
        let v = if j == i { l.split_once('=').map_or("", |x| x.1) } else { l.as_str() };
        let mut in_str = false;
        for c in v.chars() {
            match c {
                '"' => in_str = !in_str,
                '#' if !in_str => break,
                '[' if !in_str => depth += 1,
                ']' if !in_str => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            return j;
        }
    }
    i
}

/// Sets one key in config.toml on disk (the island reloads it by itself).
/// Refuses a change the config would reject; returns the new config.
pub fn save_key(table: &str, key: &str, value: &str) -> Result<crate::config::Config, String> {
    save_keys(table, &[(key, value)])
}

/// Sets several keys of one table at once.
pub fn save_keys(table: &str, keys: &[(&str, &str)]) -> Result<crate::config::Config, String> {
    let path = crate::config::config_path();
    let old = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        // Locked or damaged: writing now would lose every other setting.
        Err(e) => return Err(format!("can't read the settings: {e}")),
    };
    let new = keys.iter().fold(old, |text, (key, value)| set_value(&text, table, key, value));
    let cfg = crate::config::parse(&new).map_err(|e| format!("refused {table} {keys:?}: {e}"))?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, &new).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| format!("save failed: {e}"))?;
    Ok(cfg)
}

/// Validates and writes portable settings from `src` to `dest` (skipping
/// machine-specific `taskbar.pinned` paths).
pub fn export_to(src: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    let text = match std::fs::read_to_string(src) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "# Vellun config\n".to_string(),
        Err(e) => return Err(format!("không đọc được cấu hình: {e}")),
    };
    crate::config::parse(&text).map_err(|e| format!("cấu hình hiện tại không hợp lệ: {e}"))?;
    let clean = remove_key(&text, "taskbar", "pinned");
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("không tạo được thư mục đích: {e}"))?;
    }
    std::fs::write(dest, &clean).map_err(|e| format!("ghi tệp thất bại: {e}"))
}

/// Validates `src` TOML first, then atomically replaces `dest`.
pub fn import_from(src: &std::path::Path, dest: &std::path::Path) -> Result<crate::config::Config, String> {
    let meta = std::fs::metadata(src).map_err(|e| format!("không mở được tệp: {e}"))?;
    if meta.len() > 1_048_576 {
        return Err("tệp cấu hình quá lớn (> 1 MB)".into());
    }
    let text = std::fs::read_to_string(src).map_err(|e| format!("không đọc được tệp UTF-8: {e}"))?;
    let cfg = crate::config::parse(&text).map_err(|e| e.to_string())?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("không tạo được thư mục cấu hình: {e}"))?;
    }
    let tmp = dest.with_extension("toml.tmp");
    std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, dest)).map_err(|e| format!("lưu cấu hình thất bại: {e}"))?;
    Ok(cfg)
}

pub fn export_config(dest: &std::path::Path) -> Result<(), String> {
    export_to(&crate::config::config_path(), dest)
}

/// Imports settings from `src` while ignoring its `taskbar.pinned` entries and
/// keeping any pinned dock apps already saved on this PC.
pub fn import_config_report(src: &std::path::Path) -> Result<(crate::config::Config, String), String> {
    let meta = std::fs::metadata(src).map_err(|e| format!("không mở được tệp: {e}"))?;
    if meta.len() > 1_048_576 {
        return Err("tệp cấu hình quá lớn (> 1 MB)".into());
    }
    let raw = std::fs::read_to_string(src).map_err(|e| format!("không đọc được tệp UTF-8: {e}"))?;
    crate::config::parse(&raw).map_err(|e| e.to_string())?;
    let dest = crate::config::config_path();
    let current = std::fs::read_to_string(&dest).unwrap_or_default();
    let (text, skipped_pins) = merge_settings_only(&raw, &current);
    let cfg = crate::config::parse(&text).map_err(|e| e.to_string())?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("không tạo được thư mục cấu hình: {e}"))?;
    }
    let tmp = dest.with_extension("toml.tmp");
    std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &dest)).map_err(|e| format!("lưu cấu hình thất bại: {e}"))?;
    let msg = if skipped_pins {
        "Đã áp dụng cài đặt · Bỏ qua ghim Dock".into()
    } else {
        "Đã áp dụng cài đặt mới".into()
    };
    Ok((cfg, msg))
}

/// A TOML basic string.
pub fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A one-line TOML array of strings.
pub fn toml_array(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| toml_string(s)).collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_a_key_in_its_table_and_keeps_comments() {
        let t = "# mine\n[island]\n# delay\nhover_delay_ms = 250 # fast\nshape = \"hanging\"\n";
        assert_eq!(
            set_value(t, "island", "hover_delay_ms", "400"),
            "# mine\n[island]\n# delay\nhover_delay_ms = 400\nshape = \"hanging\"\n"
        );
    }

    #[test]
    fn key_names_must_match_exactly() {
        let t = "[island]\nhover_delay_ms_x = 1\n";
        assert_eq!(set_value(t, "island", "hover_delay_ms", "2"), "[island]\nhover_delay_ms_x = 1\nhover_delay_ms = 2\n");
    }

    #[test]
    fn inserts_into_an_existing_table_before_the_next_one() {
        let t = "[island]\nshape = \"hanging\"\n\n[popups]\nmic = true\n";
        assert_eq!(
            set_value(t, "island", "dodge", "\"off\""),
            "[island]\nshape = \"hanging\"\ndodge = \"off\"\n\n[popups]\nmic = true\n"
        );
    }

    #[test]
    fn appends_a_missing_table() {
        assert_eq!(set_value("theme = \"glass\"\n", "music", "tint", "true"), "theme = \"glass\"\n\n[music]\ntint = true\n");
        assert_eq!(set_value("", "music", "tint", "true"), "[music]\ntint = true\n");
    }

    #[test]
    fn top_level_keys_go_before_the_first_table() {
        let t = "# hi\n[island]\nshape = \"hanging\"\n";
        assert_eq!(set_value(t, "", "theme", "\"black\""), "# hi\ntheme = \"black\"\n[island]\nshape = \"hanging\"\n");
        let t2 = "theme = \"glass\"\n[island]\n";
        assert_eq!(set_value(t2, "", "theme", "\"light\""), "theme = \"light\"\n[island]\n");
    }

    #[test]
    fn a_multi_line_array_is_replaced_whole() {
        let t = "panels = [\n  \"music\",\n  \"clipboard\",\n]\n[island]\n";
        assert_eq!(set_value(t, "", "panels", "[\"music\"]"), "panels = [\"music\"]\n[island]\n");
    }

    #[test]
    fn windows_line_endings_are_kept() {
        let t = "[island]\r\nshape = \"hanging\"\r\n";
        assert_eq!(set_value(t, "island", "shape", "\"floating\""), "[island]\r\nshape = \"floating\"\r\n");
    }

    #[test]
    fn bom_before_first_key_is_handled_cleanly() {
        let t = "\u{FEFF}theme = \"glass\"\n[island]\n";
        assert_eq!(set_value(t, "", "theme", "\"ocean\""), "theme = \"ocean\"\n[island]\n");
    }

    #[test]
    fn toml_strings_are_escaped() {
        assert_eq!(toml_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(toml_array(&["music".into(), "tools".into()]), "[\"music\", \"tools\"]");
    }

    #[test]
    fn export_and_import_round_trip_valid_config() {
        let dir = std::env::temp_dir().join("dynamicsmooth_settings_rt");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("config.toml");
        let exported = dir.join("backup.toml");
        let dest = dir.join("applied.toml");
        std::fs::write(&src, "theme = \"ocean\"\n[island]\ncollapsed_w = 240\n").unwrap();

        export_to(&src, &exported).unwrap();
        let cfg = import_from(&exported, &dest).unwrap();
        assert_eq!(cfg.theme, "ocean");
        assert_eq!(cfg.island.collapsed_w, 240.0);
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), std::fs::read_to_string(&src).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_settings_only_skips_imported_pins_and_preserves_local_pins() {
        let imported = "theme = \"ocean\"\n[taskbar]\nenabled = true\npinned = [\"old_a.lnk\", \"old_b.lnk\"]\n";
        let fresh = "";
        let (merged_fresh, skipped) = merge_settings_only(imported, fresh);
        assert!(skipped);
        let cfg_fresh = crate::config::parse(&merged_fresh).unwrap();
        assert_eq!(cfg_fresh.theme, "ocean");
        assert!(cfg_fresh.taskbar.enabled);
        assert_eq!(cfg_fresh.taskbar.pinned, None);

        let local = "[taskbar]\npinned = [\"local_app.lnk\"]\n";
        let (merged_local, skipped) = merge_settings_only(imported, local);
        assert!(skipped);
        let cfg_local = crate::config::parse(&merged_local).unwrap();
        assert_eq!(cfg_local.theme, "ocean");
        assert_eq!(cfg_local.taskbar.pinned, Some(vec!["local_app.lnk".into()]));

        let no_pins = "theme = \"glass\"\n";
        let (_, skipped) = merge_settings_only(no_pins, local);
        assert!(!skipped);
    }

    #[test]
    fn export_to_omits_taskbar_pinned() {
        let dir = std::env::temp_dir().join("dynamicsmooth_export_no_pins");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("config.toml");
        let out = dir.join("export.toml");
        std::fs::write(&src, "theme = \"glass\"\n[taskbar]\nenabled = true\npinned = [\"C:\\\\Users\\\\old\\\\a.lnk\"]\n").unwrap();
        export_to(&src, &out).unwrap();
        let cfg = crate::config::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert!(cfg.taskbar.enabled);
        assert_eq!(cfg.taskbar.pinned, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_rejects_invalid_toml_without_overwriting_destination() {
        let dir = std::env::temp_dir().join("dynamicsmooth_settings_bad");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.toml");
        let dest = dir.join("config.toml");
        std::fs::write(&bad, "unknown_bogus_key = 123\n").unwrap();
        std::fs::write(&dest, "theme = \"glass\"\n").unwrap();

        assert!(import_from(&bad, &dest).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "theme = \"glass\"\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
