//! Short popups (volume, mic, caps lock, brightness, Bluetooth, errors,
//! notifications), one at a time: levels and single words in a small pill,
//! the rest at `SizeClass::Popup`.

pub mod osd;
pub mod sources;
pub mod volume_keys;

use std::collections::VecDeque;
use std::mem::discriminant;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use crate::config::Rgba;
use crate::controls::bluetooth::{BtKind, strip_le_prefix};
use crate::layout::{RectF, SizeClass};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Debug, PartialEq)]
pub struct SwitchTarget {
    pub aumid: String,
    pub app: String,
    pub hint: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PopupClick {
    Switch(SwitchTarget),
    OpenBluetooth,
    CopyOtp { code: String, app: String },
    OpenScreenshot(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PopupKind {
    Volume { level: f32, muted: bool },
    Mic(bool),
    Caps(bool),
    Brightness(u8),
    Bluetooth { name: String, connected: bool, battery: Option<u8>, kind: BtKind },
    Error(String),
    Notification { id: u32, aumid: String, app: String, title: String, otp: Option<String>, avatar: Option<String> },
    Screenshot { path: String, copied: bool },
    /// Something the Tools or Agent tab has done (optionally targets an app window).
    Note { glyph: char, title: String, detail: String, target: Option<String> },
}

const ERROR_MS: u64 = 5000;
const LONG_MS: u64 = 4500;
const OTP_MS: u64 = 6500;
const BT_DISCONNECT_MS: u64 = 3000;

impl PopupKind {
    /// How long this kind shows; `configured` is `popups.duration_ms`.
    fn duration(&self, configured: u64) -> u64 {
        match self {
            PopupKind::Error(_) => ERROR_MS,
            PopupKind::Bluetooth { connected: false, .. } => BT_DISCONNECT_MS,
            PopupKind::Notification { otp: Some(_), .. } | PopupKind::Screenshot { .. } => OTP_MS,
            PopupKind::Bluetooth { connected: true, .. } | PopupKind::Notification { .. } | PopupKind::Note { .. } => LONG_MS,
            _ => configured,
        }
    }

    /// The island's size for it.
    pub fn size(&self) -> SizeClass {
        match self {
            PopupKind::Volume { .. } | PopupKind::Brightness(_) | PopupKind::Mic(_) | PopupKind::Caps(_) => SizeClass::Level,
            PopupKind::Bluetooth { .. } | PopupKind::Error(_) | PopupKind::Notification { .. } | PopupKind::Screenshot { .. } | PopupKind::Note { .. } => {
                SizeClass::Popup
            },
        }
    }

    /// Windows has a popup of its own for it.
    pub fn doubles_windows(&self) -> bool {
        matches!(self, PopupKind::Volume { .. } | PopupKind::Brightness(_))
    }

    /// Action to perform when the user clicks this popup.
    pub fn click_action(&self) -> Option<PopupClick> {
        match self {
            PopupKind::Notification { otp: Some(code), app, .. } => {
                Some(PopupClick::CopyOtp { code: code.clone(), app: app.clone() })
            }
            PopupKind::Notification { aumid, app, title, .. } => {
                Some(PopupClick::Switch(SwitchTarget { aumid: aumid.clone(), app: app.clone(), hint: title.clone() }))
            }
            PopupKind::Screenshot { path, .. } => Some(PopupClick::OpenScreenshot(path.clone())),
            PopupKind::Note { target: Some(ws), .. } => {
                Some(PopupClick::Switch(SwitchTarget { aumid: String::new(), app: "Antigravity".into(), hint: ws.clone() }))
            }
            PopupKind::Bluetooth { .. } => Some(PopupClick::OpenBluetooth),
            _ => None,
        }
    }

    /// Whether `other` replaces this popup in place instead of queuing after it.
    fn same_slot(&self, other: &PopupKind) -> bool {
        match (self, other) {
            (PopupKind::Bluetooth { name: a, .. }, PopupKind::Bluetooth { name: b, .. }) => {
                strip_le_prefix(a).eq_ignore_ascii_case(strip_le_prefix(b))
            }
            _ => discriminant(self) == discriminant(other),
        }
    }

    /// True when `other` only enriches battery info on an already-showing Bluetooth connect popup.
    fn is_battery_fill_for(&self, other: &PopupKind) -> bool {
        matches!(
            (self, other),
            (
                PopupKind::Bluetooth { connected: true, battery: None, .. },
                PopupKind::Bluetooth { connected: true, battery: Some(_), .. }
            )
        )
    }
}

/// One popup at a time. A popup sharing a slot replaces the showing one
/// (or a waiting one) and restarts its timer; distinct devices and other
/// kinds wait in order. A waiting popup's time starts when the one before it ends.
#[derive(Default)]
pub struct PopupQueue {
    showing: Option<(PopupKind, u64)>,
    waiting: VecDeque<(PopupKind, u64)>,
}

impl PopupQueue {
    pub fn push(&mut self, k: PopupKind, now_ms: u64, duration_ms: u64) {
        let dur = k.duration(duration_ms);
        if let Some((cur, deadline)) = &mut self.showing {
            if cur.same_slot(&k) {
                let keep_deadline = cur.is_battery_fill_for(&k);
                *cur = k;
                if !keep_deadline {
                    *deadline = now_ms + dur;
                }
                return;
            }
        } else {
            self.showing = Some((k, now_ms + dur));
            return;
        }
        if let Some(slot) = self.waiting.iter_mut().find(|(w, _)| w.same_slot(&k)) {
            *slot = (k, dur);
        } else {
            self.waiting.push_back((k, dur));
        }
    }

    /// The popup to show at `now_ms`, advancing past expired ones.
    pub fn current(&mut self, now_ms: u64) -> Option<&PopupKind> {
        while let Some((_, deadline)) = self.showing {
            if now_ms < deadline {
                break;
            }
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, deadline + d));
        }
        self.showing.as_ref().map(|(k, _)| k)
    }

    /// When the showing popup ends (for arming a one-shot timer).
    pub fn deadline(&self) -> Option<u64> {
        self.showing.as_ref().map(|(_, d)| *d)
    }

    /// The popup currently showing without advancing timers.
    pub fn peek(&self) -> Option<&PopupKind> {
        self.showing.as_ref().map(|(k, _)| k)
    }

    /// Extends the currently showing popup's deadline to at least `min_deadline`.
    pub fn extend_current(&mut self, min_deadline: u64) {
        if let Some((_, deadline)) = &mut self.showing {
            *deadline = (*deadline).max(min_deadline);
        }
    }

    /// Empties it.
    pub fn clear(&mut self) {
        self.showing = None;
        self.waiting.clear();
    }
}

/// What a popup shows: an icon, a title, a detail line and optionally a level bar.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupContent {
    pub glyph: char,
    pub title: String,
    pub detail: String,
    /// 0..=1 for level popups (volume, brightness).
    pub level: Option<f32>,
}

