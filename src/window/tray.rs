//! Notification-area (tray) icon and its right-click menu.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, MF_SEPARATOR, MF_STRING, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
};
use windows::core::{HSTRING, PCWSTR};

use crate::events::WM_APP_TRAY;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayCommand {
    OpenSettings,
    TogglePause,
    Restart,
    Quit,
    /// Turn our taskbar off and give Windows' back.
    ShowWindowsTaskbar,
}

const ID_SETTINGS: u32 = 1;
const ID_PAUSE: u32 = 2;
const ID_RESTART: u32 = 3;
const ID_QUIT: u32 = 4;
const ID_SHOW_TASKBAR: u32 = 5;
/// A separator line in `menu_items`.
const SEPARATOR: u32 = 0;

/// The menu's entries, top to bottom: (command id, label); id 0 is a
/// separator. "Show Windows taskbar" appears only while our bar replaces it.
pub fn menu_items(paused: bool, taskbar: bool) -> Vec<(u32, &'static str)> {
    let mut items = vec![(ID_SETTINGS, "Cài đặt"), (ID_PAUSE, if paused { "Hiện thanh nổi" } else { "Tạm ẩn thanh nổi" })];
    if taskbar {
        items.push((ID_SHOW_TASKBAR, "Hiện thanh tác vụ Windows"));
    }
    items.extend([(SEPARATOR, ""), (ID_RESTART, "Khởi động lại"), (ID_QUIT, "Thoát")]);
    items
}

pub struct Tray {
    hwnd: HWND,
}

impl Tray {
    /// Adds the icon. Call again after Explorer restarts (`TaskbarCreated`).
    pub fn add(hwnd: HWND) -> Tray {
        let tray = Tray { hwnd };
        tray.readd();
        tray
    }

    pub fn readd(&self) {
        unsafe {
            let mut nid = self.data();
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_APP_TRAY;
            // Icon resource 1 from res/app.rc.
            if let Ok(inst) = GetModuleHandleW(None) {
                nid.hIcon = LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default();
            }
            let tip: Vec<u16> = "PixelPerch".encode_utf16().collect();
            nid.szTip[..tip.len()].copy_from_slice(&tip);
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 1, ..Default::default() }
    }

    /// Shows the menu at the cursor and returns the chosen command.
    /// `taskbar`: our bar is replacing Windows' (offers to undo that).
    pub fn show_menu(&self, paused: bool, taskbar: bool) -> Option<TrayCommand> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (id, label) in menu_items(paused, taskbar) {
                if id == SEPARATOR {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                } else {
                    let _ = AppendMenuW(menu, MF_STRING, id as usize, &HSTRING::from(label));
                }
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            // Required so the menu closes when clicking elsewhere (documented quirk).
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                None,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            match cmd.0 as u32 {
                ID_SETTINGS => Some(TrayCommand::OpenSettings),
                ID_PAUSE => Some(TrayCommand::TogglePause),
                ID_RESTART => Some(TrayCommand::Restart),
                ID_QUIT => Some(TrayCommand::Quit),
                ID_SHOW_TASKBAR => Some(TrayCommand::ShowWindowsTaskbar),
                _ => None,
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_menu_offers_show_windows_taskbar_only_with_the_bar_on() {
        assert!(menu_items(false, true).iter().any(|(_, s)| *s == "Hiện thanh tác vụ Windows"));
        assert!(!menu_items(false, false).iter().any(|(_, s)| *s == "Hiện thanh tác vụ Windows"));
        assert!(menu_items(true, false).iter().any(|(_, s)| *s == "Hiện thanh nổi"));
    }
}
