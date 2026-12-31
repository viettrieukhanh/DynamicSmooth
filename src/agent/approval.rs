//! Local Named Pipe bridge enabling interactive `PreToolUse` approval
//! directly on the Dynamic Island.
//!
//! Safety guarantees:
//! - Only mutating tools listed in `PRETOOL_MATCHER` connect here; read-only
//!   tools never pause.
//! - If Vellun is not running, paused, hidden, expanded, or the user
//!   does not respond within `APPROVAL_WAIT_SECS`, the hook returns `"allow"`
//!   so Antigravity falls back to its own confirmation dialog (never deadlocks
//!   and never silently auto-approves on failure).

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    WaitNamedPipeW,
};
use windows::core::w;

use crate::events::{AppEvent, EventSender};

const PIPE_NAME: windows::core::PCWSTR = w!(r"\\.\pipe\PixelPerch.AgentApprove");
const MAX_REQUEST_BYTES: u64 = 32 * 1024;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Tools that pause for interactive confirmation when hook is enabled.
pub const PRETOOL_MATCHER: &str = "run_command|edit_file|write_file|replace_file_content|multi_replace_file_content";
/// Seconds Vellun waits for the user to click Allow or Deny before
/// falling back to `"allow"` (keeps a margin below `HOOK_TIMEOUT_SECS`).
pub const APPROVAL_WAIT_SECS: u64 = 55;
/// `hooks.json` timeout value (seconds) for `PreToolUse`.
pub const HOOK_TIMEOUT_SECS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Bypasses IDE confirmation prompt for this call.
    AutoApprove,
    /// Hard-blocks this tool call immediately.
    Deny,
    /// Falls back to Antigravity's standard confirmation dialog.
    Fallback,
}

impl ApprovalDecision {
    fn as_wire(self) -> &'static str {
        match self {
            ApprovalDecision::AutoApprove => "auto_approve",
            ApprovalDecision::Deny => "deny",
            ApprovalDecision::Fallback => "allow",
        }
    }

    fn from_wire(s: &str) -> Self {
        match s.trim() {
            "auto_approve" => ApprovalDecision::AutoApprove,
            "deny" => ApprovalDecision::Deny,
            _ => ApprovalDecision::Fallback,
        }
    }

    /// JSON stdout reply expected by Antigravity `PreToolUse` hooks.
    pub fn to_hook_json(self) -> &'static str {
        match self {
            ApprovalDecision::AutoApprove => "{\"decision\":\"auto_approve\"}\n",
            ApprovalDecision::Deny => "{\"decision\":\"deny\",\"reason\":\"Người dùng từ chối từ Dynamic Island\"}\n",
            ApprovalDecision::Fallback => "{\"decision\":\"allow\"}\n",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalWire {
    pub tool: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug)]
pub struct PendingApproval {
    pub id: u64,
    pub tool: String,
    pub title: String,
    pub detail: String,
    pub reply: SyncSender<ApprovalDecision>,
}

/// Builds a concise Vietnamese title & single-line detail for a tool call.
pub fn summarize_tool_call(name: &str, args: Option<&serde_json::Value>) -> ApprovalWire {
    let pick_str = |keys: &[&str]| -> Option<String> {
        let obj = args?.as_object()?;
        for k in keys {
            if let Some(s) = obj.get(*k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
        }
        None
    };
    let short_path = |raw: &str| -> String {
        let trimmed = raw.trim_end_matches(['\\', '/']);
        let parts: Vec<&str> = trimmed.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
        } else {
            parts.last().copied().unwrap_or(trimmed).to_string()
        }
    };
    let one_line = |s: &str| -> String {
        let compact = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if compact.chars().count() > 140 {
            let head: String = compact.chars().take(139).collect();
            format!("{head}…")
        } else {
            compact
        }
    };

    let (title, raw_detail) = match name {
        "run_command" => (
            "Duyệt lệnh · 1 lần",
            pick_str(&["CommandLine", "command", "cmd"]).map(|s| one_line(&s)),
        ),
        "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content" => (
            "Sửa tệp · 1 lần",
            pick_str(&["Path", "TargetFile", "path", "file"]).map(|s| short_path(&s)),
        ),
        _ => ("Duyệt công cụ · 1 lần", Some(name.to_string())),
    };
    ApprovalWire {
        tool: name.to_string(),
        title: title.to_string(),
        detail: raw_detail.unwrap_or_else(|| name.to_string()),
    }
}

