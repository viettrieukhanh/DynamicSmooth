//! Panels shown in the expanded island, and their order from config.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;

use crate::config::{Config, Rgba};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::Painter;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum PanelId {
    Music,
    Agent,
    Notes,
    Tools,
    Shelf,
    Clipboard,
    Notifications,
    Controls,
}

impl PanelId {
    pub fn config_name(self) -> &'static str {
        match self {
            PanelId::Music => "music",
            PanelId::Agent => "agent",
            PanelId::Notes => "notes",
            PanelId::Tools => "tools",
            PanelId::Shelf => "shelf",
            PanelId::Clipboard => "clipboard",
            PanelId::Notifications => "notifications",
            PanelId::Controls => "controls",
        }
    }

    pub fn from_config_name(s: &str) -> Option<PanelId> {
        match s.to_ascii_lowercase().as_str() {
            "music" => Some(PanelId::Music),
            "agent" => Some(PanelId::Agent),
            "notes" => Some(PanelId::Notes),
            "tools" => Some(PanelId::Tools),
            "shelf" => Some(PanelId::Shelf),
            "clipboard" => Some(PanelId::Clipboard),
            "notifications" => Some(PanelId::Notifications),
            "controls" => Some(PanelId::Controls),
            _ => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            PanelId::Music => "Nhạc",
            PanelId::Agent => "Agent",
            PanelId::Notes => "Ghi chú",
            PanelId::Tools => "Công cụ",
            PanelId::Shelf => "Kệ tệp",
            PanelId::Clipboard => "Bảng nhớ tạm",
            PanelId::Notifications => "Thông báo",
            PanelId::Controls => "Điều khiển nhanh",
        }
    }

    /// Segoe Fluent Icons glyph for the tab.
    pub fn glyph(self) -> char {
        match self {
            PanelId::Music => '\u{E8D6}',
            PanelId::Agent => '\u{E99A}',
            PanelId::Notes => '\u{E70B}',
            PanelId::Tools => '\u{E90F}',
            PanelId::Shelf => '\u{E7B8}',
            PanelId::Clipboard => '\u{E77F}',
            PanelId::Notifications => '\u{EA8F}',
            PanelId::Controls => '\u{E713}',
        }
    }
}

/// Panels in config order; unknown names and duplicates are dropped.
pub fn panel_order(names: &[String]) -> Vec<PanelId> {
    let mut out = Vec::new();
    for id in names.iter().filter_map(|n| PanelId::from_config_name(n)) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// What a panel may use while handling input or events.
pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub tx: &'a EventSender,
    pub hwnd: HWND,
    pub dev: &'a RenderDevice,
}

/// A small live indicator shown on the collapsed strip (music playing, unread dot).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripIndicator {
    pub glyph: char,
    pub color: Rgba,
}

/// One tab of the expanded island. Bool returns mean "needs redraw".
pub trait Panel {
    fn id(&self) -> PanelId;
    fn on_open(&mut self, ctx: &mut Ctx);
    fn on_close(&mut self, ctx: &mut Ctx);
    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>);
    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool;
    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool;
    fn strip_indicator(&self) -> Option<StripIndicator> {
        None
    }
    /// How often the open panel needs redrawing (e.g. a moving seek wave);
    /// `None` when it only changes on events.
    fn tick_ms(&self) -> Option<u32> {
        None
    }
    /// A typed character while the panel has keyboard focus.
    fn on_char(&mut self, _c: char, _ctx: &mut Ctx) -> bool {
        false
    }
    /// In-progress IME composition text while typing (e.g. Vietnamese Telex).
    fn on_ime_comp(&mut self, _s: &str, _ctx: &mut Ctx) -> bool {
        false
    }
    /// Committed IME composition text.
    fn on_ime_commit(&mut self, _s: &str, _ctx: &mut Ctx) -> bool {
        false
    }
    /// Caret position in island DIPs for anchoring the OS IME candidate popup.
    fn ime_pos(&self) -> Option<(f32, f32)> {
        None
    }
    /// Current `(text, sel_start_byte, sel_end_byte)` when an input field is focused.
    fn edit_state(&self) -> Option<(&str, usize, usize)> {
        None
    }
    /// Keeps Win32 keyboard activation on the overlay even when `edit_state()` bypasses `EditProxy`.
    fn keep_activatable(&self) -> bool {
        false
    }
    /// Applies updated text and selection synced back from the Win32 `EDIT` proxy.
    fn sync_edit(&mut self, _text: &str, _start: usize, _end: usize, _ctx: &mut Ctx) -> bool {
        false
    }
    /// A key that types nothing (arrows) while the panel has the keyboard.
    fn on_key(&mut self, _key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        false
    }
    /// The mouse button went down at a point of the island; true: the panel
    /// wants to know where it goes (`on_press_move`) until it is up.
    fn on_press(&mut self, _x: f32, _y: f32, _ctx: &mut Ctx) -> bool {
        false
    }
    fn on_press_move(&mut self, _x: f32, _y: f32) {}
    /// Where the pointer is (before a wheel turn).
    fn on_hover(&mut self, _x: f32, _y: f32) {}
    /// In use though the pointer is elsewhere: the island stays open.
    fn holds_open(&self) -> bool {
        false
    }
    /// Mouse wheel over the open panel (120 per notch, positive = away).
    fn on_wheel(&mut self, _delta: i32) -> bool {
        false
    }
    /// Active media source app identifier (for scrolling its volume on the pill).
    fn active_audio_app(&self) -> Option<String> {
        None
    }
    /// The island was shown or hidden (fullscreen app, paused).
    fn on_visibility(&mut self, _visible: bool) {}
    /// Opens the panel's Bluetooth device view directly (when triggered by a Bluetooth popup).
    fn open_bluetooth(&mut self) -> bool {
        false
    }
    /// Sets the previous foreground window for safe paste-back after hotkey open.
    fn set_paste_target(&mut self, _hwnd: isize) {}
    /// Popups the panel wants shown (new notifications).
    fn take_popups(&mut self) -> Vec<crate::popups::PopupKind> {
        Vec::new()
    }
    /// A countdown to show on the closed island while nothing plays.
    fn countdown(&self) -> Option<String> {
        None
    }
    /// Something live to show on the closed island (music playing).
    fn live(&self) -> Option<Live> {
        None
    }
}

/// What the closed island shows for a live activity.
pub struct Live {
    pub art: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    pub color: crate::config::Rgba,
    pub playing: bool,
    pub title: String,
    pub artist: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_order_keeps_config_order_drops_unknown_and_dupes() {
        let names = ["clipboard", "bogus", "music", "clipboard"].map(String::from);
        assert_eq!(panel_order(&names), [PanelId::Clipboard, PanelId::Music]);
    }

    #[test]
    fn config_names_round_trip() {
        let names = crate::config::Config::default().panels;
        let order = panel_order(&names);
        assert_eq!(order.len(), names.len());
        assert_eq!(order.iter().map(|id| id.config_name()).collect::<Vec<_>>(), names);
        assert_eq!(PanelId::from_config_name("MUSIC"), Some(PanelId::Music));
    }
}