fn on_off(b: bool) -> String {
    if b { "Bật".into() } else { "Tắt".into() }
}

pub fn popup_content(k: &PopupKind) -> PopupContent {
    let (glyph, title, detail, level) = match k {
        PopupKind::Volume { level, muted } => {
            let glyph = match (*muted, *level) {
                (true, _) => '\u{E74F}',
                (_, l) if l < 0.01 => '\u{E992}',
                (_, l) if l < 0.34 => '\u{E993}',
                (_, l) if l < 0.67 => '\u{E994}',
                _ => '\u{E995}',
            };
            let detail = if *muted { "Tắt tiếng".into() } else { format!("{}%", (level * 100.0).round() as u32) };
            (glyph, "Âm lượng".into(), detail, Some(*level))
        }
        PopupKind::Mic(muted) => {
            let glyph = if *muted { '\u{EC54}' } else { '\u{E720}' };
            (glyph, "Micrô".into(), if *muted { "Tắt tiếng".into() } else { "Bật".into() }, None)
        }
        PopupKind::Caps(on) => ('\u{E765}', "Caps Lock".into(), on_off(*on), None),
        PopupKind::Brightness(b) => ('\u{E706}', "Độ sáng".into(), format!("{b}%"), Some(*b as f32 / 100.0)),
        PopupKind::Bluetooth { name, connected, battery, kind } => {
            let detail = match (*connected, battery) {
                (true, Some(b)) => format!("Đã kết nối · Pin {b}%"),
                (true, None) => "Đã kết nối".into(),
                (false, _) => "Đã ngắt kết nối".into(),
            };
            (kind.glyph(), name.clone(), detail, None)
        }
        PopupKind::Error(msg) => ('\u{E783}', "Lỗi cài đặt".into(), msg.clone(), None),
        PopupKind::Notification { app, otp: Some(_), .. } => ('\u{E8C8}', format!("Mã xác thực · {app}"), "Bấm để sao chép mã".into(), None),
        PopupKind::Notification { app, title, .. } => ('\u{EA8F}', app.clone(), title.clone(), None),
        PopupKind::Screenshot { copied, .. } => (
            '\u{E722}',
            "Ảnh chụp màn hình".into(),
            if *copied { "Đã chép · Kéo ra để thả hoặc bấm mở" } else { "Kéo ra để thả hoặc bấm mở" }.into(),
            None,
        ),
        PopupKind::Note { glyph, title, detail, .. } => (*glyph, title.clone(), detail.clone(), None),
    };
    PopupContent { glyph, title, detail, level }
}

