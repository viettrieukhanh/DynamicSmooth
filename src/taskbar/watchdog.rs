//! The watchdog: a tiny second copy of the exe (`--watchdog <pid>`) that
//! waits for the main process to end and, if Windows' taskbar is still
//! hidden (the marker file exists), restores it. It is launched through a
//! short-lived `--watchdog-launch <pid>` trampoline so "End process tree"
//! cannot kill it, and retries restoring while Explorer is restarting.

use std::os::windows::process::CommandExt;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateEventW, DETACHED_PROCESS, INFINITE, OpenEventW,
    OpenProcess, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
};
use windows::core::HSTRING;

use super::explorer;
use crate::log;

const EXPLORER_RETRY_MAX: u32 = 600;
const EXPLORER_RETRY_MS: u64 = 1000;

/// The pid after `--watchdog`, when this run is a watchdog.
pub fn watchdog_pid(args: &[String]) -> Option<u32> {
    let i = args.iter().position(|a| a == "--watchdog")?;
    args.get(i + 1)?.parse().ok()
}

/// The pid after `--watchdog-launch`, when this run is the trampoline.
pub fn launch_pid(args: &[String]) -> Option<u32> {
    let i = args.iter().position(|a| a == "--watchdog-launch")?;
    args.get(i + 1)?.parse().ok()
}

pub fn stop_event_name(pid: u32) -> String {
    format!("Local\\PixelPerch.WatchdogStop.{pid}")
}

/// A running detached watchdog; dropping it signals the stop event so it
/// exits without restoring (the taskbar was turned off cleanly).
pub struct Watchdog {
    stop_event: HANDLE,
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if !self.stop_event.is_invalid() {
            unsafe {
                let _ = SetEvent(self.stop_event);
                let _ = CloseHandle(self.stop_event);
            }
        }
    }
}

/// Trampoline mode: spawns the real detached watchdog and exits immediately,
/// leaving the watchdog outside the main app's process tree.
pub fn launch(pid: u32) {
    let Ok(exe) = std::env::current_exe() else { return };
    let flags = DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0 | CREATE_NO_WINDOW.0;
    let _ = std::process::Command::new(exe)
        .arg("--watchdog")
        .arg(pid.to_string())
        .creation_flags(flags)
        .spawn();
}

/// Starts a detached watchdog for this process.
pub fn spawn() -> Result<Watchdog, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let name = HSTRING::from(stop_event_name(pid));
    let stop_event = unsafe { CreateEventW(None, true, false, &name) }.map_err(|e| format!("watchdog event failed: {e}"))?;

    let base_flags = DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0 | CREATE_NO_WINDOW.0;
    let spawned = std::process::Command::new(&exe)
        .arg("--watchdog-launch")
        .arg(pid.to_string())
        .creation_flags(base_flags | CREATE_BREAKAWAY_FROM_JOB.0)
        .spawn()
        .or_else(|_| {
            std::process::Command::new(&exe)
                .arg("--watchdog-launch")
                .arg(pid.to_string())
                .creation_flags(base_flags)
                .spawn()
        });

    match spawned {
        Ok(mut child) => {
            // Wait briefly for the trampoline to exit so the real watchdog is orphaned.
            for _ in 0..20 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(Watchdog { stop_event })
        }
        Err(e) => {
            unsafe {
                let _ = CloseHandle(stop_event);
            }
            Err(format!("watchdog failed to start: {e}"))
        }
    }
}

/// Watchdog mode: wait for `pid` to end (or the clean-stop event), then
/// restore Windows' taskbar if it was left hidden. Retries up to 10 minutes
/// if Explorer is currently restarting.
pub fn run(pid: u32) {
    let proc_handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(h) => h,
        Err(e) => {
            log::debug(&format!("watchdog: can't watch {pid}: {e}"));
            return;
        }
    };
    let stop_name = HSTRING::from(stop_event_name(pid));
    let stop_handle = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &stop_name) }.ok();

    let clean_stop = unsafe {
        if let Some(sh) = stop_handle {
            let handles = [proc_handle, sh];
            let res = WaitForMultipleObjects(&handles, false, INFINITE);
            let _ = CloseHandle(sh);
            let _ = CloseHandle(proc_handle);
            res.0 == WAIT_OBJECT_0.0 + 1
        } else {
            let res = windows::Win32::System::Threading::WaitForSingleObject(proc_handle, INFINITE);
            let _ = CloseHandle(proc_handle);
            res != WAIT_OBJECT_0
        }
    };
    if clean_stop {
        return;
    }

    if let Some(m) = explorer::read_marker() {
        log::debug("watchdog: PixelPerch stopped with Windows' taskbar hidden; restoring it");
        for attempt in 0..EXPLORER_RETRY_MAX {
            if explorer::explorer_main_tray().is_some() || attempt + 1 == EXPLORER_RETRY_MAX {
                explorer::restore(&m, &[]);
                break;
            }
            std::thread::sleep(Duration::from_millis(EXPLORER_RETRY_MS));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_flag_needs_a_pid() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(watchdog_pid(&a(&["x.exe", "--watchdog", "42"])), Some(42));
        assert_eq!(launch_pid(&a(&["x.exe", "--watchdog-launch", "42"])), Some(42));
        assert_eq!(watchdog_pid(&a(&["x.exe", "--watchdog"])), None);
        assert_eq!(launch_pid(&a(&["x.exe", "--watchdog-launch"])), None);
        assert_eq!(watchdog_pid(&a(&["x.exe", "--settings"])), None);
        assert_eq!(stop_event_name(42), "Local\\PixelPerch.WatchdogStop.42");
    }
}
