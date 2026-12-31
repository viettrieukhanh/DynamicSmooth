//! One dock window (one per monitor): a glass dock in the middle of its
//! side, drawn from a `BarScene`, and hit-tested for clicks. As a notch it
//! hangs flush from the edge with curved shoulders at both ends (the window
//! includes them; the buttons sit in the body between); as an island it is
//! a rounded pill floating off the edge.
//!
//! The dock is only as long as its contents. When that length changes it
//! springs to the new one the way the island does: growing moves the window
//! first and grows the glass from where it was; shrinking shrinks the glass
//! inside the window, which follows once the animation ends
//! (`finish_shrink`).

use std::sync::Once;

use std::f32::consts::FRAC_PI_2;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE,
    RegisterClassExW, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::hide::{self, Hiding, Place};
use super::drop;
use super::layout::{BUTTON_W, Contents, DockParts, layout_dock_split};
#[cfg(test)]
use super::layout::layout_dock;
use super::lens::Lens;
use crate::config::{BarShape, Rgba, TaskbarCfg, Theme};
use crate::controls::network::NetworkStatus;
use crate::controls::panel::{battery_color, battery_glyph};
use crate::layout::{RectF, RectI};
use crate::log;
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_OR, SetWindowRgn};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::render::shoulder::Edge;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

pub const CLASS: PCWSTR = w!("VellunBar");

/// The dock's corner radius (DIP).
const DOCK_RADIUS: f32 = 17.0;
const DOCK_RADIUS_ISLAND: f32 = 20.0;
/// A notch dock's curved shoulders where it meets the screen edge (DIP).
const SHOULDER: f32 = 12.0;

/// How much of a tucked dock's window stays on the screen's edge (px).
const STRIP_PX: i32 = 2;

/// `dip` moved to the nearest whole number of pixels at `scale`: two glass
/// pieces that meet there share no half-covered row (a dark seam).
fn whole_px_dip(dip: f32, scale: f32) -> f32 {
    (dip * scale).round() / scale
}
/// The magnifier on the search button (DIP).
const SEARCH_ICON: f32 = 19.0;
/// The Windows logo on the Start button (DIP).
const LOGO: f32 = 16.0;
const LOGO_GAP: f32 = 1.5;
/// The rounded pill behind an icon (DIP): base size, minimum margin from the
/// dock edge across, and minimum gap to neighbours.
const HIGHLIGHT: f32 = 26.0;
const HIGHLIGHT_EDGE: f32 = 4.0;
const HIGHLIGHT_APART: f32 = 5.0;
/// The battery's and clock's highlight: this far inside their cell (DIP).
const WIDE_INSET: f32 = 3.0;
/// The glass's lit rim, on the side facing the middle of the screen.
const RIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x1A);
const AMBER_FLASH: Rgba = Rgba(0xFF, 0xA5, 0x26, 0x58);
const AMBER_PILL: Rgba = Rgba(0xFF, 0xA5, 0x26, 0xFF);
const PRESS_SQUASH: f32 = 0.86;
const LINE_H: f32 = 16.0;
const TEXT_SIZE: f32 = 12.0;
const BATTERY_ICON: f32 = 16.0;
/// Between the battery's icon and its percentage.
const BATTERY_GAP: f32 = 3.0;
/// App icons (DIP).
pub const ICON: f32 = 20.0;
/// Space between a larger icon and the edge of its highlight, together.
const ICON_ROOM: f32 = 6.0;
/// A tray icon (Windows' small icon size) and the "^" arrow.
pub const TRAY_ICON: f32 = 16.0;
const CHEVRON: f32 = 12.0;
/// The running pill (DIP): thickness, and its length for a running app and
/// for the one in front.
const PILL_THICK: f32 = 3.0;
const PILL_RUNNING: f32 = 6.0;
const PILL_ACTIVE: f32 = 16.0;
/// Behind an app asking for attention.
const FLASH_ALPHA: u8 = 0x60;
/// An unread badge (DIP): its height, its text, and how far it hangs over
/// the icon's corner.
const BADGE_H: f32 = 13.0;
const BADGE_TEXT: f32 = 9.0;
const BADGE_OVER: f32 = 5.0;
const BADGE_COLOR: Rgba = Rgba(0xE5, 0x39, 0x4B, 0xFF);
/// An icon grown less than this is drawn as it is.
const ZOOM_MIN: f32 = 1.02;
/// Segoe Fluent Icons: "more" and a plain app, for one without an icon.
const GLYPH_MIC: char = '\u{E720}';
const GLYPH_MIC_OFF: char = '\u{EC54}';
const MIC_ICON: f32 = 15.0;
const NET_ICON: f32 = 15.0;
const MUTED: Rgba = Rgba(0xFF, 0x6B, 0x6B, 0xFF);
const GLYPH_MORE: char = '\u{E712}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';

/// What a point on the dock is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarHit {
    Start,
    Search,
    Task(usize),
    More,
    Tray(usize),
    Chevron,
    Mic,
    Network,
    Battery,
    Clock,
    /// The strip that shows the desktop.
    Desktop,
    /// Circular AI quota ring island.
    AiRing,
}

/// The microphone, as its button shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mic {
    pub muted: bool,
    /// An app is listening.
    pub in_use: bool,
}

/// Everything a dock shows, built by the host for each draw.
pub struct BarScene {
    /// (time, date), when the dock has a clock.
    pub clock: Option<(String, String)>,
    pub accent: Rgba,
    pub hover: Option<BarHit>,
    pub pressed: Option<BarHit>,
    /// With the button for Windows' search.
    pub search: bool,
    /// `None` on a PC without one, or when its button is off.
    pub mic: Option<Mic>,
    /// Active network status, when its button is on.
    pub network: Option<NetworkStatus>,
    /// (percent, charging); `None` on a PC without a battery.
    pub battery: Option<(u8, bool)>,
    /// Every app, pinned ones first. Those that don't fit go under "more".
    pub tasks: Vec<TaskCell>,
    /// The tray icons kept on the dock (a missing picture leaves a gap).
    pub tray: Vec<Option<ID2D1Bitmap1>>,
    /// The "^" button when icons are kept off the dock: whether its
    /// flyout is open.
    pub chevron: Option<bool>,
    /// With the "Show desktop" strip at the end.
    pub desktop: bool,
    /// AI quota rings `(remaining_pct, color)` when `ai_ring` is enabled.
    pub ai_rings: Option<Vec<(u8, Rgba)>>,
}

/// One app's button.
pub struct TaskCell {
    pub icon: Option<ID2D1Bitmap1>,
    /// A larger one, for when it grows under the pointer.
    pub large: Option<ID2D1Bitmap1>,
    /// Unread notifications, as its badge says it.
    pub badge: Option<String>,
    pub running: bool,
    /// One of its windows is in front.
    pub active: bool,
    /// One of its windows asks for attention.
    pub flashing: bool,
    /// True when the app's audio session is muted or at 0%.
    pub muted: bool,
    /// Vertical/inward launch hop offset (DIP).
    pub hop: f32,
}

