//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The resting island (`Collapsed`, `Idle`, or `Slim`) uses `SetWindowRgn` so
//! clicks directly on it open the island while clicks anywhere else pass
//! through; hover-to-open also activates on a 100 ms poll while `Normal`.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, HIMC, ImmGetCompositionStringW, ImmGetContext,
    ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_LWIN, VK_PROCESSKEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SPI_SETDESKWALLPAPER, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, ShowWindow, WA_INACTIVE,
    WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_COMMAND, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY,
    WM_IME_CHAR, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSKEYUP, WM_TIMER,
    WM_UNICHAR,
};
use windows::core::{HSTRING, Result, w};

use crate::config::{self, Config, ConfigHolder, Dodge, FollowMode};
use crate::events::{
    AppEvent, EventSender, WM_APP_AGENT, WM_APP_ANIM_DONE, WM_APP_CLIPBOARD_HOTKEY, WM_APP_EDIT_ESC, WM_APP_EDIT_KEY,
    WM_APP_EDIT_SYNC, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_PICKER, WM_APP_PREVIEW, WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY,
};
use crate::layout::{RectF, RectI, SizeClass, corner_radius, frame_rect, island_rect, island_size_dip, rest_click_rect};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::controls::network::NetworkWatch;
use crate::popups::sources::{self, AudioWatch, BluetoothWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupClick, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, dodge_zone, hover_zone, presence, rest_size};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::taskbar::{self, clock};
use crate::tools::{self, News, capture, picker::{self, Picked, Picker}};
use crate::ui::edit_proxy::{EN_CHANGE_CODE, EditProxy};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Painter, TextCache, TextStyle, draw_on};
use crate::ui::tabs::draw_tabs;
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, overlay};

const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar).
const TIMER_TICK: usize = 4;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
/// The island closes before a screenshot asked for in it.
const TIMER_SHOT: usize = 9;
const SHOT_WAIT_MS: u32 = 450;
const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 100;
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Content fades: out fast when closing, in once the shape has mostly grown.
const FADE_OUT_MS: i64 = 90;
const FADE_IN_MS: i64 = 160;
const FADE_IN_DELAY_MS: i64 = 90;

pub struct App {
    pub cfg: ConfigHolder,
    config_text: String,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    text: TextCache,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    dwell: HoverDwell,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    /// True while a shape transition to a closed/popup size is animating.
    animating: bool,
    /// Window-relative click region applied via `SetWindowRgn`, if any.
    clipped: Option<RectI>,
    paused: bool,
    polling: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    panels: Vec<Box<dyn Panel>>,
    active: usize,
    hits: Vec<HitRegion>,
    /// The seek bar being dragged (DIP rect), while the button is down.
    /// A slider or seek bar being dragged: its rect and its action.
    dragging: Option<(RectF, Action)>,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    /// Suppresses the matching `WM_LBUTTONUP` after clicking a resting island open.
    just_opened: bool,
    /// True while a mouse press started on a clickable popup (`SizeClass::Popup`).
    popup_pressed: bool,
    /// When dragging a screenshot popup out to another app (`(x_dip, y_dip, path)`).
    popup_drag: Option<(f32, f32, String)>,
    /// Cached thumbnail/avatar bitmap for the currently showing popup.
    popup_thumb: Option<(String, windows::Win32::Graphics::Direct2D::ID2D1Bitmap1)>,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    /// Hidden native Win32 `EDIT` child window for Windows Telex & IME support.
    edit_proxy: Option<EditProxy>,
    popups: PopupQueue,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    network: Option<NetworkWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from the dock: stays open until this tick (ms) or until the
    /// pointer arrives, as it starts far from the island.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    clip_winv: Option<crate::clipboard::hotkey::WinVHook>,
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: bool,
    tray: Tray,
    taskbar_created: u32,
    /// Single-instance mutex; released early on Restart.
    mutex: HANDLE,
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || size == SizeClass::Slim;
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_dip(island, size) * scale)
}

fn luminance(c: crate::config::Rgba) -> f32 {
    0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2)
}

/// Keeps the full Slim bar within a readable mid-luminance band `[75, 185]`
/// so it never disappears into pitch-black dark mode or washed-out light titlebars.
fn slim_bar_color(accent: crate::config::Rgba, live: Option<crate::config::Rgba>) -> crate::config::Rgba {
    let c = live.unwrap_or(accent);
    let lum = luminance(c);
    if lum < 75.0 {
        let boost = (75.0 - lum) / 75.0 * 0.45;
        let lift = |v: u8| (f32::from(v) + (255.0 - f32::from(v)) * boost).round().clamp(0.0, 255.0) as u8;
        return crate::config::Rgba(lift(c.0), lift(c.1), lift(c.2), 0xF5);
    }
    if lum > 185.0 {
        let scale = 185.0 / lum;
        let dim = |v: u8| (f32::from(v) * scale).round().clamp(0.0, 255.0) as u8;
        return crate::config::Rgba(dim(c.0), dim(c.1), dim(c.2), 0xF5);
    }
    crate::config::Rgba(c.0, c.1, c.2, 0xF5)
}

