//! A one-line text field in the island: what is typed, and the keyboard,
//! which it takes when clicked and hands back when done.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetActiveWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetParent, GetWindowThreadProcessId, SetForegroundWindow,
};

use crate::layout::RectF;
use crate::ui::painter::{Painter, TextStyle};
use crate::window::overlay;

pub const MAX_TEXT: usize = 64;
const CARET_H: f32 = 14.0;

/// The keyboard while something in the island is typed into.
#[derive(Default)]
pub struct Keyboard {
    active: bool,
    /// The window that had the keyboard before, and the island's own.
    prev: Option<isize>,
    own: isize,
}

impl Keyboard {
    pub fn active(&self) -> bool {
        self.active
    }

    /// Takes the keyboard (and Win32 focus/IME context) for the island's window.
    pub fn focus(&mut self, hwnd: HWND) {
        self.active = true;
        self.own = hwnd.0 as isize;
        if hwnd.0.is_null() {
            return;
        }
        let focused = unsafe {
            let fg = GetForegroundWindow();
            let foc = GetFocus();
            fg == hwnd && (foc == hwnd || GetParent(foc).is_ok_and(|p| p == hwnd))
        };
        if focused {
            return;
        }
        let prev = unsafe { GetForegroundWindow() };
        if prev != hwnd && !prev.0.is_null() {
            self.prev = Some(prev.0 as isize);
        }
        overlay::set_activatable(hwnd, true);
        unsafe {
            let cur = GetCurrentThreadId();
            let fg_tid = if prev.0.is_null() { 0 } else { GetWindowThreadProcessId(prev, None) };
            let attached = fg_tid != 0 && fg_tid != cur && AttachThreadInput(cur, fg_tid, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetActiveWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            if attached {
                let _ = AttachThreadInput(cur, fg_tid, false);
            }
        }
    }

    /// Whether what is typed comes here: the user may have clicked into
    /// another window since.
    pub fn has_keyboard(&self) -> bool {
        self.active && unsafe { GetForegroundWindow() }.0 as isize == self.own
    }

    /// Done, with the keyboard about to go elsewhere by itself.
    pub fn let_go(&mut self) {
        self.active = false;
        self.prev = None;
        if self.own != 0 {
            overlay::set_activatable(HWND(self.own as *mut _), false);
        }
    }

    /// Gives the keyboard back to the window that had it, unless the user
    /// has already moved on to another.
    pub fn release(&mut self) {
        let ours = self.has_keyboard();
        self.active = false;
        if self.own != 0 {
            overlay::set_activatable(HWND(self.own as *mut _), false);
        }
        if let Some(h) = self.prev.take().filter(|_| ours) {
            unsafe {
                let _ = SetForegroundWindow(HWND(h as *mut _));
            }
        }
    }

}

#[derive(Default)]
pub struct Field {
    pub text: String,
    ime_comp: String,
    keys: Keyboard,
}

impl Field {
    /// Being typed into, for a picture: without a window.
    #[cfg(test)]
    pub fn typed(text: &str) -> Field {
        Field { text: text.into(), ime_comp: String::new(), keys: Keyboard { active: true, ..Keyboard::default() } }
    }

    pub fn active(&self) -> bool {
        self.keys.active()
    }

    pub fn focus(&mut self, hwnd: HWND) {
        self.keys.focus(hwnd);
    }

    pub fn has_keyboard(&self) -> bool {
        self.keys.has_keyboard()
    }

    pub fn let_go(&mut self) {
        self.ime_comp.clear();
        self.keys.let_go();
    }

    pub fn release(&mut self) {
        self.ime_comp.clear();
        self.keys.release();
    }

    pub fn type_char(&mut self, c: char) {
        self.ime_comp.clear();
        self.text = edited(&self.text, c);
    }

    pub fn on_ime_comp(&mut self, comp: &str) {
        self.ime_comp = comp.to_string();
    }

    pub fn on_ime_commit(&mut self, committed: &str) {
        self.ime_comp.clear();
        for c in committed.chars() {
            self.text = edited(&self.text, c);
        }
    }

    /// The text (or `hint` while empty and unused) in `r`, with a caret.
    pub fn draw(&self, p: &mut Painter, r: RectF, hint: &str, size: f32) {
        let shown = if self.active() && !self.ime_comp.is_empty() {
            std::borrow::Cow::Owned(format!("{}{}", self.text, self.ime_comp))
        } else {
            std::borrow::Cow::Borrowed(self.text.as_str())
        };
        let hinting = shown.is_empty() && !self.active();
        let (text, color) = if hinting { (hint, p.theme.subtext) } else { (shown.as_ref(), p.theme.text) };
        let st = TextStyle { size, color, ..TextStyle::default() };
        let tw = p.text_width(text, &st).ceil();
        // Too long while typing: its end shows, where the typing is.
        let over = if self.active() { (tw + 3.0 - r.w).max(0.0) } else { 0.0 };
        if over > 0.0 {
            p.push_clip(r);
            p.text(text, RectF { x: r.x - over, w: tw + 2.0, ..r }, &st);
            p.pop_clip();
        } else {
            p.text(text, r, &st);
        }
        if self.active() {
            // A drawn caret, centred in the box (a typed "|" sits low).
            let x = caret_x(r.x, r.w, tw);
            let caret = RectF { x, y: r.y + (r.h - CARET_H) / 2.0, w: 1.5, h: CARET_H };
            let c = p.theme.text;
            p.round_rect(caret, 0.75, c);
        }
    }
}

/// `text` after typing `c` (Backspace deletes, Esc clears; other control
/// characters are ignored). At most `MAX_TEXT` characters.
fn edited(text: &str, c: char) -> String {
    match c {
        '\u{8}' => {
            let mut s = text.to_string();
            s.pop();
            s
        }
        '\u{1b}' => String::new(),
        c if c.is_control() || text.chars().count() >= MAX_TEXT => text.to_string(),
        c => format!("{text}{c}"),
    }
}

/// Where the caret goes: just after the typed text, never past the field's end.
fn caret_x(field_x: f32, field_w: f32, text_w: f32) -> f32 {
    field_x + text_w.min(field_w - 2.0) + 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_sits_after_the_text_and_never_past_the_field() {
        assert_eq!(caret_x(100.0, 80.0, 0.0), 101.0);
        assert_eq!(caret_x(100.0, 80.0, 30.0), 131.0);
        assert_eq!(caret_x(100.0, 80.0, 500.0), 179.0);
    }

    #[test]
    fn typing_edits_the_text() {
        assert_eq!(edited("ab", 'c'), "abc");
        assert_eq!(edited("abc", '\u{8}'), "ab");
        assert_eq!(edited("", '\u{8}'), "");
        assert_eq!(edited("abc", '\u{1b}'), "");
        assert_eq!(edited("ab", '\r'), "ab");
        assert_eq!(edited("ab", 'é'), "abé");
        let long = "x".repeat(MAX_TEXT);
        assert_eq!(edited(&long, 'y'), long);
    }
}