pub struct Bar {
    pub hwnd: HWND,
    pub monitor: MonitorInfo,
    pub visual: IslandVisual,
    /// Every part, in window DIPs.
    pub parts: DockParts,
    pub hits: Vec<(RectF, BarHit)>,
    /// The icons' growth under the pointer.
    pub lens: Lens,
    /// What was last drawn, to draw again as the icons grow.
    scene: Option<BarScene>,
    /// The strip the dock has along its edge (physical px).
    pub area: RectI,
    /// Where the window is (physical px); longer than `dock` while it shrinks.
    pub rect: RectI,
    /// Where the window was when its parts were laid out: `hits` count from
    /// there, also while the dock is tucked and the window only a strip.
    laid: RectI,
    /// Where the dock is (physical px); `None` until the first draw.
    dock: Option<RectI>,
    /// The same while it isn't swollen under the pointer.
    rest: Option<RectI>,
    /// A shrink is animating; the window follows when it ends.
    shrinking: bool,
    /// Where the window takes the pointer, when not all of it (see `clip`).
    clipped: Option<RectI>,
    /// Whether it makes way for windows (see `hide`).
    pub hiding: Hiding,
    /// Sliding into its edge; the window becomes a strip when it ends.
    tucking: bool,
    /// Sliding out from its edge; `SetWindowRgn` tightens once it settles.
    rising: bool,
    /// The pointer is pushing against its edge; `TIMER_EDGE` runs.
    pub edge_touched: bool,
    pub side: Side,
    /// Thickness and gap from the screen edge (DIP).
    thick: f32,
    /// How large the app icons are, as far as the thickness allows.
    icons: f32,
    gap: f32,
    /// The edge a notch dock hangs from; `None` for an island.
    hang: Option<Edge>,
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn create_window(r: RectI) -> Result<HWND> {
    register_class();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Vellun taskbar"),
            WS_POPUP,
            r.left,
            r.top,
            r.width(),
            r.height(),
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // Opt in to the compositor's blurred host backdrop (the glass).
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            (&on as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        Ok(hwnd)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn size_of_rect(r: RectI) -> Vector2 {
    Vector2 { x: r.width() as f32, y: r.height() as f32 }
}

/// Where `inner` starts inside `outer` (physical px).
fn offset_in(inner: RectI, outer: RectI) -> Vector2 {
    Vector2 { x: (inner.left - outer.left) as f32, y: (inner.top - outer.top) as f32 }
}

fn contains(outer: RectI, inner: RectI) -> bool {
    inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
}

const ZERO: Vector2 = Vector2 { x: 0.0, y: 0.0 };

/// How much taller than its set size the dock always is (DIP): as tall as
/// it grows under the pointer, whose room and corners look better, so it
/// no longer shrinks back once the pointer leaves.
fn rest_swell() -> f32 {
    Lens::full(0.0).swell()
}

/// Whether the dock, gone down to `dock`, stays in its `window`: moving a
/// window and the glass's new place inside it reach the screen a frame
/// apart, and the dock jumped.
fn settles_in(window: RectI, dock: RectI, place: Place) -> bool {
    place == Place::Out && contains(window, dock)
}

/// `dock` in the window's own coordinates, for the window's region: the
/// pointer beside the dock goes to what is under it.
fn region_in(dock: RectI, window: RectI) -> RectI {
    RectI { left: dock.left - window.left, top: dock.top - window.top, right: dock.right - window.left, bottom: dock.bottom - window.top }
}

impl Bar {
    /// A dock on `side` of `mon`. It shows on its first draw.
    pub fn new(dev: &RenderDevice, mon: &MonitorInfo, cfg: &TaskbarCfg, side: Side) -> Result<Bar> {
        let (thick, gap) = (cfg.height_dip(), cfg.gap_dip());
        let notch = cfg.shape == BarShape::Notch;
        let hang = notch.then(|| edge_of(side));
        let area = geometry::reserve_rect(mon.rect, mon.scale, thick + rest_swell(), gap, side);
        let first = geometry::dock_rect(area, mon.scale, thick, gap, thick, side);
        let hwnd = create_window(first)?;
        let visual = match IslandVisual::new(dev, hwnd) {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let mut visual = visual;
        visual.set_pace(cfg.speed.pace());
        visual.set_motion_style(super::motion_style());
        if hang.is_none() {
            visual.enable_multi_island()?;
            let _ = visual.enable_shadow(dev, mon.scale, &Theme::default());
        }
        // From here, Drop destroys the window.
        let mut bar = Bar {
            hwnd,
            monitor: mon.clone(),
            visual,
            parts: DockParts::default(),
            hits: Vec::new(),
            lens: Lens::default(),
            scene: None,
            area,
            rect: first,
            laid: first,
            dock: None,
            rest: None,
            shrinking: false,
            clipped: None,
            hiding: Hiding::default(),
            tucking: false,
            rising: false,
            edge_touched: false,
            side,
            thick,
            icons: icon_scale(cfg.icon_scale(), thick),
            gap,
            hang,
        };
        bar.place(dev)?;
        drop::accept(hwnd);
        Ok(bar)
    }

    /// Takes the dock's strip on its monitor's edge (again after a monitor
    /// change) and puts a drawn dock back in the middle of it.
    pub fn place(&mut self, dev: &RenderDevice) -> Result<()> {
        let s = self.monitor.scale;
        self.area = geometry::reserve_rect(self.monitor.rect, s, self.thick + rest_swell(), self.gap, self.side);
        // One surface big enough for any size the dock can take.
        let more = (Lens::full(0.0).swell() * s).ceil();
        let (mw, mh) = if self.side.is_vertical() { (more, 0.0) } else { (0.0, more) };
        self.visual.resize_content(dev, self.area.width() as f32 + mw, self.area.height() as f32 + mh)?;
        if self.dock.is_some() {
            self.lens = Lens::default();
            let dock = self.dock_for(self.parts.len, rest_swell());
            self.rest = Some(dock);
            self.jump_to(dock)?;
        }
        Ok(())
    }

    /// Where a dock with contents `len` long goes, swollen by `swell` (DIP).
    fn dock_for(&self, len: f32, swell: f32) -> RectI {
        geometry::dock_rect(self.area, self.monitor.scale, self.thick + swell, self.gap, self.dock_len(len), self.side)
    }

    fn radius_dip(&self) -> f32 {
        if self.hang.is_none() {
            (self.thick + rest_swell()) / 2.0
        } else {
            DOCK_RADIUS
        }
    }

    fn radius_px(&self) -> f32 {
        self.radius_dip() * self.monitor.scale
    }

    fn island_panes(&self, dock: RectI, win: RectI) -> Vec<(Vector2, Vector2, f32)> {
        self.island_panes_from(&self.parts.islands, dock, win)
    }

    fn island_panes_from(&self, islands: &[RectF], dock: RectI, win: RectI) -> Vec<(Vector2, Vector2, f32)> {
        let r = self.radius_px();
        if self.hang.is_some() || islands.is_empty() {
            return vec![(size_of_rect(dock), offset_in(dock, win), r)];
        }
        let s = self.monitor.scale;
        let base_off = offset_in(dock, win);
        let ox = islands[0].x;
        let oy = islands[0].y;
        islands
            .iter()
            .map(|isle| {
                let size = Vector2 { x: (isle.w * s).round(), y: (isle.h * s).round() };
                let off = Vector2 { x: base_off.x + ((isle.x - ox) * s).round(), y: base_off.y + ((isle.y - oy) * s).round() };
                (size, off, r)
            })
            .collect()
    }

    fn set_visual_panes(&mut self, dock: RectI, animate: bool) -> Result<()> {
        if self.hang.is_some() {
            let (r, sh) = (self.radius_px(), self.shoulder_px());
            return self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, animate);
        }
        let panes = self.island_panes(dock, self.rect);
        self.visual.set_islands(&panes, animate)
    }

    fn clip_islands(&mut self, dock: RectI) {
        if self.hang.is_some() || self.hiding.place() != Place::Out || self.rising || self.tucking || self.parts.islands.is_empty() {
            return;
        }
        let panes = self.island_panes(dock, self.rect);
        if panes.is_empty() {
            return;
        }
        self.clipped = Some(dock);
        unsafe {
            let make = |(sz, off, _rad): &(Vector2, Vector2, f32)| {
                CreateRectRgn(
                    off.x.floor() as i32,
                    off.y.floor() as i32,
                    (off.x + sz.x).ceil() as i32,
                    (off.y + sz.y).ceil() as i32,
                )
            };
            let combined = make(&panes[0]);
            for pane in &panes[1..] {
                let next = make(pane);
                let _ = CombineRgn(Some(combined), Some(combined), Some(next), RGN_OR);
                let _ = DeleteObject(next.into());
            }
            if SetWindowRgn(self.hwnd, Some(combined), true) == 0 {
                let _ = DeleteObject(combined.into());
                log::debug("taskbar island region failed");
            }
        }
    }

    /// The notch's shoulder width at each end (DIP); 0 for an island.
    fn shoulder(&self) -> f32 {
        if self.hang.is_some() { whole_px_dip(SHOULDER, self.monitor.scale) } else { 0.0 }
    }

    fn shoulder_px(&self) -> f32 {
        (self.shoulder() * self.monitor.scale).round()
    }

    /// The dock's length (DIP) for contents `len` long: plus the shoulders.
    fn dock_len(&self, len: f32) -> f32 {
        len + 2.0 * self.shoulder()
    }

    /// Where the body (the buttons' strip) starts inside the dock (DIP).
    fn body_start(&self) -> (f32, f32) {
        if self.side.is_vertical() { (0.0, self.shoulder()) } else { (self.shoulder(), 0.0) }
    }

    /// Moves the window to the dock's place `r`: a strip along the screen's
    /// edge while the dock is tucked away, and unseen while it is gone.
    fn set_window(&mut self, r: RectI) -> Result<()> {
        let place = self.hiding.place();
        let r = if place == Place::Tucked && !self.tucking { hide::strip_rect(r, self.monitor.rect, STRIP_PX, self.side) } else { r };
        self.rect = r;
        let show = if place == Place::Gone { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
        unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | show)? };
        self.clip(None);
        if self.hang.is_none() {
            let pad = self.visual.shadow_reach_px();
            let show_sh = place == Place::Out || self.tucking;
            let _ = self.visual.sync_shadow(r, self.area.expand(pad), show_sh);
        }
        Ok(())
    }

    /// Lets the window take the pointer on `dock` only (or on all of it).
    fn clip(&mut self, dock: Option<RectI>) {
        if self.clipped == dock {
            return;
        }
        self.clipped = dock;
        unsafe {
            // The window owns the region from here on.
            let region = dock.map(|d| region_in(d, self.rect)).map(|r| CreateRectRgn(r.left, r.top, r.right, r.bottom));
            if SetWindowRgn(self.hwnd, region, true) == 0 {
                log::debug("taskbar region failed");
            }
        }
    }

    /// Puts the glass on `dock` at once, the window staying where it is when
    /// it has room (see `settles_in`).
    fn settle(&mut self, dock: RectI) -> Result<()> {
        if !settles_in(self.rect, dock, self.hiding.place()) {
            return self.jump_to(dock);
        }
        self.dock = Some(dock);
        self.shrinking = false;
        self.set_visual_panes(dock, false)?;
        if self.hang.is_none() {
            self.clip_islands(dock);
        } else {
            self.clip(Some(dock));
        }
        Ok(())
    }

    /// A tucked dock's strip goes above other topmost windows again: one of
    /// them over it would take the pointer that calls the dock.
    pub fn raise_strip(&self) {
        if self.hiding.place() == Place::Tucked {
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// Where the dock is when out and the pointer elsewhere (physical px);
    /// `None` until drawn.
    pub fn dock(&self) -> Option<RectI> {
        self.rest
    }

    /// Where the pointer calls a tucked dock.
    pub fn strip(&self) -> RectI {
        hide::strip_rect(self.dock.unwrap_or(self.rect), self.monitor.rect, STRIP_PX, self.side)
    }

    /// From its place to just past its edge (px).
    fn way_out(&self) -> Vector2 {
        // Full travel (thick + gap) slides cleanly past the actual screen edge.
        let t = ((self.thick + self.gap) * self.monitor.scale).ceil();
        match self.side {
            Side::Left => Vector2 { x: -t, y: 0.0 },
            Side::Right => Vector2 { x: t, y: 0.0 },
            Side::Top => Vector2 { x: 0.0, y: -t },
            Side::Bottom => Vector2 { x: 0.0, y: t },
        }
    }

    /// Expands `dock` to touch the screen edge so sliding crosses the floating
    /// gap without being clipped by `HWND` bounds or `SetWindowRgn`.
    fn slide_bounds(&self, dock: RectI) -> RectI {
        match self.side {
            Side::Left => RectI { left: self.monitor.rect.left, ..dock },
            Side::Right => RectI { right: self.monitor.rect.right, ..dock },
            Side::Top => RectI { top: self.monitor.rect.top, ..dock },
            Side::Bottom => RectI { bottom: self.monitor.rect.bottom, ..dock },
        }
    }

    /// Back to a screen-edge-spanning window while the dock waits past the edge.
    /// Draw it, then `slide_in`.
    pub fn open_up(&mut self) -> Result<()> {
        self.tucking = false;
        self.rising = true;
        let Some(d) = self.dock else { return Ok(()) };
        let win = self.slide_bounds(d);
        self.shrinking = false;
        self.set_window(win)?;
        self.set_visual_panes(d, false)
    }

    pub fn slide_in(&mut self) -> Result<()> {
        self.visual.slide(ZERO, 1.0, true)
    }

    /// Opens the window to the screen edge before tucking so sliding crosses
    /// the floating gap without clipping. Returns true when surface origin
    /// shifted and the caller must redraw before sliding.
    pub fn prepare_tuck(&mut self) -> Result<bool> {
        self.rising = false;
        self.tucking = true;
        let Some(d) = self.dock else { return Ok(false) };
        let win = self.slide_bounds(d);
        let shifted = win.left != d.left || win.top != d.top;
        self.shrinking = false;
        self.set_window(win)?;
        self.set_visual_panes(d, false)?;
        Ok(shifted)
    }

    /// Off to where `hiding` says, coming from `was`.
    pub fn put_away(&mut self, was: Place) -> Result<()> {
        self.lens = Lens::default();
        self.rising = false;
        if let Some(rest) = self.rest.filter(|r| self.dock.is_some_and(|d| d != *r)) {
            self.jump_to(rest)?;
        }
        let slides = was == Place::Out && self.hiding.place() == Place::Tucked;
        self.tucking = slides;
        if slides
            && let Some(d) = self.dock
        {
            let win = self.slide_bounds(d);
            if self.rect != win {
                self.set_window(win)?;
                self.set_visual_panes(d, false)?;
            }
        }
        self.visual.slide(self.way_out(), 0.0, slides)?;
        match self.dock {
            Some(d) if !slides => self.set_window(d),
            _ => Ok(()),
        }
    }

    /// Puts the window and the glass on `dock` at once.
    fn jump_to(&mut self, dock: RectI) -> Result<()> {
        self.dock = Some(dock);
        self.shrinking = false;
        self.set_window(dock)?;
        self.set_visual_panes(dock, false)?;
        if self.hang.is_none() {
            self.clip_islands(dock);
        }
        Ok(())
    }

    /// Springs the dock to `dock` (see the module notes).
    fn spring_to(&mut self, dock: RectI, old_islands: &[RectF]) -> Result<()> {
        let Some(old) = self.dock else { return self.jump_to(dock) };
        if old == dock {
            return Ok(());
        }
        self.dock = Some(dock);
        if contains(self.rect, dock) {
            self.shrinking = true;
            // Growing back inside a window kept larger: all of it again.
            self.clip(None);
            return self.set_visual_panes(dock, true);
        }
        // Growing: the glass starts where it was, inside the new window.
        self.shrinking = false;
        if self.hang.is_some() {
            let (r, hang, sh) = (self.radius_px(), self.hang, self.shoulder_px());
            self.visual.set_shape(size_of_rect(old), offset_in(old, dock), r, hang, sh, false)?;
            self.set_window(dock)?;
            return self.visual.set_shape(size_of_rect(dock), ZERO, r, hang, sh, true);
        }
        let old_panes = self.island_panes_from(old_islands, old, dock);
        self.visual.set_islands(&old_panes, false)?;
        self.set_window(dock)?;
        self.shrinking = true;
        self.set_visual_panes(dock, true)
    }

    /// After a shrink's animation: the window follows the dock. Returns
    /// whether it moved (and so needs a redraw).
    pub fn finish_shrink(&mut self, seq: u64) -> Result<bool> {
        if seq != 0 && seq != self.visual.anim_gen() {
            return Ok(false);
        }
        if std::mem::take(&mut self.rising) {
            if let Some(d) = self.dock {
                self.jump_to(d)?;
                return Ok(true);
            }
            return Ok(false);
        }
        if std::mem::take(&mut self.tucking) {
            self.shrinking = false;
            return self.dock.map_or(Ok(false), |d| self.jump_to(d).map(|_| false));
        }
        if !std::mem::take(&mut self.shrinking) {
            return Ok(false);
        }
        let Some(dock) = self.dock else { return Ok(false) };
        self.settle(dock)?;
        Ok(true)
    }

    pub fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, scene: BarScene) {
        let hover = scene.hover;
        self.scene = Some(scene);
        self.lay_out();
        self.repaint(dev, text, theme);
        self.show_hover(hover, theme);
    }

    /// The next frame of the effect under the pointer (icons grow without bulging the dock).
    pub fn draw_lens(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        self.repaint(dev, text, theme);
    }

    /// Puts the dock and its parts where the scene wants them.
    fn lay_out(&mut self) {
        let Some(scene) = &self.scene else { return };
        let s = self.monitor.scale;
        let vertical = self.side.is_vertical();
        let span = if vertical { self.area.height() } else { self.area.width() } as f32 / s - 2.0 * self.shoulder();
        let contents = Contents {
            tasks: scene.tasks.len(),
            tray: scene.tray.len(),
            chevron: scene.chevron.is_some(),
            search: scene.search,
            mic: scene.mic.is_some(),
            network: scene.network.is_some(),
            battery: scene.battery.is_some(),
            clock: scene.clock.is_some(),
            desktop: scene.desktop,
            ai_ring: scene.ai_rings.is_some(),
        };
        let swell = rest_swell();
        let parts = layout_dock_split(self.thick + swell, span, vertical, contents, BUTTON_W * self.icons, self.hang.is_none());
        let dock = self.dock_for(parts.len, swell);
        self.rest = Some(dock);
        let old_islands = self.parts.islands.clone();
        // Store window-relative parts first so `island_panes` knows the split geometry.
        let at = offset_in(dock, self.rect);
        self.laid = self.rect;
        let (dx, dy) = self.body_start();
        self.parts = parts.moved(at.x / s + dx, at.y / s + dy);
        self.hits = hits_of(&self.parts);

        if let Err(e) = self.spring_to(dock, &old_islands) {
            log::debug(&format!("taskbar resize failed: {e}"));
        }
        // Re-align parts in case `self.rect` moved during `spring_to`.
        let at = offset_in(dock, self.rect);
        self.laid = self.rect;
        self.parts = parts.moved(at.x / s + dx, at.y / s + dy);
        self.hits = hits_of(&self.parts);
    }

    /// Paints the last scene again, where everything already is.
    pub fn repaint(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        let (Some(scene), Some(dock)) = (&self.scene, self.dock) else { return };
        let s = self.monitor.scale;
        let at = offset_in(dock, self.rect);
        let (dx, dy) = self.body_start();
        let body = RectF {
            x: at.x / s + dx,
            y: at.y / s + dy,
            w: dock.width() as f32 / s - 2.0 * dx,
            h: dock.height() as f32 / s - 2.0 * dy,
        };
        let look = Look { theme, side: self.side, lens: self.lens, hair: 1.0 / s, icons: self.icons, floating: self.hang.is_none(), radius: self.radius_dip() };
        let res = draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, s, |p| paint(p, &self.parts, body, scene, &look));
        if let Err(e) = res {
            log::debug(&format!("taskbar draw failed: {e}"));
        }
    }

    /// Clears any dock highlight box (icons rely on lens zoom, press squash, and running pills).
    pub fn show_hover(&mut self, _part: Option<BarHit>, theme: &Theme) {
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, 0);
        if let Err(e) = self.visual.set_highlight(None, 0.0, c) {
            log::debug(&format!("taskbar hover failed: {e}"));
        }
    }

    /// Triggers a radial click bloom on `hit` at client `(x_px, y_px)`.
    pub fn bloom_hit(&mut self, hit: BarHit, x_px: i32, y_px: i32, theme: &Theme) {
        let Some((r, _)) = self.hits.iter().find(|(_, h)| *h == hit) else { return };
        let s = self.monitor.scale;
        let rect_px = RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
        let rad = (r.w.min(r.h) * 0.44) * s;
        let col = Rgba(theme.text.0, theme.text.1, theme.text.2, 0x2E);
        let _ = self.visual.bloom(rect_px, rad, (x_px as f32, y_px as f32), col);
    }

    /// Subtle lift toward screen centre when hovered in floating island mode.
    pub fn set_lift(&mut self, on: bool) {
        if self.hang.is_some() {
            let _ = self.visual.lift(0.0);
            return;
        }
        let dy = if !on {
            0.0
        } else {
            match self.side {
                Side::Bottom => -2.0 * self.monitor.scale,
                Side::Top => 2.0 * self.monitor.scale,
                Side::Left | Side::Right => 0.0,
            }
        };
        let _ = self.visual.lift(dy);
    }

    /// What is under a client point (physical px).
    pub fn hit(&self, x_px: i32, y_px: i32) -> Option<BarHit> {
        let s = self.monitor.scale;
        hit_at(&self.hits, x_px as f32 / s, y_px as f32 / s)
    }

    /// Where a part is on screen (physical px).
    pub fn part_on_screen(&self, part: BarHit) -> Option<RectI> {
        let (r, _) = self.hits.iter().find(|(_, h)| *h == part)?;
        Some(cell_on_screen(self.laid, *r, self.monitor.scale))
    }

    /// How many apps have a button; the rest are under "more".
    pub fn shown_tasks(&self) -> usize {
        self.parts.tasks.len()
    }
}

/// The "^" arrow: pointing into the screen, back toward the dock while
/// its flyout is open.
pub fn chevron_glyph(side: Side, open: bool) -> char {
    const UP: char = '\u{E96D}';
    const DOWN: char = '\u{E96E}';
    const LEFT: char = '\u{E96F}';
    const RIGHT: char = '\u{E970}';
    let (into, back) = match side {
        Side::Bottom => (UP, DOWN),
        Side::Top => (DOWN, UP),
        Side::Left => (RIGHT, LEFT),
        Side::Right => (LEFT, RIGHT),
    };
    if open { back } else { into }
}

/// A `size` square in the middle of `cell`.
pub fn centred(cell: RectF, size: f32) -> RectF {
    RectF { x: cell.x + (cell.w - size) / 2.0, y: cell.y + (cell.h - size) / 2.0, w: size, h: size }
}

/// The notch edge for a dock on `side`.
fn edge_of(side: Side) -> Edge {
    match side {
        Side::Bottom => Edge::Bottom,
        Side::Top => Edge::Top,
        Side::Left => Edge::Left,
        Side::Right => Edge::Right,
    }
}

/// A cell (window DIPs) on screen (physical px), from the window's corner.
fn cell_on_screen(window: RectI, cell: RectF, scale: f32) -> RectI {
    let px = |v: f32| (v * scale).round() as i32;
    RectI {
        left: window.left + px(cell.x),
        top: window.top + px(cell.y),
        right: window.left + px(cell.x + cell.w),
        bottom: window.top + px(cell.y + cell.h),
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        drop::refuse(self.hwnd);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Every clickable part, in DIPs.
fn hits_of(p: &DockParts) -> Vec<(RectF, BarHit)> {
    let mut v = vec![(p.start, BarHit::Start)];
    v.extend(p.search.map(|r| (r, BarHit::Search)));
    v.extend(p.tasks.iter().enumerate().map(|(i, r)| (*r, BarHit::Task(i))));
    v.extend(p.more.map(|r| (r, BarHit::More)));
    v.extend(p.chevron.map(|r| (r, BarHit::Chevron)));
    v.extend(p.tray.iter().enumerate().map(|(i, r)| (*r, BarHit::Tray(i))));
    v.extend(p.mic.map(|r| (r, BarHit::Mic)));
    v.extend(p.network.map(|r| (r, BarHit::Network)));
    v.extend(p.battery.map(|r| (r, BarHit::Battery)));
    v.extend(p.clock.map(|r| (r, BarHit::Clock)));
    v.extend(p.desktop.map(|r| (r, BarHit::Desktop)));
    v.extend(p.ai_ring.map(|r| (r, BarHit::AiRing)));
    v
}

fn hit_at(hits: &[(RectF, BarHit)], x: f32, y: f32) -> Option<BarHit> {
    hits.iter().find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).map(|(_, h)| *h)
}

/// The lit rim's line, `inset` inside the glass: round one corner, along the
/// side facing the middle of the screen, and round the other.
fn rim_path(body: RectF, radius: f32, inset: f32, side: Side) -> Vec<Vector2> {
    const ARC_STEPS: usize = 16;
    let len = if side.is_vertical() { body.h } else { body.w };
    let r = radius - inset;
    // One corner: from deep inside up to the lit side.
    let corner = |i: usize| {
        let t = FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
        (radius - r * t.sin(), radius - r * t.cos())
    };
    let start = (0..=ARC_STEPS).map(corner);
    let end = (0..=ARC_STEPS).rev().map(corner).map(|(d, a)| (d, len - a));
    start.chain(end).map(|(d, a)| rim_point(body, d, a, side)).collect()
}

/// The point `depth` below the lit side and `along` it.
fn rim_point(body: RectF, depth: f32, along: f32, side: Side) -> Vector2 {
    match side {
        Side::Left => Vector2 { x: body.x + body.w - depth, y: body.y + along },
        Side::Right => Vector2 { x: body.x + depth, y: body.y + along },
        Side::Top => Vector2 { x: body.x + along, y: body.y + body.h - depth },
        Side::Bottom => Vector2 { x: body.x + along, y: body.y + depth },
    }
}

/// How the dock is drawn; `hair` is one physical pixel (DIP).
struct Look<'a> {
    theme: &'a Theme,
    side: Side,
    lens: Lens,
    hair: f32,
    /// The icon size chosen (see `icon_scale`).
    icons: f32,
    floating: bool,
    radius: f32,
}

impl Look<'_> {
    /// How much an icon in `cell` has grown: its size, and the pointer.
    fn zoom(&self, cell: RectF) -> f32 {
        let (centre, len) = if self.side.is_vertical() { (cell.y + cell.h / 2.0, cell.h) } else { (cell.x + cell.w / 2.0, cell.w) };
        self.icons * self.lens.scale(centre, len)
    }
}