/// Returns true when an Antigravity window currently holds foreground focus.
pub fn is_antigravity_foreground() -> bool {
    unsafe {
        let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        crate::controls::system::exe_path(pid)
            .is_some_and(|p| p.to_ascii_lowercase().contains("antigravity"))
    }
}

/// Returns true if `tool` should ask for interactive approval on Dynamic Island.
pub fn should_prompt_tool(tool: &str) -> bool {
    matches!(
        tool,
        "run_command" | "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content"
    )
}

fn norm_path(raw: &str) -> String {
    raw.trim().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase()
}

fn pick_arg_str<'a>(args: Option<&'a serde_json::Value>, keys: &[&str]) -> Option<&'a str> {
    let obj = args?.as_object()?;
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s);
        }
    }
    None
}

/// Evaluates Antigravity's `userSettings` JSON (`config.json`) to skip
/// prompting for tool calls that are already permitted automatically.
pub fn is_granted_by_settings(
    settings: &serde_json::Value,
    tool: &str,
    args: Option<&serde_json::Value>,
    workspace_paths: &[String],
) -> bool {
    let us = settings.get("userSettings").unwrap_or(settings);
    let auto_cmd = us
        .get("autoExecutionPolicy")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.ends_with("_AUTO"));
    let allow: Vec<&str> = us
        .pointer("/globalPermissionGrants/allow")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    match tool {
        "run_command" => {
            let collapse_ws = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            let cmd = pick_arg_str(args, &["CommandLine", "command", "cmd"])
                .map(collapse_ws)
                .unwrap_or_default();
            let bypass = args
                .and_then(|a| a.get("BypassSandbox").or_else(|| a.get("bypassSandbox")))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !cmd.is_empty() {
                for rule in &allow {
                    if let Some(prefix) = rule.strip_prefix("command(").and_then(|s| s.strip_suffix(')')) {
                        let p = collapse_ws(prefix);
                        if !p.is_empty()
                            && (cmd.eq_ignore_ascii_case(&p)
                                || (cmd.len() > p.len()
                                    && cmd[..p.len()].eq_ignore_ascii_case(&p)
                                    && matches!(cmd.as_bytes()[p.len()], b' ' | b';' | b'|' | b'&')))
                        {
                            return true;
                        }
                    }
                }
            }
            !bypass && auto_cmd
        }
        "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content" => {
            let Some(raw) = pick_arg_str(args, &["Path", "TargetFile", "path", "file"]) else {
                return false;
            };
            let target = norm_path(raw);
            if allow.iter().any(|rule| {
                rule.strip_prefix("write_file(")
                    .and_then(|s| s.strip_suffix(')'))
                    .is_some_and(|p| norm_path(p) == target)
            }) {
                return true;
            }
            let non_ws_ask = us
                .get("nonWorkspaceFileAccessPolicy")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.ends_with("_ASK"));
            if !non_ws_ask && us.get("nonWorkspaceFileAccessPolicy").is_some() {
                return true;
            }
            workspace_paths.iter().any(|ws| {
                let w = norm_path(ws);
                !w.is_empty() && (target == w || target.starts_with(&format!("{w}\\")))
            })
        }
        _ => false,
    }
}

/// Reads `~/.gemini/config/config.json` read-only and returns true when the
/// call is already permitted without needing a Dynamic Island confirmation.
pub fn is_already_granted(tool: &str, args: Option<&serde_json::Value>, workspace_paths: &[String]) -> bool {
    let Some(home) = std::env::var_os("USERPROFILE") else { return false };
    let path = std::path::PathBuf::from(home).join(".gemini").join("config").join("config.json");
    let Ok(raw) = std::fs::read_to_string(path) else { return false };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else { return false };
    is_granted_by_settings(&val, tool, args, workspace_paths)
}