/// Draws the entire Slim bar as a single uniform colored pill (accent when idle,
/// album color when music plays), clamped for contrast on both light and dark apps.
fn draw_slim(p: &mut Painter, r: RectF, theme: &crate::config::Theme, live_color: Option<crate::config::Rgba>) {
    let radius = (r.h / 2.0).max(2.0);
    let fill = slim_bar_color(theme.accent, live_color);
    p.round_rect(r, radius, fill);

    let rim_col = if luminance(fill) >= 135.0 {
        crate::config::Rgba(0x00, 0x00, 0x00, 0x38)
    } else {
        crate::config::Rgba(0xFF, 0xFF, 0xFF, 0x48)
    };
    let rim = RectF { x: r.x + 0.4, y: -1.5, w: (r.w - 0.8).max(0.0), h: r.h + 1.1 };
    p.stroke_round_rect(rim, radius, 0.8, rim_col);
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and status indicators.
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, indicators: &[crate::panels::StripIndicator], countdown: Option<String>) {
    let time = clock::clock_text().0;
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(clock::day_text);
    let bold = TextStyle { size: IDLE_TEXT, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, color: soft_color, ..TextStyle::default() };
    let (tw, dw) = (p.text_width(&time, &bold).ceil() + 1.0, p.text_width(&day, &soft).ceil() + 1.0);
    let mark = if indicators.is_empty() { 0.0 } else { 4.0 + 14.0 * indicators.len() as f32 };
    let x = area.x + ((area.w - tw - IDLE_GAP - dw - mark) / 2.0).max(12.0);
    p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold);
    p.text(&day, RectF { x: x + tw + IDLE_GAP, y: area.y, w: dw, h: area.h }, &soft);
    for (idx, d) in indicators.iter().enumerate() {
        let ix = x + tw + IDLE_GAP + dw + 4.0 + 14.0 * idx as f32;
        p.icon(d.glyph, RectF { x: ix, y: area.y, w: 14.0, h: area.h }, 10.0, d.color);
    }
}

fn make_panel(id: PanelId, tx: &EventSender) -> Box<dyn Panel> {
    match id {
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Agent => Box::new(crate::agent::panel::AgentPanel::new()),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::Shelf => Box::new(crate::shelf::panel::ShelfPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new()),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    let order = panel_order(&cfg.panels);
    if order.is_empty() { vec![PanelId::Music] } else { order }
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx),
        })
        .collect()
}

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