fn paint(p: &mut Painter, parts: &DockParts, body: RectF, scene: &BarScene, look: &Look) {
    let (theme, side, hair) = (look.theme, look.side, look.hair);
    if !look.floating {
        // The glass catches the light on the side facing the middle of the
        // screen; the light follows the corners round and dies away there.
        let (lit, dark) = (rim_point(body, 0.0, 0.0, side), rim_point(body, DOCK_RADIUS, 0.0, side));
        p.fading_stroke(&rim_path(body, DOCK_RADIUS, hair / 2.0, side), hair, RIM, lit, dark);
    }
    let squash = |hit: BarHit| if scene.pressed == Some(hit) { PRESS_SQUASH } else { 1.0 };
    windows_logo(p, parts.start, scene.accent, look.zoom(parts.start) * squash(BarHit::Start));
    if let Some(cell) = parts.search {
        p.icon(GLYPH_SEARCH, cell, SEARCH_ICON * look.zoom(cell) * squash(BarHit::Search), theme.text);
    }
    for (i, (cell, t)) in parts.tasks.iter().zip(&scene.tasks).enumerate() {
        task(p, *cell, t, scene.accent, look, scene.pressed == Some(BarHit::Task(i)));
    }
    if let Some(more) = parts.more {
        p.icon(GLYPH_MORE, more, ICON * 0.75 * look.icons, theme.text);
    }
    let faint = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, 0x50);
    let d = parts.divider;
    let line = if side.is_vertical() {
        RectF { x: d.x + d.w * 0.3, y: d.y + d.h / 2.0, w: d.w * 0.4, h: 1.0 }
    } else {
        RectF { x: d.x + d.w / 2.0, y: d.y + d.h * 0.3, w: 1.0, h: d.h * 0.4 }
    };
    if d.w > 0.0 && d.h > 0.0 {
        p.round_rect(line, 0.5, faint);
    }
    if let (Some(cell), Some(open)) = (parts.chevron, scene.chevron) {
        p.icon(chevron_glyph(side, open), cell, CHEVRON, theme.text);
    }
    for (cell, bmp) in parts.tray.iter().zip(&scene.tray) {
        if let Some(bmp) = bmp {
            p.crisp_image(bmp, centred(*cell, TRAY_ICON));
        }
    }
    if let (Some(cell), Some(m)) = (parts.mic, scene.mic) {
        let (glyph, color) = mic_look(m, scene.accent, theme);
        p.icon(glyph, cell, MIC_ICON, color);
    }
    if let (Some(cell), Some(net)) = (parts.network, &scene.network) {
        let color = if net.is_online() { theme.text } else { theme.subtext };
        p.icon(net.glyph(), cell, NET_ICON, color);
    }
    if let (Some(cell), Some(level)) = (parts.battery, scene.battery) {
        battery(p, cell, level, theme, side.is_vertical());
    }
    if let (Some(cell), Some(now)) = (parts.clock, &scene.clock) {
        clock(p, cell, theme, now, side.is_vertical());
    }
    if let Some(cell) = parts.desktop {
        p.round_rect(desktop_mark(cell, side), 1.0, faint);
    }
    if let (Some(cell), Some(rings)) = (parts.ai_ring, &scene.ai_rings) {
        ai_ring_cell(p, cell, theme, scene.accent, rings);
    }
}

