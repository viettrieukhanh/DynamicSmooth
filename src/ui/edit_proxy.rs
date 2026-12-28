//! Hidden zero-paint Win32 `EDIT` child proxy so native Windows IMEs
//! (including Windows 10/11 Vietnamese Telex/VNI) and hook tools (UniKey, EVKey)
//! work identically to Notepad while PixelPerch renders with DirectWrite.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetActiveWindow, SetFocus, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CallWindowProcW, CreateWindowExW, DefWindowProcW, ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL,
    ES_WANTRETURN, GWLP_WNDPROC, GetForegroundWindow, GetParent, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HTTRANSPARENT, MoveWindow, PostMessageW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_ERASEBKGND, WM_IME_ENDCOMPOSITION,
    WM_KEYDOWN, WM_KEYUP, WM_NCHITTEST, WM_NCPAINT, WM_PAINT, WM_SETCURSOR, WS_CHILD, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

use crate::events::{WM_APP_EDIT_ESC, WM_APP_EDIT_KEY, WM_APP_EDIT_SYNC};
use crate::window::overlay;

const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETLIMITTEXT: u32 = 0x00C5;
pub const EN_CHANGE_CODE: usize = 0x0300;
const EDIT_CTRL_ID: isize = 0x4E50;
const MAX_LIMIT_CHARS: usize = 20_000;

static ORIG_EDIT_PROC: AtomicIsize = AtomicIsize::new(0);
static SYNCING: AtomicBool = AtomicBool::new(false);

/// Converts LF (`\n`) text to Win32 `EDIT` CRLF (`\r\n`) text.
pub fn to_crlf(lf: &str) -> String {
    let mut out = String::with_capacity(lf.len() + 8);
    let mut prev_cr = false;
    for c in lf.chars() {
        if c == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(c);
        prev_cr = c == '\r';
    }
    out
}