/// Client call executed by `pixelperch.exe --agent-hook`.
pub fn request_approval(req: &ApprovalWire) -> ApprovalDecision {
    let pipe = unsafe {
        let mut h = CreateFileW(
            PIPE_NAME,
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        );
        if h.is_err() && WaitNamedPipeW(PIPE_NAME, 120).as_bool() {
            h = CreateFileW(
                PIPE_NAME,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            );
        }
        match h {
            Ok(h) if h != INVALID_HANDLE_VALUE => h,
            _ => return ApprovalDecision::Fallback,
        }
    };

    let Ok(mut payload) = serde_json::to_vec(req) else {
        unsafe { let _ = CloseHandle(pipe); }
        return ApprovalDecision::Fallback;
    };
    payload.push(b'\n');

    let pipe_raw = pipe.0 as isize;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        use std::os::windows::io::FromRawHandle;
        let mut f = unsafe { std::fs::File::from_raw_handle(pipe_raw as *mut _) };
        if f.write_all(&payload).is_err() || f.flush().is_err() {
            let _ = tx.send(ApprovalDecision::Fallback);
            return;
        }
        let mut line = String::new();
        let mut reader = BufReader::new(f.take(128));
        if reader.read_line(&mut line).is_ok() {
            let _ = tx.send(ApprovalDecision::from_wire(&line));
        } else {
            let _ = tx.send(ApprovalDecision::Fallback);
        }
    });

    rx.recv_timeout(Duration::from_secs(APPROVAL_WAIT_SECS)).unwrap_or(ApprovalDecision::Fallback)
}

/// Background Named Pipe listener owned by the running Vellun UI.
pub struct ApprovalServer {
    stop: Arc<AtomicBool>,
}

impl ApprovalServer {
    pub fn start(tx: EventSender) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let _ = std::thread::Builder::new().name("agent-approval".into()).spawn(move || {
            serve_loop(tx, flag);
        });
        Self { stop }
    }
}

impl Drop for ApprovalServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Unblock any pending `ConnectNamedPipe` call cleanly.
        unsafe {
            if let Ok(h) = CreateFileW(
                PIPE_NAME,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                let _ = CloseHandle(h);
            }
        }
    }
}

fn serve_loop(tx: EventSender, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Acquire) {
        let pipe = unsafe {
            CreateNamedPipeW(
                PIPE_NAME,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                4,
                1024,
                32 * 1024,
                0,
                None,
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let connected = unsafe { ConnectNamedPipe(pipe, None) };
        if stop.load(Ordering::Acquire) {
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
                let _ = CloseHandle(pipe);
            }
            break;
        }
        // `ConnectNamedPipe` returns Err(ERROR_PIPE_CONNECTED) if the client connected
        // between `CreateNamedPipeW` and `ConnectNamedPipe`; that is still a valid connection.
        if connected.is_err() {
            let code = unsafe { windows::Win32::Foundation::GetLastError() };
            if code != windows::Win32::Foundation::ERROR_PIPE_CONNECTED {
                unsafe { let _ = CloseHandle(pipe); }
                continue;
            }
        }
        let tx = tx.clone();
        let pipe_raw = pipe.0 as isize;
        std::thread::spawn(move || handle_client(HANDLE(pipe_raw as *mut _), tx));
    }
}