/// The "Show desktop" strip's short line across the dock, like the divider.
fn desktop_mark(cell: RectF, side: Side) -> RectF {
    const W: f32 = 2.0;
    if side.is_vertical() {
        RectF { x: cell.x + cell.w * 0.35, y: cell.y + (cell.h - W) / 2.0, w: cell.w * 0.3, h: W }
    } else {
        RectF { x: cell.x + (cell.w - W) / 2.0, y: cell.y + cell.h * 0.35, w: W, h: cell.h * 0.3 }
    }
}

/// One app's button: its background when in front or flashing, its icon
/// (or a plain app glyph), and the running pill.
fn task(p: &mut Painter, cell: RectF, t: &TaskCell, accent: Rgba, look: &Look, pressed: bool) {
    let (theme, side) = (look.theme, look.side);
    let zoom = look.zoom(cell);
    if t.flashing {
        let hl = highlight_rect(cell, side, zoom);
        let hl_r = hl.w * 0.44;
        p.round_rect(hl, hl_r, AMBER_FLASH);
        p.stroke_round_rect(hl.inset(0.5), (hl_r - 0.5).max(0.0), 0.85, Rgba(AMBER_PILL.0, AMBER_PILL.1, AMBER_PILL.2, 0x80));
    }
    let icon_scale = zoom * if pressed { PRESS_SQUASH } else { 1.0 };
    let mut icon = centred(cell, ICON * icon_scale);
    match side {
        Side::Bottom => icon.y -= t.hop,
        Side::Top => icon.y += t.hop,
        Side::Left => icon.x += t.hop,
        Side::Right => icon.x -= t.hop,
    }
    match (&t.icon, &t.large) {
        (_, Some(large)) if zoom >= ZOOM_MIN => p.scaled_image(large, icon),
        (Some(bmp), _) => p.crisp_image(bmp, icon),
        (None, _) => p.icon(GLYPH_APP, icon, ICON * 0.8 * icon_scale, theme.subtext),
    }
    if let Some(n) = &t.badge {
        let st = TextStyle { size: BADGE_TEXT, weight: 700, color: Rgba(0xFF, 0xFF, 0xFF, 0xFF), align: Align::Center, ..TextStyle::default() };
        let r = badge_rect(icon, p.text_width(n, &st));
        p.round_rect(r, BADGE_H / 2.0, BADGE_COLOR);
        p.text(n, r, &st);
    }
    if t.muted {
        let mx = icon.x + icon.w - 1.5;
        let my = icon.y + icon.h - 1.5;
        p.circle(mx, my, 4.4, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xFF));
        p.circle(mx, my, 3.1, Rgba(0xFF, 0x45, 0x3A, 0xFF));
    }
    if t.running {
        let c = if t.flashing { AMBER_PILL } else if t.active { accent } else { theme.subtext };
        let pill = pill_rect(cell, side, t.active, zoom);
        p.round_rect(pill, PILL_THICK / 2.0, c);
    }
}