impl App {
    pub fn new(cfg: Config, tx: EventSender, rx: Receiver<AppEvent>, mutex: HANDLE) -> Result<Self> {
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        visual.set_motion_style(cfg.general.motion);
        visual.set_theme(cfg.active_theme())?;
        let monitor = choose_monitor(&cfg).unwrap_or(MonitorInfo {
            id: String::new(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        });
        let _ = visual.enable_shadow(&dev, monitor.scale, cfg.active_theme());
        let tray = Tray::add(hwnd);
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx);
        config::watch::spawn(config::data_dir(), tx.clone());
        let mut app = App {
            cfg: ConfigHolder { current: cfg },
            config_text: read_config_text(),
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            text: TextCache::default(),
            monitor,
            monitor_count: monitors::enumerate().len(),
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            dwell: HoverDwell::default(),
            window_rect: RectI::default(),
            target_rect: RectI::default(),
            animating: false,
            clipped: None,
            paused: false,
            polling: false,
            tracking_leave: false,
            collapse_pending: false,
            panels,
            active: 0,
            hits: Vec::new(),
            dragging: None,
            press: None,
            pressed_in: false,
            just_opened: false,
            popup_pressed: false,
            popup_drag: None,
            popup_thumb: None,
            half_char: None,
            edit_proxy: EditProxy::new(hwnd),
            popups: PopupQueue::default(),
            audio: None,
            bluetooth: None,
            network: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            clip_winv: None,
            preview: None,
            picker: None,
            shot_whole: false,
            tray,
            taskbar_created,
            mutex,
        };
        app.resize_content()?;
        overlay::set_click_through(hwnd, true);
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.update_foreground_watch();
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::shelf::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        app.apply_autostart();
        if !crate::store::STORE
            && let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            crate::setup::install::tidy(dir);
        }
        app.look_at_wallpaper(false);
        Ok(app)
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || (t.enabled && t.mic) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("audio watch failed: {e}")))
                    .ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                self.caps_registered = sources::register_caps_lock(hwnd).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}")))
                    .ok();
            }
        } else {
            self.bluetooth = None;
        }
        let need_net = (t.enabled || t.preview) || self.panels.iter().any(|p| p.id() == PanelId::Controls);
        if need_net {
            if self.network.is_none() {
                self.network = NetworkWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("network watch failed: {e}")))
                    .ok();
            }
        } else {
            self.network = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                Job::Clipboard if has(PanelId::Clipboard) && !self.cfg.current.clipboard.key.is("win+v") => {
                    self.cfg.current.clipboard.key
                }
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        let want_winv = self.panels.iter().any(|p| p.id() == PanelId::Clipboard) && self.cfg.current.clipboard.key.is("win+v");
        if want_winv {
            if self.clip_winv.is_none() {
                match crate::clipboard::hotkey::WinVHook::start(hwnd) {
                    Ok(h) => self.clip_winv = Some(h),
                    Err(e) => log::debug(&format!("win+v hook failed: {e}")),
                }
            }
        } else {
            self.clip_winv = None;
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(format!("{key} đang bị ứng dụng khác chiếm. Chọn phím khác trong Cài đặt › Thẻ.")));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    /// The screenshot key, or the Tools tab once the island has closed.
    fn take_shot(&mut self, whole: bool) {
        // Pressed again: never mind.
        if self.picker.take().is_some() {
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
            }
            Ok(())
        });
        if let Err(e) = grabbed {
            log::debug(&format!("screenshot failed: {e}"));
            self.note(tools::panel::GLYPH_TROUBLE, "Không chụp được", "Windows hiện không cho phép");
        }
    }

    fn on_picker(&mut self, s: picker::Signal, lparam: LPARAM) {
        let Some(p) = &mut self.picker else { return };
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text, self.cfg.current.active_theme()) else { return };
        self.picker = None;
        if let Picked::Part(shot) = end {
            capture::save(shot, self.tx.clone());
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into(), target: None });
    }

    fn dismiss_popup_to_rest(&mut self) {
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("popup dismiss failed: {e}"));
        }
    }

    fn click_popup(&mut self) {
        let click = self.popups.peek().and_then(PopupKind::click_action);
        self.popups.clear();
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        self.dwell.block_until_leave();
        match click {
            Some(PopupClick::OpenBluetooth) => self.open_bluetooth_controls(),
            Some(PopupClick::CopyOtp { code, app }) => {
                let _ = crate::clipboard::watch::write(self.hwnd(), crate::clipboard::watch::Payload::Text(&code));
                self.push_popup(PopupKind::Note {
                    glyph: '\u{E8C8}',
                    title: "Đã sao chép mã".into(),
                    detail: format!("{code} · {app}"),
                    target: None,
                });
            }
            Some(PopupClick::OpenScreenshot(path)) => {
                self.dismiss_popup_to_rest();
                crate::controls::system::open(&path);
            }
            Some(PopupClick::Switch(t)) => {
                self.dismiss_popup_to_rest();
                crate::notifications::panel::open_target(&t.aumid, &t.app, &t.hint);
            }
            None => self.dismiss_popup_to_rest(),
        }
    }

    /// Expands onto Quick Controls -> Bluetooth when clicking a Bluetooth popup,
    /// or opens Windows Bluetooth settings if Quick Controls is hidden.
    fn open_bluetooth_controls(&mut self) {
        let tab = self.panels.iter().position(|p| p.id() == PanelId::Controls);
        let can = tab.is_some() && !self.paused && self.presence != Presence::Hidden;
        if let (ControlsAction::Notch, Some(idx)) = (controls_action(can), tab) {
            self.active = idx;
            self.expand();
            if self.size == SizeClass::Expanded {
                if self.with_active(|p, _| p.open_bluetooth()) {
                    self.redraw();
                }
                self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
            }
            return;
        }
        self.dismiss_popup_to_rest();
        crate::controls::system::open("ms-settings:bluetooth");
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Shot(Ok(s)) => {
                use crate::clipboard::watch::{Payload, write};
                let copied = self.cfg.current.screenshots.copy
                    && write(self.hwnd(), Payload::Image { png: &s.png, dib: &s.dib }).inspect_err(|e| log::debug(&format!("screenshot copy failed: {e}"))).is_ok();
                self.push_popup(PopupKind::Screenshot {
                    path: s.file.to_string_lossy().into_owned(),
                    copied,
                });
            }
            News::Shot(Err(e)) => {
                log::debug(&format!("screenshot not kept: {e}"));
                self.note(tools::panel::GLYPH_TROUBLE, "Không chụp được", "Không thể lưu ảnh chụp");
            }
            News::Shots(_) | News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: the shelf shows where to drop them.
    fn on_shelf(&mut self, n: &crate::shelf::News) {
        use crate::shelf::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::Shelf) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        self.with_active(|p, _| p.on_hover(x, y));
    }

    /// Opens or closes the Clipboard tab via global shortcut, remembering
    /// the previously focused window so Enter/click can paste back safely.
    fn toggle_clipboard_hotkey(&mut self) {
        if self.size == SizeClass::Expanded && self.panels[self.active].id() == PanelId::Clipboard {
            self.collapse();
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        let prev = (!fg.is_invalid() && fg != self.hwnd()).then_some(fg.0 as isize);
        if self.show_tab(PanelId::Clipboard) {
            if let Some(target) = prev {
                self.with_active(|p, _| p.set_paste_target(target));
            }
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
            self.sync_edit_proxy(false);
        }
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if let Some(idx) = self.panels.iter().position(|p| p.id() == id) {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.active].id() == id
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume
            && !self.paused
            && self.presence != Presence::Hidden
            && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let showing = self.popups.current(now).map(PopupKind::size);
        let Some(size) = showing else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if self.presence == Presence::Normal && self.cursor_inside() {
                    self.expand();
                } else {
                    let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
                    if let Err(e) = self.place(self.rest_size(), true) {
                        log::debug(&format!("popup close failed: {e}"));
                    }
                }
            }
            return;
        };
        if self.size != size {
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                return;
            }
            self.apply_visibility();
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        } else {
            self.apply_visibility();
            self.redraw();
        }
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        let live = self.panels.iter().any(|p| p.live().is_some());
        rest_size(self.presence, live, self.cfg.current.island.idle)
    }

    /// Whether music started or ended while closed, for another size.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        closed && !self.paused && !matches!(self.presence, Presence::Hidden | Presence::Dodged) && self.size != self.rest_size()
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("rest size failed: {e}"));
        }
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    fn resize_content(&mut self) -> Result<()> {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let s = self.monitor.scale;
        self.visual.resize_content(&self.dev, (w * s).ceil(), (h * s).ceil())
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let target = island_rect(self.monitor.rect, scale, island, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(self.monitor.rect, scale, island);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        let did_animate = animate && !moved;
        self.visual.set_shape(tsize, offset, radius, hang, shoulder, did_animate)?;
        self.size = size;
        self.target_rect = target;
        self.animating = did_animate && size != SizeClass::Expanded;
        self.update_volume_keys();
        self.update_hit_region();
        Ok(())
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        self.clip(None);
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        let pad = self.visual.shadow_reach_px();
        let show = self.cfg.current.island.shape == crate::config::Shape::Floating && !self.paused;
        let _ = self.visual.sync_shadow(r, r.expand(pad), show);
        Ok(())
    }

    fn clip(&mut self, region: Option<RectI>) {
        if self.clipped == region {
            return;
        }
        self.clipped = region;
        unsafe {
            let rgn = region.map(|r| CreateRectRgn(r.left, r.top, r.right, r.bottom));
            if SetWindowRgn(self.hwnd(), rgn, true) == 0 {
                if let Some(h) = rgn {
                    let _ = DeleteObject(h.into());
                }
                log::debug("island region failed");
            }
        }
    }

    /// Limits pointer hit-testing to the resting pill/slim line when closed,
    /// and restores full-window input when expanded.
    fn update_hit_region(&mut self) {
        if self.size == SizeClass::Expanded {
            overlay::set_click_through(self.hwnd(), false);
            self.clip(None);
            return;
        }
        let hidden = self.paused || matches!(self.presence, Presence::Hidden | Presence::Dodged);
        if hidden || self.size == SizeClass::Level || (self.animating && self.size != SizeClass::Popup) {
            overlay::set_click_through(self.hwnd(), true);
        overlay::set_allow_click_activate(false);
        overlay::set_activatable(self.hwnd(), false);
            self.clip(None);
            return;
        }
        let r = rest_click_rect(self.target_rect, self.window_rect, self.monitor.scale);
        self.clip(Some(r));
        overlay::set_click_through(self.hwnd(), false);
    }

    /// A shape animation finished: fade the closed island's content back in.
    fn finish_shrink(&mut self) {
        self.animating = false;
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("content settle failed: {e}"));
        }
        if self.size != SizeClass::Expanded {
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, 0);
        }
        self.update_bars();
        self.apply_visibility();
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let theme = self.cfg.current.active_theme().clone();
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        // Draw inside the body: a hanging notch's shoulders take the outer columns.
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let size = self.size;
        let active = self.active;
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let popup_kind = self.popups.current(Self::now_ms()).cloned();
        let popup_thumb_path = popup_kind.as_ref().and_then(|k| match k {
            PopupKind::Notification { avatar: Some(p), .. } => Some(p.clone()),
            PopupKind::Screenshot { path, .. } => Some(path.clone()),
            _ => None,
        });
        match popup_thumb_path {
            Some(path) => {
                if self.popup_thumb.as_ref().is_none_or(|(p, _)| p != &path) {
                    self.popup_thumb = std::fs::read(&path)
                        .ok()
                        .and_then(|b| crate::render::image::decode_art(&self.dev, &b, 128).ok())
                        .map(|art| (path, art.bitmap));
                }
            }
            None => self.popup_thumb = None,
        }
        let live = self.panels.iter().find_map(|p| p.live());
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let popup_thumb_ref = self.popup_thumb.as_ref().map(|(_, b)| b);
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let radius_dip = crate::layout::corner_radius(&self.cfg.current.island, size, 1.0);
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            match size {
                SizeClass::Expanded => {
                    let area = draw_tabs(p, full, &order, order[active], &mut hits);
                    panels[active].draw(p, area, &mut hits);
                }
                SizeClass::Slim => {
                    draw_slim(p, full, &theme, live.as_ref().map(|l| l.color));
                }
                SizeClass::Idle => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).collect();
                    draw_idle(p, full, &theme, &indicators, panels.iter().find_map(|p| p.countdown()));
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k, popup_thumb_ref);
                    }
                }
                SizeClass::Collapsed if live.is_some() => {
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => p.image(bmp, r, 7.0),
                            None => p.icon('\u{E8D6}', r, 13.0, l.color),
                        }
                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup => {}
                SizeClass::Collapsed => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).collect();
                    let mut x = full.x + full.w - 14.0 - 16.0 * indicators.len() as f32;
                    for ind in indicators {
                        p.icon(ind.glyph, RectF { x, y: 0.0, w: 16.0, h: full.h }, 11.0, ind.color);
                        x += 16.0;
                    }
                }
            }
            let _ = (radius_dip, &popup_kind);
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        self.hits = hits;
        self.update_tick();
    }

    /// Runs the redraw timer only while the open panel needs it, at its rate.
    fn update_tick(&self) {
        let want = if self.size == SizeClass::Expanded { self.panels[self.active].tick_ms() } else { None };
        unsafe {
            if let Some(ms) = want {
                SetTimer(Some(self.hwnd()), TIMER_TICK, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
            }
            if self.size == SizeClass::Idle {
                SetTimer(Some(self.hwnd()), TIMER_IDLE, clock::delay_now(), None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_IDLE);
            }
        }
    }

    /// Equaliser bars on the closed pill while something plays.
    fn update_bars(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let show = self.size == SizeClass::Collapsed && !self.paused && !matches!(self.presence, Presence::Hidden | Presence::Dodged);
        let place = match (show, live) {
            (true, Some(l)) => {
                let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Collapsed);
                let sh = crate::layout::shoulder_dip(&self.cfg.current.island, SizeClass::Collapsed);
                let s = self.monitor.scale;
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - LIVE_BARS_H) / 2.0 * s, LIVE_BARS_H * s, s, l.color))
            }
            _ => None,
        };
        if let Err(e) = self.visual.set_bars(place) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.tx.hwnd();
        let before = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let mut changed = false;
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        // About to change size: drawn again once it has.
        if !self.rest_changed() {
            if needs_redraw(self.size, changed, before, after) {
                self.redraw();
            }
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn expand(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        self.popups.clear();
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        overlay::set_click_through(self.hwnd(), false);
        self.clip(None);
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        self.apply_visibility();
        self.sync_allow_activate();
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.look_at_wallpaper(false);
        let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
    }

    /// Enables Win32 first-click activation only when an input-capable tab is open.
    fn sync_allow_activate(&self) {
        let allow = self.size == SizeClass::Expanded
            && matches!(self.panels[self.active].id(), PanelId::Notes | PanelId::Clipboard);
        overlay::set_allow_click_activate(allow);
    }

    fn collapse(&mut self) {
        self.collapse_pending = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.hwnd(), true);
        overlay::set_allow_click_activate(false);
        overlay::set_activatable(self.hwnd(), false);
        self.clip(None);
        self.dwell.block_until_leave();
        self.dragging = None;
        self.press = None;
        self.pressed_in = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        self.with_active(|p, ctx| p.on_close(ctx));
        if let Some(ep) = &self.edit_proxy {
            ep.blur();
        }
        self.dev.trim();
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("collapse failed: {e}"));
        }
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
    }

    /// The dock's battery was clicked: the notch's Quick Controls, or
    /// Windows' own quick settings when the notch can't show them.
    fn open_controls(&mut self) {
        self.open_panel(PanelId::Controls);
    }

    fn open_panel(&mut self, id: PanelId) {
        let tab = self.panels.iter().position(|p| p.id() == id);
        let can = tab.is_some() && !self.paused && self.presence != Presence::Hidden;
        let open = self.size == SizeClass::Expanded;
        match (controls_action(can), tab) {
            // A second click closes it, like Windows' own quick settings.
            (ControlsAction::Notch, Some(idx)) if open && self.active == idx => self.collapse(),
            (ControlsAction::Notch, Some(_)) if open => self.select_tab(id),
            (ControlsAction::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.active = idx;
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ if id == PanelId::Controls => crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'A')]),
            _ => {}
        }
    }

    fn select_tab(&mut self, id: PanelId) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        if idx == self.active {
            return;
        }
        self.with_active(|p, ctx| p.on_close(ctx));
        self.active = idx;
        self.sync_allow_activate();
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.sync_edit_proxy(false);
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let (ox, oy) = self.island_origin();
        ((lparam.0 & 0xFFFF) as i16 as i32 - ox, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - oy)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        self.panel_action(&a);
    }

    fn panel_action(&mut self, a: &Action) {
        if self.with_active(|p, ctx| p.on_action(a, ctx)) {
            self.redraw();
            self.sync_edit_proxy(true);
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        let redraw = match &hit.action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                false
            }
            #[allow(unreachable_patterns)]
            a => self.with_active(|p, ctx| p.on_action(a, ctx)),
        };
        if redraw {
            self.redraw();
            self.sync_edit_proxy(true);
        }
    }

    pub fn on_event(&mut self, e: AppEvent) {
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_) | AppEvent::NetworkChanged(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::OpenAgent => self.open_panel(PanelId::Agent),
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::Shelf(n) => {
                self.on_shelf(&n);
                self.route_to_panels(&AppEvent::Shelf(n));
            }
            AppEvent::Screenshot { whole } => {
                self.collapse();
                self.shot_whole = whole;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None);
                }
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::WallpaperColours => self.on_wallpaper_colours(),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ShowRequested => self.set_paused(false),
            AppEvent::ConfigError(e) => {
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::Bluetooth { name, connected, battery, kind } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, connected, battery, kind });
            }
            AppEvent::Media(_)
            | AppEvent::AgentChanged
            | AppEvent::AgentQuota(_)
            | AppEvent::ClipboardChanged
            | AppEvent::Notifications(_)
            | AppEvent::NotificationAccess(_)
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::Bluetooth { .. }
            | AppEvent::NetworkChanged(_)
            | AppEvent::TrayChanged => {}
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        self.apply_config();
        self.apply_autostart();
        self.look_at_wallpaper(false);
    }

    /// The desktop's picture has other colours: the config means them now.
    fn on_wallpaper_colours(&mut self) {
        if self.cfg.reload(&self.config_text).is_ok() && self.cfg.current.theme == config::WALLPAPER_THEME {
            self.apply_config();
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    fn apply_autostart(&self) {
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        }
    }

    fn set_island_theme(&mut self) {
        let theme = self.island_theme();
        let _ = self.visual.refresh_shadow_theme(&self.dev, &theme);
        if let Err(e) = self.visual.set_theme(&theme) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        if want != self.tinted {
            self.tinted = want;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        self.visual.set_motion_style(self.cfg.current.general.motion);
        self.set_island_theme();
        let cfg = &self.cfg.current;
        taskbar::sync(cfg, &self.dev, &self.tx);
        let new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if new_order != old_order {
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx);
            self.active = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.presence = self.compute_presence();
        if self.size != SizeClass::Expanded {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.apply_visibility();
        self.update_sources();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.collapse();
        }
        self.apply_visibility();
        self.refresh_rest();
    }

    /// Shows/hides the window for pause, fullscreen and dodged windows, and
    /// runs the poll only while the island is visible.
    fn apply_visibility(&mut self) {
        let visible_presence = self.presence != Presence::Hidden
            && (self.presence != Presence::Dodged || self.size == SizeClass::Expanded || self.size.is_popup());
        let show = !self.paused && visible_presence;
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            if show {
                let _ = SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        self.set_polling(show);
        self.update_hit_region();
        let listen = !self.paused && self.presence != Presence::Hidden;
        for p in self.panels.iter_mut() {
            p.on_visibility(listen);
        }
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
    }

    fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current) {
            self.monitor = m;
        }
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let zone = dodge_zone(screen, self.monitor.scale, cfg);
        let (fullscreen, overlapped) = foreground::screen_state(&foreground::app_windows(screen, zone), screen, zone);
        presence(fullscreen, overlapped, cfg)
    }

    fn on_foreground(&mut self) {
        let new = self.compute_presence();
        if new == self.presence {
            return;
        }
        let was_invisible = self.presence == Presence::Hidden
            || (self.presence == Presence::Dodged && self.size != SizeClass::Expanded && !self.size.is_popup());
        self.presence = new;
        if new != Presence::Normal {
            self.dwell.block_until_leave();
        }
        if new == Presence::Hidden {
            self.collapse();
        } else if self.size != SizeClass::Expanded && !self.size.is_popup() {
            let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
            // Coming back from invisible (or hiding for dodge): jump, don't animate from a stale shape.
            if let Err(e) = self.place(self.rest_size(), !was_invisible && new != Presence::Dodged) {
                log::debug(&format!("presence place failed: {e}"));
            }
            if was_invisible && new != Presence::Dodged {
                self.redraw();
                let _ = self.visual.set_content_opacity(1.0);
            }
        }
        let _ = self.visual.set_bars(None);
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        if self.dragging.is_some() || self.pressed_in || self.picker.is_some() {
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        if self.dwell.update(inside && self.presence == Presence::Normal && !self.size.is_popup(), now, delay) {
            self.expand();
            return;
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 && !inside {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => unsafe {
                // Release the single-instance mutex so the new copy can start.
                let _ = CloseHandle(self.mutex);
                self.mutex = HANDLE::default();
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                self.quit();
            },
            TrayCommand::Quit => self.quit(),
            TrayCommand::ShowWindowsTaskbar => match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                // Act at once; the config watcher's reload then finds nothing to change.
                Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                Err(e) => {
                    log::debug(&format!("taskbar off failed: {e}"));
                    self.push_popup(PopupKind::Error(e));
                }
            },
        }
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, "Chưa thiết lập", "Chưa được cấp quyền"),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(format!("Không thể thiết lập thông báo: {e}"))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.paused, taskbar::enabled()) {
            self.run_tray(cmd);
        }
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded {
            hover_zone(self.target_rect, self.monitor.rect.top)
        } else {
            self.target_rect
        }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Returns `Some` when the message was fully handled.
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off.
                self.set_island_theme();
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                self.finish_shrink();
                Some(LRESULT(0))
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                if self.size != SizeClass::Expanded {
                    if self.size == SizeClass::Popup {
                        self.popup_pressed = true;
                        let (x, y) = self.dip_from_lparam(lparam);
                        if let Some(PopupKind::Screenshot { path, .. }) = self.popups.peek() {
                            self.popup_drag = Some((x, y, path.clone()));
                        }
                        unsafe {
                            SetCapture(self.hwnd());
                        }
                    } else if !self.size.is_popup() {
                        self.just_opened = true;
                        self.expand();
                    }
                    return Some(LRESULT(0));
                }
                self.just_opened = false;
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some(h) = hit_test(&self.hits, x, y).cloned() {
                    let s = self.monitor.scale;
                    let (ox, oy) = self.island_origin();
                    let r = RectF { x: h.rect.x * s + ox as f32, y: h.rect.y * s + oy as f32, w: h.rect.w * s, h: h.rect.h * s };
                    let t = self.island_theme();
                    let col = crate::config::Rgba(t.text.0, t.text.1, t.text.2, 0x2E);
                    let _ = self.visual.bloom(r, 8.0 * s, (x * s + ox as f32, y * s + oy as f32), col);
                }
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                if self.dragging.is_none() && self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                    self.sync_edit_proxy(true);
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                self.redraw();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR | WM_IME_CHAR if self.size == SizeClass::Expanded => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_UNICHAR => {
                const UNICODE_NOCHAR: usize = 0xFFFF;
                if wparam.0 == UNICODE_NOCHAR {
                    return Some(LRESULT(1));
                }
                if self.size == SizeClass::Expanded
                    && let Some(c) = char::from_u32(wparam.0 as u32)
                    && self.with_active(|p, ctx| p.on_char(c, ctx))
                {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_IME_STARTCOMPOSITION if self.size == SizeClass::Expanded => {
                self.place_ime_window();
                Some(LRESULT(0))
            }
            WM_IME_COMPOSITION if self.size == SizeClass::Expanded => {
                if self.handle_ime_composition(lparam.0 as u32) {
                    self.redraw();
                    return Some(LRESULT(0));
                }
                None
            }
            WM_IME_ENDCOMPOSITION if self.size == SizeClass::Expanded => {
                if self.with_active(|p, ctx| p.on_ime_comp("", ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_ACTIVATE if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize => {
                if let Some(ep) = &self.edit_proxy {
                    ep.blur();
                }
                overlay::set_activatable(self.hwnd(), false);
                if self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_ime_comp("", ctx)) {
                    self.redraw();
                }
                None
            }
            WM_COMMAND if self.size == SizeClass::Expanded && ((wparam.0 >> 16) & 0xFFFF) == EN_CHANGE_CODE => {
                self.pull_edit_proxy();
                Some(LRESULT(0))
            }
            WM_APP_EDIT_SYNC if self.size == SizeClass::Expanded => {
                self.pull_edit_proxy();
                Some(LRESULT(0))
            }
            WM_APP_EDIT_ESC if self.size == SizeClass::Expanded => {
                if self.with_active(|p, ctx| p.on_char('\u{1b}', ctx)) {
                    self.redraw();
                }
                self.sync_edit_proxy(false);
                Some(LRESULT(0))
            }
            WM_APP_EDIT_KEY if self.size == SizeClass::Expanded => {
                let handled = if lparam.0 == 1 {
                    self.with_active(|p, ctx| p.on_char('\u{7f}', ctx))
                } else {
                    let key = VIRTUAL_KEY(wparam.0 as u16);
                    self.with_active(|p, ctx| p.on_key(key, ctx))
                };
                if handled {
                    self.redraw();
                }
                self.sync_edit_proxy(false);
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_APP_AGENT => {
                self.route_to_panels(&AppEvent::AgentChanged);
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Screenshot) => self.take_shot(false),
                    Some(Job::Clipboard) => self.toggle_clipboard_hotkey(),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_APP_CLIPBOARD_HOTKEY => {
                self.toggle_clipboard_hotkey();
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.size == SizeClass::Expanded => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if key == VK_PROCESSKEY {
                    return None;
                }
                if self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                self.panels[self.active].on_hover((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.size == SizeClass::Popup && self.popup_drag.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, path)) = self.popup_drag.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.popup_pressed = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let files = [path];
                    let _ = crate::clipboard::dragout::drag(
                        crate::clipboard::dragout::DragPayload::Files(&files),
                        windows::Win32::System::Ole::DROPEFFECT_COPY,
                    );
                    self.popups.clear();
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
                    }
                    self.dismiss_popup_to_rest();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.pressed_in = false;
                self.popup_pressed = false;
                self.popup_drag = None;
                None
            }
            WM_MOUSEMOVE if self.pressed_in => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Screenshot { .. })) {
                    let now = Self::now_ms();
                    self.popups.extend_current(now + 2500);
                    if let Some(deadline) = self.popups.deadline() {
                        let wait = deadline.saturating_sub(now).max(1) as u32;
                        unsafe {
                            SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
                        }
                    }
                }
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                if self.size != SizeClass::Expanded && self.cfg.current.island.shape == crate::config::Shape::Floating {
                    let _ = self.visual.lift(2.0 * self.monitor.scale);
                } else {
                    let _ = self.visual.lift(0.0);
                }
                self.track_leave();
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                let _ = self.visual.lift(0.0);
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if !self.cursor_inside() && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP => {
                self.popup_drag = None;
                if std::mem::take(&mut self.popup_pressed) {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if self.size == SizeClass::Popup {
                        self.click_popup();
                    }
                    return Some(LRESULT(0));
                }
                if std::mem::take(&mut self.just_opened) {
                    return Some(LRESULT(0));
                }
                if self.dragging.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.sync_edit_proxy(true);
                    return Some(LRESULT(0));
                }
                if self.size != SizeClass::Expanded {
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if self.size == SizeClass::Expanded {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
        if !self.mutex.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn read_ime_string(himc: HIMC, flag: windows::Win32::UI::Input::Ime::IME_COMPOSITION_STRING) -> Option<String> {
    unsafe {
        let bytes = ImmGetCompositionStringW(himc, flag, None, 0);
        if bytes <= 0 {
            return None;
        }
        let mut wide = vec![0u16; (bytes as usize) / 2];
        let copied = ImmGetCompositionStringW(himc, flag, Some(wide.as_mut_ptr().cast()), (wide.len() * 2) as u32);
        if copied <= 0 {
            return None;
        }
        wide.truncate((copied as usize) / 2);
        Some(String::from_utf16_lossy(&wide))
    }
}

impl App {
    fn edit_caret_px(&self) -> Option<(i32, i32)> {
        let (dx, dy) = self.panels[self.active].ime_pos()?;
        let (ox, oy) = self.island_origin();
        let s = self.monitor.scale;
        Some((ox + (dx * s).round() as i32, oy + ((dy - 16.0).max(0.0) * s).round() as i32))
    }

    fn sync_edit_proxy(&mut self, take_focus: bool) {
        let state = self.panels[self.active].edit_state().map(|(t, s, e)| (t.to_string(), s, e));
        let caret_px = self.edit_caret_px();
        let hwnd = self.hwnd();
        let Some(ep) = &self.edit_proxy else { return };
        match state {
            Some((t, s, e)) if self.size == SizeClass::Expanded => {
                if take_focus || !ep.is_focused() {
                    ep.focus(hwnd, &t, s, e, caret_px);
                } else {
                    ep.sync_from_panel(&t, s, e, caret_px);
                }
            }
            _ => {
                ep.blur();
                if self.size == SizeClass::Expanded && self.panels[self.active].keep_activatable() {
                    overlay::set_activatable(hwnd, true);
                    unsafe {
                        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(hwnd));
                    }
                } else {
                    overlay::set_activatable(hwnd, false);
                }
            }
        }
    }

    fn pull_edit_proxy(&mut self) {
        let Some(ep) = &self.edit_proxy else { return };
        if ep.is_syncing() {
            return;
        }
        let (text, start, end) = ep.read();
        if self.with_active(|p, ctx| p.sync_edit(&text, start, end, ctx)) {
            self.redraw();
        }
        if let (Some(ep), Some(pt)) = (&self.edit_proxy, self.edit_caret_px()) {
            ep.place(pt);
        }
    }

    fn place_ime_window(&self) {
        let Some((dx, dy)) = self.panels[self.active].ime_pos() else { return };
        let (ox, oy) = self.island_origin();
        let s = self.monitor.scale;
        let pt = POINT { x: ox + (dx * s).round() as i32, y: oy + (dy * s).round() as i32 };
        unsafe {
            let himc = ImmGetContext(self.hwnd());
            if !himc.0.is_null() {
                let cf = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: pt, rcArea: Default::default() };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(self.hwnd(), himc);
            }
        }
    }

    fn handle_ime_composition(&mut self, flags: u32) -> bool {
        let hwnd = self.hwnd();
        let himc = unsafe { ImmGetContext(hwnd) };
        if himc.0.is_null() {
            return false;
        }
        let mut redraw = false;
        if flags & GCS_RESULTSTR.0 != 0
            && let Some(text) = read_ime_string(himc, GCS_RESULTSTR)
        {
            redraw |= self.with_active(|p, ctx| p.on_ime_commit(&text, ctx));
        }
        if flags & GCS_COMPSTR.0 != 0 {
            let comp = read_ime_string(himc, GCS_COMPSTR).unwrap_or_default();
            redraw |= self.with_active(|p, ctx| p.on_ime_comp(&comp, ctx));
        } else if flags == 0 {
            redraw |= self.with_active(|p, ctx| p.on_ime_comp("", ctx));
        }
        unsafe {
            let _ = ImmReleaseContext(hwnd, himc);
        }
        if redraw {
            self.place_ime_window();
        }
        redraw
    }
}

fn choose_monitor(cfg: &Config) -> Option<MonitorInfo> {
    let list = monitors::enumerate();
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), &list).cloned()
}

/// Opens config.toml in the default editor, creating an empty one if missing.
fn open_settings_file() {
    let path = config::config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "# Cài đặt PixelPerch. Để trống = dùng mặc định.\n");
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// Loads config at startup; on error returns defaults plus the error.
pub fn load_startup_config() -> (Config, Option<config::ConfigError>) {
    match config::parse(&read_config_text()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

/// How long the notch, opened from the dock, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControlsAction {
    /// The notch, on its Quick Controls tab.
    Notch,
    /// Windows' quick settings (Win+A).
    WindowsQuickSettings,
}

/// `notch_can`: the notch has its Quick Controls tab and can open now.
fn controls_action(notch_can: bool) -> ControlsAction {
    if notch_can { ControlsAction::Notch } else { ControlsAction::WindowsQuickSettings }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Rgba;

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(controls_action(true), ControlsAction::Notch);
        assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    fn slim_bar_color_clamps_too_dark_and_too_bright_colors() {
        let accent = Rgba(0x2B, 0xE4, 0xEA, 0xFF);
        assert_eq!(slim_bar_color(accent, None), Rgba(0x2B, 0xE4, 0xEA, 0xF5));

        let dark = slim_bar_color(accent, Some(Rgba(5, 5, 8, 0xFF)));
        assert!(luminance(dark) >= 75.0 && dark.3 == 0xF5);

        let pale = slim_bar_color(accent, Some(Rgba(248, 244, 210, 0xFF)));
        assert!(luminance(pale) <= 186.0 && pale.3 == 0xF5);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, &[], None));
    }
}