/// Normalizes Win32 `EDIT` CRLF (`\r\n` / `\r`) text back to LF (`\n`).
pub fn from_crlf(crlf: &str) -> String {
    let mut out = String::with_capacity(crlf.len());
    let mut chars = crlf.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// Converts a UTF-8 byte index in `lf` text to a UTF-16 offset in `to_crlf(lf)`.
pub fn lf_byte_to_crlf_utf16(lf: &str, byte_pos: usize) -> u32 {
    let pos = byte_pos.min(lf.len());
    let mut units = 0u32;
    let mut prev_cr = false;
    for c in lf[..pos].chars() {
        if c == '\n' && !prev_cr {
            units += 1;
        }
        units += c.len_utf16() as u32;
        prev_cr = c == '\r';
    }
    units
}

/// Converts a UTF-16 offset in `crlf` text to a UTF-8 byte index in `from_crlf(crlf)`.
pub fn crlf_utf16_to_lf_byte(crlf: &str, utf16_pos: u32) -> usize {
    let mut units = 0u32;
    let mut lf_bytes = 0usize;
    let mut chars = crlf.chars().peekable();
    while let Some(c) = chars.next() {
        if units >= utf16_pos {
            return lf_bytes;
        }
        if c == '\r' && chars.peek() == Some(&'\n') {
            units += 1;
            if units >= utf16_pos {
                return lf_bytes;
            }
            chars.next();
            units += 1;
            lf_bytes += 1;
        } else if c == '\r' {
            units += 1;
            lf_bytes += 1;
        } else {
            units += c.len_utf16() as u32;
            lf_bytes += c.len_utf8();
        }
    }
    lf_bytes
}

unsafe extern "system" fn edit_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                return LRESULT(0);
            }
            WM_NCPAINT | WM_SETCURSOR => return LRESULT(0),
            WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl = GetKeyState(VK_CONTROL.0.into()) < 0;
                if vk == VK_ESCAPE.0 {
                    if let Ok(parent) = GetParent(hwnd) {
                        let _ = PostMessageW(Some(parent), WM_APP_EDIT_ESC, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
                if ctrl && vk == b'A' as u16 {
                    SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    if let Ok(parent) = GetParent(hwnd) {
                        let _ = PostMessageW(Some(parent), WM_APP_EDIT_SYNC, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
                if (ctrl && vk == VK_BACK.0) || vk == VK_UP.0 || vk == VK_DOWN.0 {
                    if let Ok(parent) = GetParent(hwnd) {
                        let flag = if ctrl && vk == VK_BACK.0 { 1 } else { 0 };
                        let _ = PostMessageW(Some(parent), WM_APP_EDIT_KEY, WPARAM(vk as usize), LPARAM(flag));
                    }
                    return LRESULT(0);
                }
            }
            _ => {}
        }

        let orig = ORIG_EDIT_PROC.load(Ordering::Relaxed);
        let res = if orig != 0 {
            let proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(orig);
            CallWindowProcW(Some(proc), hwnd, msg, wparam, lparam)
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        };

        if matches!(msg, WM_CHAR | WM_KEYUP | WM_IME_ENDCOMPOSITION)
            && !SYNCING.load(Ordering::Acquire)
            && let Ok(parent) = GetParent(hwnd)
        {
            let _ = PostMessageW(Some(parent), WM_APP_EDIT_SYNC, WPARAM(0), LPARAM(0));
        }
        res
    }
}

pub struct EditProxy {
    hwnd: HWND,
}

impl EditProxy {
    pub fn new(parent: HWND) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let style = WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_WANTRETURN as u32
                    | ES_NOHIDESEL as u32,
            );
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                None,
                style,
                0,
                0,
                320,
                160,
                Some(parent),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(EDIT_CTRL_ID as *mut _)),
                Some(instance.into()),
                None,
            )
            .ok()?;
            let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, edit_wndproc as *const () as isize);
            let _ = ORIG_EDIT_PROC.compare_exchange(0, prev, Ordering::AcqRel, Ordering::Acquire);
            SendMessageW(hwnd, EM_SETLIMITTEXT, Some(WPARAM(MAX_LIMIT_CHARS)), Some(LPARAM(0)));
            let _ = EnableWindow(hwnd, false);
            Some(Self { hwnd })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_focused(&self) -> bool {
        unsafe { GetFocus() == self.hwnd }
    }

    pub fn is_syncing(&self) -> bool {
        SYNCING.load(Ordering::Acquire)
    }

    pub fn focus(&self, parent: HWND, text_lf: &str, sel_start: usize, sel_end: usize, caret_px: Option<(i32, i32)>) {
        unsafe {
            let _ = EnableWindow(self.hwnd, true);
        }
        overlay::set_activatable(parent, true);
        unsafe {
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.0.is_null() { GetWindowThreadProcessId(fg, None) } else { 0 };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = BringWindowToTop(parent);
            let _ = SetForegroundWindow(parent);
            let _ = SetActiveWindow(parent);
            self.sync_from_panel(text_lf, sel_start, sel_end, caret_px);
            let _ = SetFocus(Some(self.hwnd));
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }
    }

    pub fn sync_from_panel(&self, text_lf: &str, sel_start: usize, sel_end: usize, caret_px: Option<(i32, i32)>) {
        let crlf = to_crlf(text_lf);
        let s_u16 = lf_byte_to_crlf_utf16(text_lf, sel_start) as usize;
        let e_u16 = lf_byte_to_crlf_utf16(text_lf, sel_end) as isize;
        SYNCING.store(true, Ordering::Release);
        unsafe {
            if self.read_crlf() != crlf {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(&crlf));
            }
            SendMessageW(self.hwnd, EM_SETSEL, Some(WPARAM(s_u16)), Some(LPARAM(e_u16)));
        }
        SYNCING.store(false, Ordering::Release);
        if let Some(pt) = caret_px {
            self.place(pt);
        }
    }

    pub fn place(&self, (x, y): (i32, i32)) {
        unsafe {
            let _ = MoveWindow(self.hwnd, x.max(0), y.max(0), 320, 160, false);
        }
    }

    pub fn blur(&self) {
        unsafe {
            let _ = EnableWindow(self.hwnd, false);
        }
    }

    fn read_crlf(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; len as usize + 1];
            let got = GetWindowTextW(self.hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }

    /// Reads `(lf_text, sel_start_byte, sel_end_byte)` from the native control.
    pub fn read(&self) -> (String, usize, usize) {
        let crlf = self.read_crlf();
        let (mut start_u16, mut end_u16) = (0u32, 0u32);
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_GETSEL,
                Some(WPARAM(&mut start_u16 as *mut u32 as usize)),
                Some(LPARAM(&mut end_u16 as *mut u32 as isize)),
            );
        }
        let s = crlf_utf16_to_lf_byte(&crlf, start_u16);
        let e = crlf_utf16_to_lf_byte(&crlf, end_u16);
        (from_crlf(&crlf), s, e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_crlf_and_utf16_offsets_with_vietnamese_and_emoji() {
        let lf = "Chào\ntiếng 👋 Việt";
        let crlf = to_crlf(lf);
        assert_eq!(crlf, "Chào\r\ntiếng 👋 Việt");
        assert_eq!(from_crlf(&crlf), lf);

        for (byte_i, _) in lf.char_indices() {
            let u16 = lf_byte_to_crlf_utf16(lf, byte_i);
            assert_eq!(crlf_utf16_to_lf_byte(&crlf, u16), byte_i);
        }
        let end_u16 = lf_byte_to_crlf_utf16(lf, lf.len());
        assert_eq!(crlf_utf16_to_lf_byte(&crlf, end_u16), lf.len());
    }
}