/// A badge with text `w` wide, on the top right corner of `icon`.
fn badge_rect(icon: RectF, w: f32) -> RectF {
    let w = (w + 6.0).max(BADGE_H);
    RectF { x: icon.x + icon.w + BADGE_OVER - w, y: icon.y - BADGE_OVER, w, h: BADGE_H }
}

/// The pill behind an icon (hovered, or its app in front): centred on it,
/// keeping generous breathing room from the dock's outer rim.
fn highlight_rect(cell: RectF, side: Side, zoom: f32) -> RectF {
    let (across, along) = if side.is_vertical() { (cell.w, cell.h) } else { (cell.h, cell.w) };
    let edge = if across >= 52.0 { 6.0 } else { HIGHLIGHT_EDGE };
    let base = HIGHLIGHT.min(along - HIGHLIGHT_APART);
    let size = (base * zoom).min(across - 2.0 * edge).max(ICON + 2.0);
    centred(cell, size)
}

/// The highlight of a part that is longer than its neighbours: nearly the
/// cell's whole length, but only `thick` across, however much the dock swells.
fn wide_highlight(cell: RectF, side: Side, thick: f32) -> RectF {
    if side.is_vertical() {
        RectF { x: cell.x + (cell.w - thick) / 2.0, y: cell.y + WIDE_INSET, w: thick, h: cell.h - 2.0 * WIDE_INSET }
    } else {
        RectF { x: cell.x + WIDE_INSET, y: cell.y + (cell.h - thick) / 2.0, w: cell.w - 2.0 * WIDE_INSET, h: thick }
    }
}