/// The small pill: an icon, then a bar and its number, or a name and a word.
fn draw_small(p: &mut Painter, r: RectF, c: &PopupContent) {
    let theme = p.theme.clone();
    let icon = RectF { x: r.x + 12.0, y: r.y, w: 20.0, h: r.h };
    p.icon(c.glyph, icon, 15.0, theme.text);
    let word = TextStyle { size: 12.5, weight: 600, color: theme.text, align: Align::Right, ..TextStyle::default() };
    let (left, right) = (icon.x + icon.w + 10.0, r.x + r.w - 16.0);
    let word_w = 58.0;
    p.text(&c.detail, RectF { x: right - word_w, y: r.y, w: word_w, h: r.h }, &word);
    let rest = RectF { x: left, y: r.y, w: right - word_w - 8.0 - left, h: r.h };
    match c.level {
        Some(level) => {
            let color = if c.detail == "Tắt tiếng" { theme.subtext } else { theme.accent };
            p.progress(RectF { y: r.y + (r.h - 5.0) / 2.0, h: 5.0, ..rest }, level, color);
        }
        None => p.text(&c.title, rest, &TextStyle { align: Align::Left, ..word }),
    }
}

/// Draws a popup filling `r` (the island at the popup's size).
pub fn draw(p: &mut Painter, r: RectF, k: &PopupKind, thumb: Option<&ID2D1Bitmap1>) {
    let c = popup_content(k);
    if k.size() == SizeClass::Level {
        return draw_small(p, r, &c);
    }
    let theme = p.theme.clone();
    let accent = match k {
        PopupKind::Error(_) => Rgba(0xFF, 0x6B, 0x6B, 0xFF),
        PopupKind::Bluetooth { connected: false, .. } => theme.subtext,
        _ => theme.accent,
    };
    let is_shot = matches!(k, PopupKind::Screenshot { .. });
    let tile = if is_shot {
        RectF { x: r.x + 12.0, y: r.y + (r.h - 40.0) / 2.0, w: 56.0, h: 40.0 }
    } else {
        RectF { x: r.x + 12.0, y: r.y + (r.h - 40.0) / 2.0, w: 40.0, h: 40.0 }
    };
    if let Some(bmp) = thumb {
        p.image(bmp, tile, 10.0);
    } else {
        p.round_rect(tile, 12.0, Rgba(accent.0, accent.1, accent.2, 0x2E));
        p.icon(c.glyph, tile, 18.0, accent);
    }

    let otp_code = match k {
        PopupKind::Notification { otp: Some(code), .. } => Some(code.as_str()),
        _ => None,
    };
    let otp_pill_w = if let Some(code) = otp_code {
        let label = format!("\u{E8C8} {code}");
        let pill_w = (p.text_width(&label, &TextStyle { size: 13.0, weight: 700, mono: true, ..TextStyle::default() }) + 22.0).max(86.0);
        let pill = RectF { x: r.x + r.w - 14.0 - pill_w, y: r.y + (r.h - 32.0) / 2.0, w: pill_w, h: 32.0 };
        p.round_rect(pill, 16.0, theme.accent);
        let ink = Rgba(0x10, 0x10, 0x12, 0xFF);
        p.text(&label, pill, &TextStyle { size: 13.0, weight: 700, color: ink, align: Align::Center, mono: true, ..TextStyle::default() });
        pill_w + 10.0
    } else {
        0.0
    };

    let text_x = tile.x + tile.w + 12.0;
    let text_w = (r.x + r.w - 16.0 - text_x - otp_pill_w).max(0.0);
    let title = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let sub = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..TextStyle::default() };
    p.text(&c.title, RectF { x: text_x, y: r.y + 10.0, w: text_w, h: 20.0 }, &title);
    p.text(&c.detail, RectF { x: text_x, y: r.y + 30.0, w: text_w, h: 18.0 }, &sub);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_content_shows_percent_and_mute_glyph() {
        let c = popup_content(&PopupKind::Volume { level: 0.42, muted: false });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Âm lượng", "42%", Some(0.42)));
        let m = popup_content(&PopupKind::Volume { level: 0.42, muted: true });
        assert_eq!((m.glyph, m.detail.as_str()), ('\u{E74F}', "Tắt tiếng"));
    }

    #[test]
    fn bluetooth_content_shows_kind_battery_and_disconnect() {
        let c = popup_content(&PopupKind::Bluetooth {
            name: "Buds".into(),
            connected: true,
            battery: Some(80),
            kind: BtKind::Headphones,
        });
        assert_eq!((c.glyph, c.title.as_str(), c.detail.as_str(), c.level), ('\u{E7F6}', "Buds", "Đã kết nối · Pin 80%", None));
        let n = popup_content(&PopupKind::Bluetooth {
            name: "Mouse".into(),
            connected: true,
            battery: None,
            kind: BtKind::Mouse,
        });
        assert_eq!((n.glyph, n.detail.as_str()), ('\u{E962}', "Đã kết nối"));
        let d = popup_content(&PopupKind::Bluetooth {
            name: "Mouse".into(),
            connected: false,
            battery: Some(50),
            kind: BtKind::Mouse,
        });
        assert_eq!(d.detail, "Đã ngắt kết nối");
        assert_eq!(
            PopupKind::Bluetooth { name: "Mouse".into(), connected: true, battery: None, kind: BtKind::Mouse }.click_action(),
            Some(PopupClick::OpenBluetooth)
        );
    }

    #[test]
    fn caps_and_mic_content() {
        assert_eq!(popup_content(&PopupKind::Caps(true)).detail, "Bật");
        assert_eq!(popup_content(&PopupKind::Mic(true)).glyph, '\u{EC54}');
        assert_eq!(popup_content(&PopupKind::Brightness(70)).level, Some(0.7));
    }

    #[test]
    fn same_kind_replaces_and_extends() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Volume { level: 0.2, muted: false }, 0, 1500);
        q.push(PopupKind::Volume { level: 0.4, muted: false }, 1000, 1500);
        assert_eq!(q.current(2400), Some(&PopupKind::Volume { level: 0.4, muted: false }));
        assert_eq!(q.current(2600), None);
    }

    #[test]
    fn different_kind_queues_fifo() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1500);
        q.push(PopupKind::Mic(true), 100, 1500);
        assert_eq!(q.current(200), Some(&PopupKind::Caps(true)));
        assert_eq!(q.current(1600), Some(&PopupKind::Mic(true)));
        assert_eq!(q.current(3200), None);
    }

    #[test]
    fn expired_popup_advances() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Brightness(50), 0, 1000);
        q.push(PopupKind::Caps(false), 0, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Caps(false)));
        assert!(q.deadline().is_some());
    }

    #[test]
    fn error_uses_5000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Error("bad".into()), 0, 1500);
        assert!(q.current(4999).is_some());
        assert!(q.current(5001).is_none());
    }

    #[test]
    fn bluetooth_and_notification_use_4500ms_and_disconnect_uses_3000ms() {
        let mut q = PopupQueue::default();
        q.push(
            PopupKind::Bluetooth { name: "Buds".into(), connected: true, battery: Some(80), kind: BtKind::Headphones },
            0,
            1500,
        );
        assert!(q.current(4499).is_some());
        assert!(q.current(4501).is_none());

        q.push(
            PopupKind::Bluetooth { name: "Buds".into(), connected: false, battery: None, kind: BtKind::Headphones },
            5000,
            1500,
        );
        assert!(q.current(7999).is_some());
        assert!(q.current(8001).is_none());
    }

    #[test]
    fn distinct_bluetooth_devices_queue_and_battery_updates_in_place() {
        let mut q = PopupQueue::default();
        q.push(
            PopupKind::Bluetooth { name: "Buds".into(), connected: true, battery: None, kind: BtKind::Headphones },
            0,
            1500,
        );
        q.push(
            PopupKind::Bluetooth { name: "Mouse".into(), connected: true, battery: Some(65), kind: BtKind::Mouse },
            200,
            1500,
        );
        // Late battery fill updates Buds in place without replacing Mouse in queue or resetting deadline.
        q.push(
            PopupKind::Bluetooth { name: "Buds".into(), connected: true, battery: Some(90), kind: BtKind::Headphones },
            700,
            1500,
        );
        assert_eq!(
            q.current(1000),
            Some(&PopupKind::Bluetooth { name: "Buds".into(), connected: true, battery: Some(90), kind: BtKind::Headphones })
        );
        assert_eq!(
            q.current(4501),
            Some(&PopupKind::Bluetooth { name: "Mouse".into(), connected: true, battery: Some(65), kind: BtKind::Mouse })
        );
        assert_eq!(q.current(9001), None);
    }

    #[test]
    fn same_kind_waiting_in_queue_is_updated_in_place() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1000);
        q.push(PopupKind::Volume { level: 0.1, muted: false }, 0, 1000);
        q.push(PopupKind::Volume { level: 0.9, muted: false }, 10, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Volume { level: 0.9, muted: false }));
    }
}
