//! Optional low-level `Win+V` hook so the clipboard tab can replace Windows'
//! `Win+V` shortcut when chosen in Settings, without blocking other keys.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, PostMessageW};

use crate::events::WM_APP_CLIPBOARD_HOTKEY;
use crate::window::keyhook::KeyHook;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
/// Dummy key sent while `Win` is held so releasing `Win` doesn't open Start.
const VK_NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Pure predicate: true only for `Win+V` without Ctrl, Alt, or Shift.
pub fn is_win_v(vk: u32, win: bool, shift: bool, ctrl: bool, alt: bool) -> bool {
    vk == u32::from(b'V') && win && !shift && !ctrl && !alt
}

pub struct WinVHook {
    _hook: KeyHook,
}

impl WinVHook {
    pub fn start(target: HWND) -> Result<WinVHook, String> {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
        HELD.store(false, Ordering::Relaxed);
        let hook = KeyHook::start("win-v-hook", hook_proc)?;
        Ok(WinVHook { _hook: hook })
    }
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 }
}

fn press_nothing() {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_NOTHING, dwFlags: flags, ..Default::default() } },
    };
    unsafe {
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if k.vkCode == u32::from(b'V') && k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let up = k.flags.0 & LLKHF_UP.0 != 0;
            if up {
                if HELD.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            } else if HELD.load(Ordering::Relaxed) {
                return LRESULT(1);
            } else {
                let win = down(VK_LWIN) || down(VK_RWIN);
                let shift = down(VK_SHIFT);
                let ctrl = down(VK_CONTROL);
                let alt = down(VK_MENU);
                if is_win_v(k.vkCode, win, shift, ctrl, alt) {
                    HELD.store(true, Ordering::Relaxed);
                    press_nothing();
                    let target = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
                    unsafe {
                        let _ = PostMessageW(Some(target), WM_APP_CLIPBOARD_HOTKEY, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_plain_win_plus_v() {
        assert!(is_win_v(u32::from(b'V'), true, false, false, false));
        assert!(!is_win_v(u32::from(b'V'), false, false, false, false));
        assert!(!is_win_v(u32::from(b'V'), true, true, false, false));
        assert!(!is_win_v(u32::from(b'V'), true, false, true, false));
        assert!(!is_win_v(u32::from(b'V'), true, false, false, true));
        assert!(!is_win_v(u32::from(b'C'), true, false, false, false));
    }
}