/// The battery's icon and the start of its percentage, centred together.
fn battery_spots(cell: RectF, text_w: f32) -> (RectF, f32) {
    let x = cell.x + (cell.w - BATTERY_ICON - BATTERY_GAP - text_w) / 2.0;
    (RectF { x, w: BATTERY_ICON, ..cell }, x + BATTERY_ICON + BATTERY_GAP)
}

/// The icon size chosen, made smaller where the dock is too thin for it:
/// the grown icon keeps a little space inside its highlight.
fn icon_scale(chosen: f32, thick: f32) -> f32 {
    let room = (thick - 2.0 * HIGHLIGHT_EDGE - ICON_ROOM) / ICON;
    chosen.min(room).max(1.0)
}

/// The running pill: centred along the cell, midway between the screen-edge
/// side and the highlight; longer for the app in front.
fn pill_rect(cell: RectF, side: Side, active: bool, zoom: f32) -> RectF {
    let len = if active { PILL_ACTIVE } else { PILL_RUNNING };
    let across = if side.is_vertical() { cell.w } else { cell.h };
    let inset = ((across - highlight_rect(cell, side, zoom).w) / 2.0 - PILL_THICK) / 2.0;
    if side.is_vertical() {
        let x = if side == Side::Left { cell.x + inset } else { cell.x + cell.w - inset - PILL_THICK };
        RectF { x, y: cell.y + (cell.h - len) / 2.0, w: PILL_THICK, h: len }
    } else {
        let y = if side == Side::Top { cell.y + inset } else { cell.y + cell.h - inset - PILL_THICK };
        RectF { x: cell.x + (cell.w - len) / 2.0, y, w: len, h: PILL_THICK }
    }
}

/// Four squares, centred in the Start cell.
fn windows_logo(p: &mut Painter, cell: RectF, c: Rgba, zoom: f32) {
    let size = LOGO * zoom;
    let sq = (size - LOGO_GAP) / 2.0;
    let x0 = cell.x + (cell.w - size) / 2.0;
    let y0 = cell.y + (cell.h - size) / 2.0;
    for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        let r = RectF { x: x0 + dx * (sq + LOGO_GAP), y: y0 + dy * (sq + LOGO_GAP), w: sq, h: sq };
        p.round_rect(r, 1.5, c);
    }
}

/// Red while muted, the accent while an app listens.
fn mic_look(m: Mic, accent: Rgba, theme: &Theme) -> (char, Rgba) {
    match m {
        Mic { muted: true, .. } => (GLYPH_MIC_OFF, MUTED),
        Mic { in_use: true, .. } => (GLYPH_MIC, accent),
        _ => (GLYPH_MIC, theme.text),
    }
}

/// The battery icon (green while charging) and its percentage: side by side,
/// or the icon over the percentage on a narrow dock.
fn battery(p: &mut Painter, cell: RectF, (pct, charging): (u8, bool), theme: &Theme, narrow: bool) {
    let (glyph, color) = (battery_glyph(pct, charging), battery_color(charging, theme));
    let label = format!("{pct}%");
    let mid = cell.y + cell.h / 2.0;
    if narrow {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.icon(glyph, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, BATTERY_ICON, color);
        p.text(&label, RectF { y: mid, h: LINE_H, ..cell }, &st);
    } else {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Left, ..TextStyle::default() };
        let (icon, x) = battery_spots(cell, p.text_width(&label, &st));
        p.icon(glyph, icon, BATTERY_ICON, color);
        p.text(&label, RectF { x, y: mid - LINE_H / 2.0, w: cell.x + cell.w - x, h: LINE_H }, &st);
    }
}

/// Time over date on vertical dock, or inline "Mon 28  14:43" on horizontal dock.
fn clock(p: &mut Painter, cell: RectF, theme: &Theme, (a, b): &(String, String), narrow: bool) {
    if narrow {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
        let sub = TextStyle { color: theme.subtext, ..st.clone() };
        let mid = cell.y + cell.h / 2.0;
        p.text(a, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, &st);
        p.text(b, RectF { y: mid, h: LINE_H, ..cell }, &sub);
    } else {
        let sub = TextStyle { size: TEXT_SIZE, color: theme.subtext, ..TextStyle::default() };
        let bold = TextStyle { size: TEXT_SIZE, weight: 600, color: theme.text, mono: true, ..TextStyle::default() };
        let w_a = p.text_width(a, &sub).ceil();
        let w_b = p.text_width(b, &bold).ceil();
        let gap = 8.0;
        let x = cell.x + ((cell.w - w_a - gap - w_b) / 2.0).max(2.0);
        let y = cell.y + (cell.h - LINE_H) / 2.0;
        p.text(a, RectF { x, y, w: w_a + 1.0, h: LINE_H }, &sub);
        p.text(b, RectF { x: x + w_a + gap, y, w: w_b + 1.0, h: LINE_H }, &bold);
    }
}

