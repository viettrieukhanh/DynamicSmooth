//! The overlay window: class registration, styles and the window procedure.
//!
//! The window is a borderless, topmost tool window that never activates on
//! click. Its rectangle always matches the island (see `App::place`), so
//! clicks anywhere else go straight to the windows underneath.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW,
    DestroyWindow, ENDSESSION_CLOSEAPP, MA_ACTIVATE, MA_NOACTIVATE, PostQuitMessage, RegisterClassExW, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WM_CLOSE, WM_DESTROY,
    WM_ENDSESSION, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_EX_LAYERED, WS_EX_TRANSPARENT, GWL_EXSTYLE, LWA_ALPHA, SetLayeredWindowAttributes,
};
use windows::core::{PCWSTR, Result, w};

use crate::app::App;
use crate::events::{WM_APP_EVENT, WM_APP_QUIT};

pub const CLASS_NAME: PCWSTR = w!("PixelPerchOverlay");
static ALLOW_CLICK_ACTIVATE: AtomicBool = AtomicBool::new(false);

pub fn set_allow_click_activate(allow: bool) {
    ALLOW_CLICK_ACTIVATE.store(allow, Ordering::Relaxed);
}

thread_local! {
    /// True while `App::handle_message` runs. Modal loops (tray menu) can
    /// re-enter the window procedure; we must not hand out a second `&mut App`.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Events arrived while busy; drain them once the outer call returns.
    static PENDING_DRAIN: Cell<bool> = const { Cell::new(false) };
    /// Asked to quit while busy: destroying the window frees the `App`.
    static PENDING_QUIT: Cell<bool> = const { Cell::new(false) };
}

pub fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Layered (fully opaque) so WS_EX_TRANSPARENT can make the closed
        // island click-through; see `set_click_through`.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED,
            CLASS_NAME,
            w!("PixelPerch"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        // Desktop windows must opt in before the compositor's host-backdrop
        // (blurred glass) brush shows anything but its flat fallback colour.
        let on = windows::core::BOOL(1);
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_USE_HOSTBACKDROPBRUSH,
            (&on as *const windows::core::BOOL).cast(),
            size_of::<windows::core::BOOL>() as u32,
        );
        Ok(hwnd)
    }
}

/// Hands the app to the window procedure. The box is leaked for the life of
/// the process; it is reclaimed in `WM_DESTROY`.
pub fn attach(hwnd: HWND, app: Box<App>) {
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(app) as isize);
    }
}

/// Windows is about to replace or remove the app and will end it next. This
/// is the moment to give Windows' taskbar back. Signing out is left alone.
fn is_being_closed(msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    msg == WM_ENDSESSION && wparam.0 != 0 && lparam.0 as u32 & ENDSESSION_CLOSEAPP != 0
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;

        if msg == WM_DESTROY {
            if !app.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(app));
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if msg == WM_MOUSEACTIVATE {
            if ALLOW_CLICK_ACTIVATE.load(Ordering::Relaxed) {
                set_activatable(hwnd, true);
                return LRESULT(MA_ACTIVATE as isize);
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let no_act = (ex & WS_EX_NOACTIVATE.0 as isize) != 0;
            return LRESULT(if no_act { MA_NOACTIVATE } else { MA_ACTIVATE } as isize);
        }

        if msg == WM_APP_QUIT || is_being_closed(msg, wparam, lparam) {
            if BUSY.get() {
                PENDING_QUIT.set(true);
            } else {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }

        if !app.is_null() {
            if BUSY.get() {
                if msg == WM_APP_EVENT {
                    PENDING_DRAIN.set(true);
                    return LRESULT(0);
                }
            } else {
                BUSY.set(true);
                let handled = (*app).handle_message(msg, wparam, lparam);
                while PENDING_DRAIN.replace(false) {
                    (*app).handle_message(WM_APP_EVENT, WPARAM(0), LPARAM(0));
                }
                BUSY.set(false);
                if PENDING_QUIT.replace(false) {
                    let _ = DestroyWindow(hwnd);
                    return handled.unwrap_or_default();
                }
                if let Some(r) = handled {
                    return r;
                }
            }
        }
        // Alt+F4 in the search field closes the island, never the app.
        if msg == WM_CLOSE {
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn set_ex_bit(hwnd: HWND, bit: isize, on: bool) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new = if on { ex | bit } else { ex & !bit };
        if new != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        }
    }
}

/// Lets mouse input pass through the window to whatever is underneath
/// (closed island) or catches it again (open island).
pub fn set_click_through(hwnd: HWND, on: bool) {
    set_ex_bit(hwnd, WS_EX_TRANSPARENT.0 as isize, on);
}

/// Allows or prevents window activation/IME focus (`WS_EX_NOACTIVATE`).
/// Normally false so clicks do not steal focus; enabled only while a text
/// field is focused so Windows IME and Vietnamese input tools work.
pub fn set_activatable(hwnd: HWND, on: bool) {
    set_ex_bit(hwnd, WS_EX_NOACTIVATE.0 as isize, !on);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uninstall_closes_the_app_but_signing_out_does_not() {
        let closed = |msg, w, l| is_being_closed(msg, WPARAM(w), LPARAM(l));
        assert!(closed(WM_ENDSESSION, 1, 1));
        // Signing out, and an uninstall that was called off.
        assert!(!closed(WM_ENDSESSION, 1, 0x8000_0000));
        assert!(!closed(WM_ENDSESSION, 0, 1));
        assert!(!closed(WM_CLOSE, 1, 1));
    }
}
