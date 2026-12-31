//! Antigravity agent activity, quota monitor, and session token tracker.
//!
//! - Lifecycle hooks (`SessionStart`, `PreInvocation`, `PostInvocation`,
//!   `PostToolUse`, `Stop`) invoke `pixelperch.exe --agent-hook` with JSON on
//!   stdin. `PreToolUse` (mutating tools only) bridges to the running island
//!   via Named Pipe so the user can approve or deny directly; if Vellun
//!   is closed, hidden, busy, or times out, it replies `{"decision":"allow"}`
//!   so Antigravity falls back to its own confirmation dialog.
//! - Account quota (`Gemini Models` & `Claude and GPT models`, 5h & weekly) is
//!   refreshed in the background via `agy usage --json`.

pub mod approval;
pub mod panel;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
use windows::core::w;

use crate::config::data_dir;
use crate::events::{AppEvent, EventSender, WM_APP_AGENT};
use crate::kept;
use crate::window::overlay::CLASS_NAME;

const MAX_SESSIONS: usize = 8;
const MAX_STDIN_BYTES: u64 = 1024 * 1024;
const MAX_TRANSCRIPT_CHUNK: usize = 4 * 1024 * 1024;
const HOOK_KEY: &str = "pixelperch-agent";
const MIN_AGY_VERSION: (u32, u32, u32) = (1, 5, 22);
/// A working session with no hook activity for this long is treated as idle.
pub const STALE_WORKING_MS: i64 = 5 * 60 * 1000;
/// Minimum interval between automatic background `agy usage --json` refreshes.
pub const QUOTA_STALE_MS: i64 = 45 * 1000;

static QUOTA_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Returns the remaining 5-hour quota % of a group (falling back to its highest bucket).
pub fn group_five_hour_pct(g: &QuotaGroup) -> u8 {
    g.buckets
        .iter()
        .find(|b| b.window == "5h" || b.id.contains("5h"))
        .map(|b| b.pct)
        .unwrap_or_else(|| g.buckets.iter().map(|b| b.pct).max().unwrap_or(0))
}

/// Sort key placing groups with the highest remaining 5h quota first.
pub fn quota_sort_key(g: &QuotaGroup) -> (u8, u8) {
    let five_h = group_five_hour_pct(g);
    let fallback = g.buckets.iter().map(|b| b.pct).max().unwrap_or(0);
    (five_h, fallback)
}