/// Concentric AI quota rings inside a circular glass pill, with the lowest remaining % centered.
fn ai_ring_cell(p: &mut Painter, cell: RectF, theme: &Theme, accent: Rgba, rings: &[(u8, Rgba)]) {
    let side = cell.w.min(cell.h);
    let cx = cell.x + cell.w / 2.0;
    let cy = cell.y + cell.h / 2.0;
    let r_out = (side * 0.39).clamp(15.0, 23.0);
    let r_in = (r_out - 4.2).max(10.0);
    let track = Rgba(theme.text.0, theme.text.1, theme.text.2, 0x24);
    if rings.is_empty() {
        p.ring_arc(cx, cy, r_out, 2.5, 0.72, Rgba(accent.0, accent.1, accent.2, 0x90), track);
        p.ai_sparkle(cx, cy, (r_in * 0.56).clamp(5.0, 8.0), Rgba(accent.0, accent.1, accent.2, 0xE6));
        return;
    }
    let (pct0, col0) = rings[0];
    p.ring_arc(cx, cy, r_out, 2.6, f32::from(pct0) / 100.0, col0, track);
    if let Some(&(pct1, col1)) = rings.get(1) {
        p.ring_arc(cx, cy, r_in, 2.1, f32::from(pct1) / 100.0, col1, track);
    }
    let (min_pct, min_col) = rings.iter().copied().min_by_key(|(pct, _)| *pct).unwrap_or((pct0, col0));
    let label = format!("{min_pct}%");
    let font_sz = (if min_pct >= 100 { side * 0.175 } else { side * 0.205 }).clamp(8.5, 12.5);
    let text_col = if min_pct <= 25 { min_col } else { theme.text };
    let st = TextStyle { size: font_sz, weight: 700, color: text_col, align: Align::Center, ..TextStyle::default() };
    p.text(&label, RectF { x: cx - r_in, y: cy - font_sz * 0.72, w: r_in * 2.0, h: font_sz * 1.44 }, &st);
    p.ai_sparkle(cx + r_out * 0.72, cy - r_out * 0.72, 4.2, col0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIC_TEST_ACCENT: Rgba = Rgba(1, 2, 3, 0xFF);

    #[test]
    fn the_rim_runs_round_both_corners_without_a_gap() {
        let body = RectF { x: 2.0, y: 10.0, w: 40.0, h: 200.0 };
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let pts = rim_path(body, 14.0, 0.5, side);
            // Depth below the lit side, and distance along it.
            let at = |v: &Vector2| match side {
                Side::Left => (42.0 - v.x, v.y - 10.0, 200.0),
                Side::Right => (v.x - 2.0, v.y - 10.0, 200.0),
                Side::Top => (210.0 - v.y, v.x - 2.0, 40.0),
                Side::Bottom => (v.y - 10.0, v.x - 2.0, 40.0),
            };
            let (first, last) = (at(&pts[0]), at(&pts[pts.len() - 1]));
            let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
            assert!(near(first.0, 14.0) && near(first.1, 0.5), "{side:?} {first:?}");
            assert!(near(last.0, 14.0) && near(last.1, last.2 - 0.5), "{side:?} {last:?}");
            assert!(pts.iter().map(at).any(|(d, a, _)| near(d, 0.5) && near(a, 14.0)), "{side:?}");
            // Every point stays inside the glass's rounded corners.
            for (d, a, len) in pts.iter().map(at) {
                let into = a.min(len - a);
                if d < 14.0 && into < 14.0 {
                    let r = ((14.0 - d).powi(2) + (14.0 - into).powi(2)).sqrt();
                    assert!((r - 13.5).abs() < 1e-3, "{side:?} {r}");
                }
            }
        }
    }

    #[test]
    fn shoulders_meet_the_body_on_a_whole_pixel_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
            let px = whole_px_dip(SHOULDER, scale) * scale;
            assert!((px - px.round()).abs() < 1e-3, "{scale}: {px}");
            assert!((px - SHOULDER * scale).abs() <= 0.51, "{scale}: {px}");
        }
    }

    #[test]
    fn the_chevron_points_into_the_screen_and_back_when_open() {
        let (up, down, left, right) = ('\u{E96D}', '\u{E96E}', '\u{E96F}', '\u{E970}');
        assert_eq!(chevron_glyph(Side::Bottom, false), up);
        assert_eq!(chevron_glyph(Side::Bottom, true), down);
        assert_eq!(chevron_glyph(Side::Top, false), down);
        assert_eq!(chevron_glyph(Side::Left, false), right);
        assert_eq!(chevron_glyph(Side::Left, true), left);
        assert_eq!(chevron_glyph(Side::Right, false), left);
    }

    #[test]
    fn hits_find_the_part_under_the_pointer() {
        let parts = layout_dock(48.0, 1536.0, false, Contents { network: true, battery: true, clock: true, ..Contents::default() }, BUTTON_W);
        let hits = hits_of(&parts);
        assert_eq!(hit_at(&hits, parts.start.x + 1.0, 24.0), Some(BarHit::Start));
        assert_eq!(hit_at(&hits, parts.network.unwrap().x + 1.0, 24.0), Some(BarHit::Network));
        assert_eq!(hit_at(&hits, parts.battery.unwrap().x + 1.0, 24.0), Some(BarHit::Battery));
        assert_eq!(parts.mic, None);
        let theme = Theme::default();
        let look = |muted, in_use| mic_look(Mic { muted, in_use }, MIC_TEST_ACCENT, &theme);
        assert_eq!((look(true, true), look(false, true)), ((GLYPH_MIC_OFF, MUTED), (GLYPH_MIC, MIC_TEST_ACCENT)));
        assert_eq!(look(false, false), (GLYPH_MIC, theme.text));
        assert_eq!(hit_at(&hits, parts.clock.unwrap().x + 1.0, 24.0), Some(BarHit::Clock));
        assert_eq!(hit_at(&hits, parts.divider.x + 1.0, 24.0), None);
        assert_eq!(hit_at(&hits, 1.0, 24.0), None);
        let parts = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(hit_at(&hits_of(&parts), parts.desktop.unwrap().x + 1.0, 24.0), Some(BarHit::Desktop));
    }

    #[test]
    fn a_grown_icon_stays_inside_its_highlight_and_both_inside_the_dock() {
        use super::super::lens::GROWTH;
        for thick in [32.0, 36.0, 48.0, 72.0] {
            let cell = RectF { x: 0.0, y: 100.0, w: thick + Lens::full(0.0).swell(), h: 36.0 };
            let hl = highlight_rect(cell, Side::Left, 1.0 + GROWTH);
            let icon = centred(cell, ICON * (1.0 + GROWTH));
            assert!(hl.x >= cell.x + HIGHLIGHT_EDGE && hl.x + hl.w <= cell.x + cell.w - HIGHLIGHT_EDGE, "{thick}");
            assert!(icon.x >= hl.x + 3.0 && icon.y >= hl.y + 3.0, "{thick}");
        }
    }

    #[test]
    fn the_highlight_is_a_square_around_the_icon_clear_of_the_pill() {
        // Every thickness Settings offers, on every side.
        for thick in [32.0, 40.0, 48.0, 72.0] {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                let cell = if side.is_vertical() { RectF { x: 0.0, y: 100.0, w: thick, h: 36.0 } } else { RectF { x: 100.0, y: 0.0, w: 36.0, h: thick } };
                let (hl, icon) = (highlight_rect(cell, side, 1.0), centred(cell, ICON));
                let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
                assert_eq!((hl.w, mid(hl)), (hl.h, mid(icon)), "{thick} {side:?}");
                assert!(hl.w >= ICON + 4.0);
                let pill = pill_rect(cell, side, true, 1.0);
                let apart = pill.x + pill.w <= hl.x || hl.x + hl.w <= pill.x || pill.y + pill.h <= hl.y || hl.y + hl.h <= pill.y;
                assert!(apart, "{thick} {side:?}: {pill:?} {hl:?}");
                assert!(pill.x >= cell.x && pill.y >= cell.y && pill.x + pill.w <= cell.x + cell.w && pill.y + pill.h <= cell.y + cell.h);
            }
        }
        // Narrow tray cells keep a gap between neighbours.
        assert_eq!(highlight_rect(RectF { x: 0.0, y: 0.0, w: 40.0, h: 30.0 }, Side::Left, 1.0).w, 25.0);
    }

    #[test]
    fn larger_icons_fit_in_the_dock_and_their_highlight() {
        assert_eq!(icon_scale(1.0, 48.0), 1.0);
        assert_eq!(icon_scale(1.3, 48.0), 1.3);
        // A thin dock has no room for them; never smaller than usual.
        assert_eq!(icon_scale(1.5, 32.0), 1.0);
        for thick in [32.0, 40.0, 48.0, 72.0] {
            for chosen in [1.0, 1.2, 1.5] {
                let k = icon_scale(chosen, thick);
                let cell = RectF { x: 100.0, y: 0.0, w: BUTTON_W * k, h: thick };
                let (hl, icon) = (highlight_rect(cell, Side::Bottom, k), centred(cell, ICON * k));
                assert!(hl.y >= HIGHLIGHT_EDGE && hl.y + hl.h <= thick - HIGHLIGHT_EDGE, "{thick} {chosen}");
                if k > 1.0 {
                    assert!(icon.x >= hl.x + 2.9 && icon.y >= hl.y + 2.9, "{thick} {chosen}: {hl:?} {icon:?}");
                }
            }
        }
    }

    #[test]
    fn the_battery_sits_in_the_middle_of_its_highlight() {
        for thick in [32.0, 36.0, 48.0, 72.0] {
            let swollen = thick + Lens::full(0.0).swell();
            let cell = RectF { x: 100.0, y: 0.0, w: super::super::layout::BATTERY_LEN, h: swollen };
            let hl = wide_highlight(cell, Side::Bottom, HIGHLIGHT);
            // As tall as the arrow's and the microphone's, at the same height.
            let next = highlight_rect(RectF { w: 36.0, ..cell }, Side::Bottom, 1.0);
            assert_eq!((hl.y, hl.h), (next.y, next.h), "{thick}");
            // "7%", "78%", "100%".
            for text_w in [17.0, 24.0, 31.0] {
                let (icon, text) = battery_spots(cell, text_w);
                let (before, after) = (icon.x - hl.x, hl.x + hl.w - text - text_w);
                assert!((before - after).abs() < 0.01 && before >= 3.0, "{thick} {text_w}: {before} {after}");
            }
        }
        // On a dock at the side the highlight doesn't swell either.
        let cell = RectF { x: 0.0, y: 100.0, w: 46.0, h: 40.0 };
        assert_eq!(wide_highlight(cell, Side::Left, 30.0), RectF { x: 8.0, y: 103.0, w: 30.0, h: 34.0 });
    }

    #[test]
    fn the_running_pill_faces_the_screen_edge_and_grows_when_active() {
        let v = RectF { x: 0.0, y: 100.0, w: 40.0, h: 36.0 };
        assert_eq!(pill_rect(v, Side::Left, true, 1.0), RectF { x: 2.0, y: 110.0, w: 3.0, h: 16.0 });
        assert_eq!(pill_rect(v, Side::Right, false, 1.0), RectF { x: 35.0, y: 115.0, w: 3.0, h: 6.0 });
        let h = RectF { x: 100.0, y: 0.0, w: 36.0, h: 40.0 };
        assert_eq!(pill_rect(h, Side::Bottom, false, 1.0), RectF { x: 115.0, y: 35.0, w: 6.0, h: 3.0 });
        assert_eq!(pill_rect(h, Side::Top, true, 1.0), RectF { x: 110.0, y: 2.0, w: 16.0, h: 3.0 });
    }

    #[test]
    fn a_cell_maps_to_screen_pixels_from_the_window_corner() {
        let win = RectI { left: 10, top: 447, right: 70, bottom: 633 };
        let cell = RectF { x: 0.0, y: 50.0, w: 48.0, h: 44.0 };
        assert_eq!(cell_on_screen(win, cell, 1.25), RectI { left: 10, top: 510, right: 70, bottom: 565 });
    }

    #[test]
    fn a_dock_gone_down_stays_in_its_window_while_out() {
        let window = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let rest = RectI { left: 760, top: 1016, right: 1160, bottom: 1070 };
        assert!(settles_in(window, rest, Place::Out), "no window move: no jump");
        assert!(!settles_in(rest, window, Place::Out), "bigger: the window must grow");
        assert!(!settles_in(window, rest, Place::Tucked) && !settles_in(window, rest, Place::Gone));
        assert_eq!(region_in(rest, window), RectI { left: 60, top: 6, right: 460, bottom: 60 });
    }

    #[test]
    fn growing_and_shrinking_tell_apart() {
        let big = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let small = RectI { left: 760, top: 1010, right: 1160, bottom: 1070 };
        assert!(contains(big, small) && !contains(small, big) && contains(big, big));
        assert_eq!(offset_in(small, big), Vector2 { x: 60.0, y: 0.0 });
    }

    const THICK: f32 = 48.0;

    /// The dock with made-up apps, at the bottom of `h` DIP.
    fn picture(name: &str, h: f32, lens: impl Fn(f32) -> Lens) {
        use crate::ui::painter::shot;
        let app = |p: &mut Painter, glyph, c, (running, active), badge: Option<&str>| TaskCell {
            icon: Some(shot::app_icon(p, 40, glyph, c)),
            large: Some(shot::app_icon(p, 80, glyph, c)),
            badge: badge.map(Into::into),
            running,
            active,
            flashing: false,
            muted: false,
            hop: 0.0,
        };
        let contents = Contents { search: true, tasks: 8, tray: 0, chevron: true, mic: true, network: true, battery: true, clock: true, desktop: true, ai_ring: false };
        let w = layout_dock(THICK, 1200.0, false, contents, BUTTON_W).len.ceil();
        let lens = lens(w);
        let thick = THICK + lens.swell();
        let parts = layout_dock(thick, 1200.0, false, contents, BUTTON_W).moved(0.0, h - thick);
        shot::clear(name, w as u32, h as u32, |p| {
            let tasks = vec![
                app(p, '\u{E8B7}', Rgba(0xEA, 0xB3, 0x08, 0xFF), (true, false), None),
                app(p, '\u{E774}', Rgba(0x3B, 0x82, 0xF6, 0xFF), (true, true), None),
                app(p, '\u{E715}', Rgba(0x0E, 0xA5, 0xA5, 0xFF), (true, false), Some("3")),
                app(p, '\u{E8D6}', Rgba(0xF9, 0x73, 0x55, 0xFF), (true, false), None),
                app(p, '\u{E91B}', Rgba(0xA8, 0x55, 0xF7, 0xFF), (false, false), None),
                app(p, '\u{E70B}', Rgba(0x64, 0x74, 0x8B, 0xFF), (false, false), None),
                app(p, '\u{E756}', Rgba(0x22, 0x2A, 0x3A, 0xFF), (true, false), None),
                app(p, '\u{E7FC}', Rgba(0x22, 0xC5, 0x5E, 0xFF), (false, false), None),
            ];
            let theme = Theme::default();
            let scene = BarScene {
                clock: Some(super::super::clock::clock_text()),
                accent: theme.accent,
                hover: None,
                pressed: None,
                search: true,
                mic: Some(Mic { muted: false, in_use: false }),
                network: Some(NetworkStatus {
                    kind: crate::controls::network::NetworkKind::Ethernet,
                    name: Some("Network".into()),
                    bars: None,
                }),
                battery: Some((84, false)),
                tasks,
                tray: Vec::new(),
                chevron: Some(false),
                desktop: true,
                ai_rings: None,
            };
            let look = Look { theme: &theme, side: Side::Bottom, lens, hair: 0.5, icons: 1.0, floating: false, radius: DOCK_RADIUS };
            paint(p, &parts, RectF { x: 0.0, y: h - thick, w, h: thick }, &scene, &look);
        });
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_dock() {
        picture("dock", THICK, |_| Lens::default());
    }

    /// The pointer going along the dock: from 0.08 to 0.68 of it.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_dock() {
        const FRAMES: u32 = 44;
        for i in 0..FRAMES {
            let strength = (i.min(FRAMES - 1 - i) as f32 / 4.0).min(1.0);
            picture(&format!("film-dock-{i:03}"), THICK + 10.0, |w| Lens { at: w * (0.08 + 0.6 * i as f32 / (FRAMES - 1) as f32), strength, on: true });
        }
    }
}