fn handle_client(pipe: HANDLE, tx: EventSender) {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    let mut f = unsafe { std::fs::File::from_raw_handle(pipe.0) };
    let decision = match f.try_clone() {
        Ok(clone) => {
            let mut reader = BufReader::new(clone);
            let mut line = String::new();
            let read_ok = reader.by_ref().take(MAX_REQUEST_BYTES).read_line(&mut line).is_ok();
            drop(reader);
            if read_ok {
                match serde_json::from_str::<ApprovalWire>(line.trim()) {
                    Ok(wire) => {
                        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                        tx.send(AppEvent::AgentApproval(PendingApproval {
                            id,
                            tool: wire.tool,
                            title: wire.title,
                            detail: wire.detail,
                            reply: reply_tx,
                        }));
                        reply_rx.recv_timeout(Duration::from_secs(APPROVAL_WAIT_SECS)).unwrap_or(ApprovalDecision::Fallback)
                    }
                    Err(_) => ApprovalDecision::Fallback,
                }
            } else {
                ApprovalDecision::Fallback
            }
        }
        Err(_) => ApprovalDecision::Fallback,
    };

    let _ = f.write_all(decision.as_wire().as_bytes());
    let _ = f.write_all(b"\n");
    let _ = f.flush();
    unsafe {
        let _ = DisconnectNamedPipe(HANDLE(f.as_raw_handle() as *mut _));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_command_and_file_tool_calls() {
        let cmd_args = serde_json::json!({ "CommandLine": "cargo test   --locked   --quiet" });
        let w = summarize_tool_call("run_command", Some(&cmd_args));
        assert_eq!(w.title, "Duyệt lệnh · 1 lần");
        assert_eq!(w.detail, "cargo test --locked --quiet");

        let file_args = serde_json::json!({ "Path": r"d:\DynamicPC\PixelPerch\src\app.rs" });
        let wf = summarize_tool_call("edit_file", Some(&file_args));
        assert_eq!(wf.title, "Sửa tệp · 1 lần");
        assert_eq!(wf.detail, "src/app.rs");

        assert!(should_prompt_tool("run_command"));
        assert!(!should_prompt_tool("read_file"));
    }

    #[test]
    fn formats_hook_json_decisions() {
        assert_eq!(ApprovalDecision::AutoApprove.to_hook_json(), "{\"decision\":\"auto_approve\"}\n");
        assert!(ApprovalDecision::Deny.to_hook_json().contains("\"decision\":\"deny\""));
        assert_eq!(ApprovalDecision::Fallback.to_hook_json(), "{\"decision\":\"allow\"}\n");
        assert_eq!(ApprovalDecision::from_wire("auto_approve\n"), ApprovalDecision::AutoApprove);
        assert_eq!(ApprovalDecision::from_wire("deny"), ApprovalDecision::Deny);
        assert_eq!(ApprovalDecision::from_wire("garbage"), ApprovalDecision::Fallback);
    }

    #[test]
    fn skips_already_granted_commands_and_workspace_files() {
        let cfg = serde_json::json!({
            "userSettings": {
                "autoExecutionPolicy": "CASCADE_COMMANDS_AUTO_EXECUTION_AUTO",
                "nonWorkspaceFileAccessPolicy": "AGENT_SETTING_POLICY_ASK",
                "globalPermissionGrants": {
                    "allow": [
                        "command(pip)",
                        "command(git diff)",
                        "write_file(D:\\Outside\\allowed.md)"
                    ]
                }
            }
        });
        let ws = vec![r"d:\DynamicPC".to_string()];

        // Matching command prefix (case-insensitive, word-boundary safe).
        assert!(is_granted_by_settings(&cfg, "run_command", Some(&serde_json::json!({"CommandLine": "pip install foo", "BypassSandbox": true})), &ws));
        assert!(is_granted_by_settings(&cfg, "run_command", Some(&serde_json::json!({"CommandLine": "pip; echo done", "bypassSandbox": true})), &ws));
        assert!(!is_granted_by_settings(&cfg, "run_command", Some(&serde_json::json!({"CommandLine": "pipx run foo", "BypassSandbox": true})), &ws));
        // Multi-line command rules match collapsed whitespace.
        let ml = serde_json::json!({
            "userSettings": {
                "autoExecutionPolicy": "CASCADE_COMMANDS_AUTO_EXECUTION_OFF",
                "globalPermissionGrants": { "allow": ["command(git status\nWrite-Host ok)"] }
            }
        });
        assert!(is_granted_by_settings(&ml, "run_command", Some(&serde_json::json!({"CommandLine": "git status\r\nWrite-Host ok"})), &ws));
        // Sandboxed command under AUTO skips prompt; unsandboxed unknown command prompts.
        assert!(is_granted_by_settings(&cfg, "run_command", Some(&serde_json::json!({"CommandLine": "cargo test"})), &ws));
        assert!(!is_granted_by_settings(&cfg, "run_command", Some(&serde_json::json!({"CommandLine": "cargo test", "BypassSandbox": true})), &ws));
        // File inside workspace or explicitly granted skips prompt; ungranted outside file prompts.
        assert!(is_granted_by_settings(&cfg, "edit_file", Some(&serde_json::json!({"Path": r"D:\DynamicPC\src\app.rs"})), &ws));
        assert!(is_granted_by_settings(&cfg, "write_file", Some(&serde_json::json!({"Path": "d:/outside/allowed.md"})), &ws));
        assert!(!is_granted_by_settings(&cfg, "write_file", Some(&serde_json::json!({"Path": r"C:\Windows\foo.txt"})), &ws));
    }
}