struct InFlightGuard;
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        QUOTA_IN_FLIGHT.store(false, Ordering::Release);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaBucket {
    pub id: String,
    pub window: String,
    pub pct: u8,
    pub reset_unix_secs: Option<i64>,
    pub window_secs: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceStatus {
    Safe,
    Tight,
    WillRunOut,
}

/// Estimates whether remaining quota will last until reset at the current pace.
pub fn estimate_pace(pct_remaining: u8, reset_unix_secs: Option<i64>, window_secs: Option<i64>, now_ms: i64) -> Option<PaceStatus> {
    let rem = reset_unix_secs? - now_ms / 1000;
    let win = window_secs?;
    if win <= 0 || rem <= 0 || rem >= win {
        return None;
    }
    let elapsed_frac = 1.0 - (rem as f64 / win as f64);
    if elapsed_frac < 0.05 {
        return None;
    }
    let used_frac = f64::from(100u8.saturating_sub(pct_remaining)) / 100.0;
    let projected = used_frac / elapsed_frac;
    if pct_remaining <= 10 || projected >= 1.15 {
        Some(PaceStatus::WillRunOut)
    } else if pct_remaining <= 25 || projected >= 0.92 {
        Some(PaceStatus::Tight)
    } else {
        Some(PaceStatus::Safe)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaGroup {
    pub name: String,
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaSnapshot {
    pub fetched_at_ms: i64,
    pub groups: Vec<QuotaGroup>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenTotals {
    pub input: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl TokenTotals {
    pub fn add(&mut self, other: &TokenTotals) {
        self.input = self.input.saturating_add(other.input);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.output = self.output.saturating_add(other.output);
    }

    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.cache_read).saturating_add(self.output)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    #[default]
    Idle,
    Working,
    Done,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSession {
    pub id: String,
    pub workspace: String,
    pub model: String,
    pub status: SessionStatus,
    pub detail: String,
    pub turns: u32,
    pub tokens: TokenTotals,
    pub transcript_offset: u64,
    pub updated_at_ms: i64,
    pub transcript_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StopNotice {
    pub workspace: String,
    pub reason: String,
    pub error: String,
    pub tokens: TokenTotals,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentStore {
    pub day: String,
    pub today: TokenTotals,
    pub sessions: Vec<AgentSession>,
    pub stop_seq: u64,
    pub last_stop: Option<StopNotice>,
    pub quota: Option<QuotaSnapshot>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HookToolCall {
    pub name: String,
    pub arguments: Option<serde_json::Value>,
    pub args: Option<serde_json::Value>,
    pub input: Option<serde_json::Value>,
}

impl HookToolCall {
    pub fn payload_args(&self) -> Option<&serde_json::Value> {
        self.arguments.as_ref().or(self.args.as_ref()).or(self.input.as_ref())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HookPayload {
    pub conversation_id: String,
    pub workspace_paths: Vec<String>,
    pub transcript_path: String,
    pub model_name: String,
    pub hook_event_name: String,
    pub cwd: String,
    pub tool_call: Option<HookToolCall>,
    pub invocation_num: Option<u32>,
    pub termination_reason: String,
    pub error: String,
}

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn lock_store() -> Option<MutexGuard> {
    unsafe {
        let h = CreateMutexW(None, false, w!("Local\\PixelPerch.AgentStore")).ok()?;
        let _ = WaitForSingleObject(h, 2000);
        Some(MutexGuard(h))
    }
}

pub fn store_path() -> PathBuf {
    data_dir().join("agent.json")
}

pub fn load_store() -> AgentStore {
    let _g = lock_store();
    kept::load(&store_path())
}

pub fn clear_store() {
    let _g = lock_store();
    let path = store_path();
    let prev: AgentStore = kept::load(&path);
    let fresh = AgentStore { day: today_key(), quota: prev.quota, ..AgentStore::default() };
    let _ = kept::save(&path, &fresh);
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

pub fn today_key() -> String {
    let st = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)
}

/// Returns the effective status, expiring stale `Working` sessions.
pub fn effective_status(s: &AgentSession, now_ms: i64) -> SessionStatus {
    if s.status == SessionStatus::Working && now_ms.saturating_sub(s.updated_at_ms) > STALE_WORKING_MS {
        SessionStatus::Idle
    } else {
        s.status
    }
}

fn workspace_name(payload: &HookPayload) -> String {
    let raw = payload.workspace_paths.first().map(String::as_str).filter(|s| !s.is_empty()).unwrap_or(&payload.cwd);
    let trimmed = raw.trim_end_matches(['\\', '/']);
    let name = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    if name.is_empty() { "Antigravity".to_string() } else { name.to_string() }
}

fn stop_detail(reason: &str) -> &'static str {
    match reason {
        "ERROR" => "Gặp lỗi thực thi",
        "USER_CANCELED" => "Bạn đã dừng",
        "MAX_TOKEN_BUDGET_EXCEEDED" => "Chạm giới hạn token",
        "MAX_INVOCATIONS" | "MAX_FORCED_INVOCATIONS" => "Chạm giới hạn lượt gọi",
        _ => "Hoàn tất",
    }
}

/// Converts internal tool names into short, readable Vietnamese action labels.
pub fn human_tool_action(name: &str) -> String {
    match name {
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" => "Vừa đọc tệp".into(),
        "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content" => "Vừa sửa tệp".into(),
        "run_command" | "command_status" | "send_command_input" => "Vừa chạy lệnh".into(),
        "list_dir" | "find_by_name" | "grep_search" => "Vừa tìm trong mã nguồn".into(),
        "search_web" | "tavily_search" | "tavily_extract" | "read_url_content" => "Vừa tra cứu web".into(),
        "invoke_subagent" | "send_message" => "Vừa gọi tác vụ con".into(),
        "" => "Vừa chạy công cụ".into(),
        other => format!("Vừa dùng {other}"),
    }
}

/// Formats hyphenated model IDs like `gemini-4-hydrogen-high` cleanly for UI display.
pub fn format_model_name(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() || s.contains(' ') || !s.contains('-') || s.chars().any(|c| c.is_ascii_uppercase()) {
        return s.to_string();
    }
    s.split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), cs.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses an RFC3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) to Unix seconds.
pub fn parse_rfc3339_unix_secs(s: &str) -> Option<i64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let time = time.split('.').next().unwrap_or(time);
    let mut tp = time.split(':');
    let hh: i64 = tp.next()?.parse().ok()?;
    let mm: i64 = tp.next()?.parse().ok()?;
    let ss: i64 = tp.next()?.parse().ok()?;
    if !(0..24).contains(&hh) || !(0..60).contains(&mm) || !(0..=60).contains(&ss) {
        return None;
    }
    // Howard Hinnant civil-to-days algorithm relative to 1970-01-01.
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Formats remaining time until `reset_unix_secs` (`6d 18h`, `3h 36m`, `12m`).
pub fn format_reset_countdown(reset_unix_secs: Option<i64>, now_ms: i64) -> String {
    let Some(target) = reset_unix_secs else { return String::new() };
    let diff = target - now_ms / 1000;
    if diff <= 0 {
        return "0m".into();
    }
    if diff >= 86_400 {
        let d = diff / 86_400;
        let h = (diff % 86_400) / 3600;
        if h > 0 { format!("{d}d{h}h") } else { format!("{d}d") }
    } else if diff >= 3600 {
        let h = diff / 3600;
        let m = (diff % 3600) / 60;
        if m > 0 { format!("{h}h{m}m") } else { format!("{h}h") }
    } else {
        format!("{}m", (diff / 60).max(1))
    }
}

/// Parses `agy usage --json` output into a `QuotaSnapshot`.
pub fn parse_agy_usage(raw: &str, now_ms: i64) -> Result<QuotaSnapshot, String> {
    let v: serde_json::Value = serde_json::from_str(raw.trim()).map_err(|_| "Dữ liệu quota không hợp lệ".to_string())?;
    let status = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
    if !status.is_empty() && status != "SUCCESS" {
        return Err(format!("agy báo trạng thái {status}"));
    }
    let groups_val = v
        .pointer("/command/data/groups")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "Chưa có dữ liệu quota từ agy".to_string())?;
    let mut groups = Vec::new();
    for g in groups_val {
        let name = g.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let mut buckets = Vec::new();
        if let Some(arr) = g.get("buckets").and_then(|x| x.as_array()) {
            for b in arr {
                let frac = b.get("remaining_fraction").and_then(|x| x.as_f64()).unwrap_or(0.0);
                let pct = (frac.clamp(0.0, 1.0) * 100.0).round() as u8;
                let reset_unix_secs = b.get("reset_time").and_then(|x| x.as_str()).and_then(parse_rfc3339_unix_secs);
                let window = b.get("window").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let window_secs = match window.as_str() {
                    "5h" => Some(5 * 3600),
                    "weekly" => Some(7 * 86_400),
                    _ => None,
                };
                buckets.push(QuotaBucket {
                    id: b.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    window,
                    pct,
                    reset_unix_secs,
                    window_secs,
                });
            }
        }
        if !name.is_empty() && !buckets.is_empty() {
            groups.push(QuotaGroup { name, buckets });
        }
    }
    if groups.is_empty() {
        return Err("Tài khoản chưa có nhóm quota nào".into());
    }
    Ok(QuotaSnapshot { fetched_at_ms: now_ms, groups })
}

fn agy_executable() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let candidate = PathBuf::from(local).join("agy").join("bin").join("agy.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("agy")
}

fn parse_version_triple(raw: &str) -> Option<(u32, u32, u32)> {
    let tok = raw.split_whitespace().next()?.trim_start_matches('v');
    let mut parts = tok.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn parse_resets_at(v: &serde_json::Value) -> Option<i64> {
    if let Some(secs) = v.as_i64() {
        return Some(secs);
    }
    let s = v.as_str()?.trim();
    if let Some(secs) = parse_rfc3339_unix_secs(s) {
        return Some(secs);
    }
    if s.len() == 10 {
        return parse_rfc3339_unix_secs(&format!("{s}T00:00:00Z"));
    }
    None
}

/// Parses custom AI plan limit JSON (single object, array, or `{"accounts": [...]}`).
pub fn parse_custom_quota_json(raw: &str) -> Result<Vec<QuotaGroup>, String> {
    let v: serde_json::Value = serde_json::from_str(raw.trim()).map_err(|_| "JSON quota tùy chỉnh không hợp lệ".to_string())?;
    let list: Vec<&serde_json::Value> = if let Some(arr) = v.as_array() {
        arr.iter().collect()
    } else if let Some(arr) = v.get("accounts").and_then(|x| x.as_array()) {
        arr.iter().collect()
    } else if v.is_object() {
        vec![&v]
    } else {
        return Err("Định dạng quota tùy chỉnh không hỗ trợ".into());
    };

    let mut groups = Vec::new();
    for item in list {
        let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("Tùy chỉnh").trim().to_string();
        let Some(windows) = item.get("windows").and_then(|x| x.as_array()) else { continue };
        let mut buckets = Vec::new();
        for w in windows {
            let label = w.get("label").and_then(|x| x.as_str()).unwrap_or("Hạn").to_string();
            let Some(used) = w.get("used").and_then(|x| x.as_f64()) else { continue };
            let used_pct = match w.get("of").and_then(|x| x.as_f64()) {
                Some(total) if total > 0.0 => (used / total) * 100.0,
                _ => used,
            };
            let pct = (100.0 - used_pct).clamp(0.0, 100.0).round() as u8;
            let reset_unix_secs = w.get("resets_at").and_then(parse_resets_at);
            let window_secs = w.get("minutes").and_then(|x| x.as_i64()).filter(|&m| m > 0).map(|m| m * 60);
            buckets.push(QuotaBucket {
                id: format!("custom-{name}-{label}"),
                window: label,
                pct,
                reset_unix_secs,
                window_secs,
            });
        }
        if !buckets.is_empty() {
            groups.push(QuotaGroup { name, buckets });
        }
    }
    Ok(groups)
}

fn read_custom_quota_files(extra_files: &[String]) -> Vec<QuotaGroup> {
    let mut paths: Vec<PathBuf> = vec![data_dir().join("agent-limits.json")];
    for p in extra_files {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed));
        }
    }
    let mut out = Vec::new();
    for path in paths {
        let Ok(raw) = std::fs::read_to_string(&path) else { continue };
        if let Ok(mut groups) = parse_custom_quota_json(&raw) {
            out.append(&mut groups);
        }
    }
    out
}

fn fetch_quota_sync(extra_files: &[String]) -> Result<QuotaSnapshot, String> {
    let now = now_unix_ms();
    let custom = read_custom_quota_files(extra_files);
    let agy_res = (|| -> Result<QuotaSnapshot, String> {
        let exe = agy_executable();
        let ver_out = Command::new(&exe)
            .arg("--version")
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .output()
            .map_err(|_| "Chưa cài Antigravity CLI (agy)".to_string())?;
        let ver_str = String::from_utf8_lossy(&ver_out.stdout);
        if let Some(ver) = parse_version_triple(&ver_str)
            && ver < MIN_AGY_VERSION
        {
            return Err("Cần chạy `agy update` (>= 1.5.22)".into());
        }
        let out = Command::new(&exe)
            .args(["usage", "--json"])
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .output()
            .map_err(|_| "Không chạy được agy usage".to_string())?;
        if !out.status.success() {
            return Err("Chưa đăng nhập agy hoặc lỗi mạng".into());
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        parse_agy_usage(&raw, now)
    })();

    let mut snap = match agy_res {
        Ok(mut s) => {
            s.groups.extend(custom);
            s
        }
        Err(_e) if !custom.is_empty() => QuotaSnapshot { fetched_at_ms: now, groups: custom },
        Err(e) => return Err(e),
    };
    snap.fetched_at_ms = now;
    {
        let _g = lock_store();
        let path = store_path();
        let mut store: AgentStore = kept::load(&path);
        store.quota = Some(snap.clone());
        let _ = kept::save(&path, &store);
    }
    Ok(snap)
}

/// Refreshes Antigravity account quota via `agy usage --json` and custom JSON files in the background.
pub fn spawn_quota_refresh(tx: EventSender, extra_files: Vec<String>) -> bool {
    if QUOTA_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return false;
    }
    std::thread::spawn(move || {
        let _guard = InFlightGuard;
        let res = fetch_quota_sync(&extra_files);
        tx.send(AppEvent::AgentQuota(res));
    });
    true
}

/// Reads newly appended complete JSONL lines from `path` starting at `offset`.
pub fn read_transcript_tokens(path: &str, offset: u64) -> (u64, TokenTotals, Option<String>) {
    let mut delta = TokenTotals::default();
    let mut model = None;
    if path.is_empty() {
        return (offset, delta, model);
    }
    let Ok(mut f) = File::open(path) else {
        return (offset, delta, model);
    };
    let Ok(meta) = f.metadata() else {
        return (offset, delta, model);
    };
    let len = meta.len();
    let start = if len < offset { 0 } else { offset };
    if len == start || f.seek(SeekFrom::Start(start)).is_err() {
        return (start, delta, model);
    }
    let to_read = ((len - start) as usize).min(MAX_TRANSCRIPT_CHUNK);
    let mut buf = vec![0u8; to_read];
    let Ok(n) = f.read(&mut buf) else {
        return (start, delta, model);
    };
    buf.truncate(n);
    let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
        return (start, delta, model);
    };
    let slice = &buf[..=last_nl];
    for line in slice.split(|&b| b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else { continue };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else { continue };
        let inp = v.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
        let cache = v.get("cache_read_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
        let out = v.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
        delta.add(&TokenTotals { input: inp, cache_read: cache, output: out });
        if let Some(m) = v.get("model").and_then(|x| x.as_str()).filter(|m| !m.is_empty()) {
            model = Some(m.to_string());
        }
    }
    (start + last_nl as u64 + 1, delta, model)
}

/// Applies one parsed hook event to `store`, returning true when modified.
pub fn apply_hook(store: &mut AgentStore, payload: &HookPayload, now_ms: i64, day: &str, transcript_reader: impl Fn(&str, u64) -> (u64, TokenTotals, Option<String>)) -> bool {
    if payload.hook_event_name.is_empty() {
        return false;
    }
    if store.day != day {
        store.day = day.to_string();
        store.today = TokenTotals::default();
    }
    let id = if payload.conversation_id.is_empty() { "default".to_string() } else { payload.conversation_id.clone() };
    let mut session = match store.sessions.iter().position(|s| s.id == id) {
        Some(i) => store.sessions.remove(i),
        None => AgentSession { id, ..AgentSession::default() },
    };
    let ws = workspace_name(payload);
    if !ws.is_empty() {
        session.workspace = ws;
    }
    if !payload.transcript_path.is_empty() {
        session.transcript_path = payload.transcript_path.clone();
    }
    if !payload.model_name.is_empty() && (session.model.is_empty() || payload.model_name != "auto") {
        session.model = payload.model_name.clone();
    }
    session.updated_at_ms = now_ms;

    let mut turn_delta = TokenTotals::default();
    let reads_transcript = matches!(payload.hook_event_name.as_str(), "PostInvocation" | "Stop");
    if reads_transcript && !session.transcript_path.is_empty() {
        let (next_off, delta, resolved_model) = transcript_reader(&session.transcript_path, session.transcript_offset);
        session.transcript_offset = next_off;
        session.tokens.add(&delta);
        store.today.add(&delta);
        turn_delta = delta;
        if let Some(m) = resolved_model {
            session.model = m;
        }
    }

    match payload.hook_event_name.as_str() {
        "SessionStart" => {
            session.status = SessionStatus::Working;
            session.detail = "Phiên mới".into();
        }
        "PreInvocation" => {
            if payload.invocation_num == Some(0) {
                session.turns = session.turns.saturating_add(1);
            }
            session.status = SessionStatus::Working;
            session.detail = "Đang suy nghĩ câu trả lời…".into();
        }
        "PostInvocation" => {
            session.status = SessionStatus::Working;
            session.detail = "Đang chuẩn bị bước tiếp…".into();
        }
        "PreToolUse" => {
            session.status = SessionStatus::Working;
            let tool = payload.tool_call.as_ref().map(|t| t.name.as_str()).unwrap_or("");
            session.detail = if tool.is_empty() { "Đang chạy công cụ".into() } else { format!("Đang chạy {tool}") };
        }
        "PostToolUse" => {
            session.status = SessionStatus::Working;
            let tool = payload.tool_call.as_ref().map(|t| t.name.as_str()).unwrap_or("");
            session.detail = human_tool_action(tool);
        }
        "Stop" => {
            session.status = if payload.termination_reason == "ERROR" { SessionStatus::Error } else { SessionStatus::Done };
            session.detail = stop_detail(&payload.termination_reason).into();
            store.stop_seq = store.stop_seq.saturating_add(1);
            store.last_stop = Some(StopNotice {
                workspace: session.workspace.clone(),
                reason: payload.termination_reason.clone(),
                error: payload.error.clone(),
                tokens: turn_delta,
            });
        }
        _ => {}
    }

    store.sessions.insert(0, session);
    store.sessions.truncate(MAX_SESSIONS);
    true
}

/// Entry point when started as `pixelperch.exe --agent-hook`.
pub fn run_hook() -> i32 {
    let mut input = String::new();
    let _ = std::io::stdin().take(MAX_STDIN_BYTES).read_to_string(&mut input);
    let mut pre_tool: Option<(HookToolCall, Vec<String>)> = None;
    if let Ok(payload) = serde_json::from_str::<HookPayload>(&input) {
        if payload.hook_event_name == "PreToolUse" {
            let tc = payload.tool_call.clone().unwrap_or_default();
            pre_tool = Some((tc, payload.workspace_paths.clone()));
        }
        let _g = lock_store();
        let path = store_path();
        let mut store: AgentStore = kept::load(&path);
        if apply_hook(&mut store, &payload, now_unix_ms(), &today_key(), read_transcript_tokens) {
            let _ = kept::save(&path, &store);
            unsafe {
                if let Ok(hwnd) = FindWindowW(CLASS_NAME, None) {
                    let _ = PostMessageW(Some(hwnd), WM_APP_AGENT, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
    let reply = if let Some((tc, ws)) = pre_tool {
        if approval::should_prompt_tool(&tc.name)
            && !approval::is_already_granted(&tc.name, tc.payload_args(), &ws)
        {
            let wire = approval::summarize_tool_call(&tc.name, tc.payload_args());
            approval::request_approval(&wire).to_hook_json()
        } else {
            approval::ApprovalDecision::Fallback.to_hook_json()
        }
    } else {
        "{}\n"
    };
    let _ = std::io::stdout().write_all(reply.as_bytes());
    let _ = std::io::stdout().flush();
    0
}

pub fn hooks_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")?;
    Some(PathBuf::from(home).join(".gemini").join("config").join("hooks.json"))
}

pub fn is_hook_installed() -> bool {
    let Some(path) = hooks_path() else { return false };
    let Ok(raw) = std::fs::read_to_string(path) else { return false };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.as_object().map(|m| m.contains_key(HOOK_KEY)))
        .unwrap_or(false)
}

pub fn set_hook_installed(enable: bool) -> Result<bool, String> {
    let path = hooks_path().ok_or_else(|| "Không tìm thấy thư mục USERPROFILE".to_string())?;
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|_| "{}".into());
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let next = update_hooks_json(&raw, Some(&exe.to_string_lossy()), enable)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    write_plain(&path, next.as_bytes()).map_err(|e| e.to_string())?;
    Ok(enable)
}

fn write_plain(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Inserts or removes `"pixelperch-agent"` in `hooks.json`, keeping other keys.
pub fn update_hooks_json(raw: &str, exe: Option<&str>, enable: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    let mut root: serde_json::Map<String, serde_json::Value> = if trimmed.is_empty() {
        serde_json::Map::new()
    } else {
        serde_json::from_str::<serde_json::Value>(trimmed)
            .map_err(|e| format!("hooks.json không hợp lệ: {e}"))?
            .as_object()
            .cloned()
            .ok_or_else(|| "hooks.json phải là JSON object".to_string())?
    };
    if !enable {
        root.remove(HOOK_KEY);
    } else {
        let exe = exe.ok_or_else(|| "Thiếu đường dẫn pixelperch.exe".to_string())?;
        let cmd = format!("\"{exe}\" --agent-hook");
        let handler = serde_json::json!([{ "type": "command", "command": cmd, "timeout": 5 }]);
        let approve_handler = serde_json::json!([{ "type": "command", "command": cmd, "timeout": approval::HOOK_TIMEOUT_SECS }]);
        let grouped = serde_json::json!([{ "matcher": "*", "hooks": handler }]);
        let pre_grouped = serde_json::json!([{ "matcher": approval::PRETOOL_MATCHER, "hooks": approve_handler }]);
        root.insert(
            HOOK_KEY.to_string(),
            serde_json::json!({
                "SessionStart": handler,
                "PreInvocation": handler,
                "PostInvocation": handler,
                "PreToolUse": pre_grouped,
                "PostToolUse": grouped,
                "Stop": handler,
            }),
        );
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(root)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_lifecycle_tracks_tokens_turns_and_stop_notice() {
        let mut store = AgentStore::default();
        let reader = |_p: &str, off: u64| {
            assert_eq!(off, 0);
            (128, TokenTotals { input: 1_200, cache_read: 8_000, output: 300 }, Some("Gemini 4".into()))
        };
        let base = HookPayload {
            conversation_id: "c1".into(),
            workspace_paths: vec![r"d:\DynamicPC".into()],
            transcript_path: "t.jsonl".into(),
            model_name: "auto".into(),
            ..Default::default()
        };
        apply_hook(&mut store, &HookPayload { hook_event_name: "PreInvocation".into(), invocation_num: Some(0), ..base.clone() }, 100, "2026-12-14", reader);
        assert_eq!(store.sessions[0].status, SessionStatus::Working);
        assert_eq!(store.sessions[0].turns, 1);
        assert_eq!(store.sessions[0].workspace, "DynamicPC");

        apply_hook(
            &mut store,
            &HookPayload { hook_event_name: "PostToolUse".into(), tool_call: Some(HookToolCall { name: "run_command".into(), ..Default::default() }), ..base.clone() },
            200,
            "2026-12-14",
            reader,
        );
        assert_eq!(store.sessions[0].detail, "Vừa chạy lệnh");

        apply_hook(
            &mut store,
            &HookPayload { hook_event_name: "Stop".into(), termination_reason: "NO_TOOL_CALL".into(), ..base },
            300,
            "2026-12-14",
            reader,
        );
        assert_eq!(store.sessions[0].status, SessionStatus::Done);
        assert_eq!(store.sessions[0].model, "Gemini 4");
        assert_eq!(store.today, TokenTotals { input: 1_200, cache_read: 8_000, output: 300 });
        assert_eq!(store.stop_seq, 1);
        assert_eq!(store.last_stop.as_ref().unwrap().workspace, "DynamicPC");
    }

    #[test]
    fn daily_totals_roll_over_on_new_day_and_stale_working_expires() {
        let mut store = AgentStore {
            day: "2026-12-13".into(),
            today: TokenTotals { input: 500, cache_read: 0, output: 100 },
            ..Default::default()
        };
        let p = HookPayload { conversation_id: "c2".into(), hook_event_name: "SessionStart".into(), ..Default::default() };
        apply_hook(&mut store, &p, 1_000, "2026-12-14", |_, off| (off, TokenTotals::default(), None));
        assert_eq!(store.today, TokenTotals::default());
        assert_eq!(effective_status(&store.sessions[0], 1_000 + STALE_WORKING_MS + 1), SessionStatus::Idle);
    }

    #[test]
    fn read_transcript_tokens_reads_only_complete_lines_from_offset() {
        let file = kept::test_file("transcript");
        std::fs::write(
            &file,
            "{\"input_tokens\":100,\"cache_read_tokens\":500,\"output_tokens\":40,\"model\":\"G4\"}\n{\"partial\":",
        )
        .unwrap();
        let (off, tok, m) = read_transcript_tokens(&file.to_string_lossy(), 0);
        assert_eq!(tok, TokenTotals { input: 100, cache_read: 500, output: 40 });
        assert_eq!(m.as_deref(), Some("G4"));
        // Next read from `off` skips already-counted line and partial tail.
        let (off2, tok2, _) = read_transcript_tokens(&file.to_string_lossy(), off);
        assert_eq!(off2, off);
        assert_eq!(tok2, TokenTotals::default());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn hooks_json_merges_and_removes_cleanly() {
        let initial = r#"{"other-hook": {"enabled": false}}"#;
        let added = update_hooks_json(initial, Some(r"C:\App\pixelperch.exe"), true).unwrap();
        let v: serde_json::Value = serde_json::from_str(&added).unwrap();
        assert!(v.get("other-hook").is_some());
        let entry = v.get(HOOK_KEY).unwrap();
        assert!(entry.get("PreToolUse").is_some());
        assert!(entry.get("PostToolUse").is_some());
        let removed = update_hooks_json(&added, None, false).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&removed).unwrap();
        assert!(v2.get("other-hook").is_some());
        assert!(v2.get(HOOK_KEY).is_none());
    }

    #[test]
    fn parses_agy_usage_json_and_reset_countdown() {
        let sample = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.8198, "reset_time": "2026-12-21T02:30:24Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.6574, "reset_time": "2026-12-14T12:01:53Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.1819, "reset_time": "2026-12-15T08:23:37Z"},
                                {"id": "3p-5h", "window": "5h", "remaining_fraction": 1}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let now_s = parse_rfc3339_unix_secs("2026-12-14T08:25:00Z").unwrap();
        let snap = parse_agy_usage(sample, now_s * 1000).unwrap();
        assert_eq!(snap.groups.len(), 2);
        assert_eq!(snap.groups[0].buckets[0].pct, 82);
        assert_eq!(snap.groups[0].buckets[1].pct, 66);
        assert_eq!(snap.groups[1].buckets[0].pct, 18);
        assert_eq!(snap.groups[1].buckets[1].pct, 100);
        assert_eq!(format_reset_countdown(snap.groups[0].buckets[1].reset_unix_secs, now_s * 1000), "3h36m");
        assert_eq!(format_reset_countdown(snap.groups[0].buckets[0].reset_unix_secs, now_s * 1000), "6d18h");
        assert_eq!(format_reset_countdown(None, now_s * 1000), "");
    }

    #[test]
    fn formats_model_names_and_version_cleanly() {
        assert_eq!(format_model_name("gemini-4-hydrogen-high"), "Gemini 4 Hydrogen High");
        assert_eq!(format_model_name("Gemini 4"), "Gemini 4");
        assert_eq!(parse_version_triple("1.5.30\n"), Some((1, 5, 30)));
        assert_eq!(parse_version_triple("1.5.30").unwrap() >= MIN_AGY_VERSION, true);
        assert!(parse_version_triple("1.0.1").unwrap() < MIN_AGY_VERSION);
    }

    #[test]
    fn estimates_pace_and_parses_custom_quota_json() {
        let now_ms = 1_000_000 * 1000;
        let win = 10_000;
        // 50% elapsed, 40% remaining (60% used -> projected 120% -> WillRunOut).
        assert_eq!(estimate_pace(40, Some(1_005_000), Some(win), now_ms), Some(PaceStatus::WillRunOut));
        // 50% elapsed, 80% remaining (20% used -> projected 40% -> Safe).
        assert_eq!(estimate_pace(80, Some(1_005_000), Some(win), now_ms), Some(PaceStatus::Safe));
        // First 2% of window: ignored as noisy.
        assert_eq!(estimate_pace(90, Some(1_009_800), Some(win), now_ms), None);

        let obj = r#"{ "name": "Budget", "windows": [{ "label": "Tokens", "used": 40, "of": 200, "resets_at": "2027-02-01", "minutes": 43200 }] }"#;
        let g = parse_custom_quota_json(obj).unwrap();
        assert_eq!(g[0].name, "Budget");
        assert_eq!(g[0].buckets[0].pct, 80);
        assert_eq!(g[0].buckets[0].window_secs, Some(43200 * 60));

        let acc = r#"{ "accounts": [{ "name": "Claude", "windows": [{ "label": "5h", "used": 75 }] }] }"#;
        let g2 = parse_custom_quota_json(acc).unwrap();
        assert_eq!(g2[0].buckets[0].pct, 25);
    }

    #[test]
    fn sorts_quota_groups_by_five_hour_remaining() {
        let g_gem = QuotaGroup {
            name: "Gemini Models".into(),
            buckets: vec![
                QuotaBucket { id: "g-w".into(), window: "weekly".into(), pct: 61, reset_unix_secs: None, window_secs: None },
                QuotaBucket { id: "g-5h".into(), window: "5h".into(), pct: 89, reset_unix_secs: None, window_secs: None },
            ],
        };
        let g_claude = QuotaGroup {
            name: "Claude and GPT models".into(),
            buckets: vec![
                QuotaBucket { id: "c-w".into(), window: "weekly".into(), pct: 50, reset_unix_secs: None, window_secs: None },
                QuotaBucket { id: "c-5h".into(), window: "5h".into(), pct: 100, reset_unix_secs: None, window_secs: None },
            ],
        };
        assert!(quota_sort_key(&g_claude) > quota_sort_key(&g_gem));
        assert_eq!(group_five_hour_pct(&g_claude), 100);
        assert_eq!(group_five_hour_pct(&g_gem), 89);
    }
}
