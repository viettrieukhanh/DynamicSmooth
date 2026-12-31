//! The Settings window: a normal app window with Windows 11 acrylic glass,
//! a sidebar of pages and switch / choice / slider rows. Every change is
//! written straight into config.toml, which the island already watches, so
//! it applies live.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FileOpenDialog, FileSaveDialog,
    IFileOpenDialog, IFileSaveDialog, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetSystemMetrics, GetWindowLongPtrW, HICON, IDC_ARROW, IMAGE_ICON, IsIconic, LR_DEFAULTCOLOR, LoadCursorW, LoadIconW, LoadImageW, MINMAXINFO,
    SM_CXSMICON, SM_CYSMICON, PostMessageW, RegisterClassExW, SW_RESTORE, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_ACTIVATE,
    WM_APP, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_SIZE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, Result, w};

use super::edit::{toml_array, toml_string};
use super::model::{Control, Page, Row, pages, slider_toml, slider_value, toggle_panel};
use crate::config::{self, Config, Rgba, Theme};
use crate::layout::RectF;
use crate::log;
use crate::render::device::RenderDevice;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

const CLASS: PCWSTR = w!("VellunSettings");
const START_W: f32 = 940.0;
const START_H: f32 = 660.0;
const MIN_W: f32 = 780.0;
const MIN_H: f32 = 520.0;
const SIDEBAR_W: f32 = 232.0;
pub(crate) const LOGO_PNG: &[u8] = include_bytes!("../../package/content/Assets/logo.png");
const PAD: f32 = 28.0;
const TOP: f32 = 78.0;
const ROW_GAP: f32 = 8.0;
const WHEEL_STEP: f32 = 60.0;
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
const INK: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xFF);
const WM_UPDATE_STATUS: u32 = WM_APP + 50;

static UPDATE_STATUS: Mutex<Option<(String, bool)>> = Mutex::new(None);

fn faint(a: u8) -> Rgba {
    Rgba(0xFF, 0xFF, 0xFF, a)
}

thread_local! {
    /// The open window, so the tray brings it forward instead of opening a second.
    static OPEN: Cell<isize> = const { Cell::new(0) };
}

#[derive(Clone, Debug)]
enum Hit {
    Nav(usize),
    Toggle(&'static str, &'static str, bool),
    Choice(&'static str, &'static str, &'static str),
    Slider(usize, RectF),
    Panel(&'static str, bool),
    Theme(String),
    Unmute(String),
    OpenData,
    OpenConfig,
    ExportConfig,
    ImportConfig,
    Update,
    Project,
}

struct Win {
    hwnd: HWND,
    dev: RenderDevice,
    _target: DesktopWindowTarget,
    content: SpriteVisual,
    surface: CompositionDrawingSurface,
    text: TextCache,
    pages: Vec<Page>,
    page: usize,
    cfg: Config,
    logo: Option<ID2D1Bitmap1>,
    hits: Vec<(RectF, Hit)>,
    scroll: f32,
    /// Slider being dragged: (row index, track, value shown).
    drag: Option<(usize, RectF, f32)>,
    status: Option<(String, bool)>,
    update_status: Option<(String, bool)>,
    /// Live search query filtering rows across all pages.
    search: String,
    scale: f32,
    size: (f32, f32),
}

/// Opens the Settings window, or brings it forward if it is already open.
pub fn open(dev: &RenderDevice) {
    let open = OPEN.with(|o| o.get());
    if open != 0 {
        let h = HWND(open as *mut _);
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            raise(h);
        }
        return;
    }
    if let Err(e) = create(dev) {
        log::debug(&format!("settings window failed: {e}"));
    }
}

/// The settings themselves mean something else now.
pub fn reread() {
    if let Some(w) = state(HWND(OPEN.get() as *mut _)) {
        w.cfg = read_config();
        w.redraw();
    }
}

fn create(dev: &RenderDevice) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // The app icon (resource 1) on the title bar and taskbar button.
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hIconSm: LoadImageW(Some(instance.into()), PCWSTR(1 as _), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Cài đặt Vellun"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            START_W as i32,
            START_H as i32,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let _ = SetWindowPos(hwnd, None, 0, 0, (START_W * scale) as i32, (START_H * scale) as i32, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE);
        glass(hwnd);
        let win = Win::new(hwnd, dev.clone(), scale)?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(win)) as isize);
        OPEN.with(|o| o.set(hwnd.0 as isize));
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        raise(hwnd);
        if let Some(w) = state(hwnd) {
            w.layout();
        }
    }
    Ok(())
}

/// Brings the window to the front. Windows may refuse focus to a process
/// the user isn't using, so it is also lifted in the z-order directly.
pub fn raise(h: HWND) {
    unsafe {
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(h);
    }
}

/// Dark title bar and acrylic glass behind the whole window.
pub fn glass(hwnd: HWND) {
    unsafe {
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const BOOL).cast(), size_of::<BOOL>() as u32);
        let kind = DWMSBT_TRANSIENTWINDOW;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &kind as *const _ as *const std::ffi::c_void, size_of_val(&kind) as u32);
        let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
    }
}

fn state(hwnd: HWND) -> Option<&'static mut Win> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win;
    // SAFETY: set from Box::into_raw in `create`, cleared in WM_NCDESTROY; only
    // this window's procedure (one UI thread) touches it.
    unsafe { p.as_mut() }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Win;
        if !p.is_null() {
            drop(unsafe { Box::from_raw(p) });
        }
        OPEN.with(|o| o.set(0));
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_GETMINMAXINFO {
        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
        info.ptMinTrackSize.x = (MIN_W * scale) as i32;
        info.ptMinTrackSize.y = (MIN_H * scale) as i32;
        return LRESULT(0);
    }
    match state(hwnd) {
        Some(w) => w.handle(msg, wparam, lparam).unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }),
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Win {
    fn new(hwnd: HWND, dev: RenderDevice, scale: f32) -> Result<Win> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        target.SetRoot(&root)?;
        let content = c.CreateSpriteVisual()?;
        root.Children()?.InsertAtTop(&content)?;
        let surface = dev.create_surface(1.0, 1.0)?;
        let logo = crate::render::image::decode_art(&dev, LOGO_PNG, 128).ok().map(|a| a.bitmap);
        Ok(Win {
            hwnd,
            dev,
            _target: target,
            content,
            surface,
            text: TextCache::default(),
            pages: pages(),
            page: 0,
            cfg: read_config(),
            logo,
            hits: Vec::new(),
            scroll: 0.0,
            drag: None,
            status: None,
            update_status: None,
            search: String::new(),
            scale,
            size: (0.0, 0.0),
        })
    }

    fn handle(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => self.layout(),
            WM_DPICHANGED => {
                self.scale = (wparam.0 & 0xFFFF) as f32 / 96.0;
                let r = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                self.layout();
            }
            WM_ACTIVATE => {
                // Pick up edits made in the file or the island meanwhile.
                self.cfg = read_config();
                self.redraw();
                return None;
            }
            WM_LBUTTONDOWN => self.on_down(self.dip(lparam)),
            WM_MOUSEMOVE if self.drag.is_some() => self.on_drag(self.dip(lparam).0),
            WM_LBUTTONUP if self.drag.is_some() => self.on_drag_end(),
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
                self.scroll -= delta / 120.0 * WHEEL_STEP;
                self.redraw();
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam.0 as u32) {
                    match ch {
                        '\u{08}' => {
                            self.search.pop();
                            self.scroll = 0.0;
                            self.redraw();
                        }
                        '\u{1b}' => {
                            if !self.search.is_empty() {
                                self.search.clear();
                                self.scroll = 0.0;
                                self.redraw();
                            }
                        }
                        c if !c.is_control() && self.search.chars().count() < 48 => {
                            self.search.push(c);
                            self.scroll = 0.0;
                            self.redraw();
                        }
                        _ => {}
                    }
                }
            }
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            WM_UPDATE_STATUS => {
                if let Ok(mut slot) = UPDATE_STATUS.lock() {
                    self.update_status = slot.take();
                }
                self.redraw();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn dip(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    /// Matches the drawing surface to the client area and redraws.
    fn layout(&mut self) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let (pw, ph) = ((r.right - r.left).max(1) as f32, (r.bottom - r.top).max(1) as f32);
        if (pw, ph) != (self.size.0 * self.scale, self.size.1 * self.scale) || self.size.0 == 0.0 {
            if let Err(e) = self.resize(pw, ph) {
                log::debug(&format!("settings resize failed: {e}"));
                return;
            }
            self.size = (pw / self.scale, ph / self.scale);
        }
        self.redraw();
    }

    fn resize(&mut self, pw: f32, ph: f32) -> Result<()> {
        self.surface = self.dev.create_surface(pw, ph)?;
        let brush = self.dev.compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(Vector2 { x: pw, y: ph })
    }

    fn redraw(&mut self) {
        let active_t = self.cfg.active_theme();
        let light = crate::ui::painter::is_light_theme(&active_t);
        unsafe {
            let dark = BOOL(if light { 0 } else { 1 });
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const BOOL).cast(), size_of::<BOOL>() as u32);
        }
        let accent = active_t.accent;
        let fg = if light { INK } else { WHITE };
        let sub = if light { Rgba(0x1C, 0x1C, 0x1E, 0xA8) } else { faint(0x9E) };
        let tint = if light { Rgba(0xF5, 0xF5, 0xF7, 0xF0) } else { Theme::default().tint };
        let theme = Theme { text: fg, subtext: sub, accent: Rgba(accent.0, accent.1, accent.2, 0xFF), tint, ..Theme::default() };
        let (w, h) = self.size;
        let mut hits = Vec::new();
        let surface = self.surface.clone();
        let dwrite = self.dev.dwrite.clone();
        self.clamp_scroll();
        let blur = crate::render::transparency_enabled();
        let res = draw_on(&surface, &dwrite, &self.text, &theme, self.scale, |p| {
            if light && !blur {
                p.round_rect(RectF { x: 0.0, y: 0.0, w, h }, 0.0, Rgba(0xF2, 0xF3, 0xF7, 0xFF));
            } else if !blur {
                aurora(p, w, h);
            }
            self.draw_sidebar(p, h, &mut hits);
            self.draw_page(p, RectF { x: SIDEBAR_W, y: 0.0, w: w - SIDEBAR_W, h }, &mut hits);
        });
        if let Err(e) = res {
            log::debug(&format!("settings draw failed: {e}"));
        }
        self.hits = hits;
    }

    fn draw_sidebar(&self, p: &mut Painter, h: f32, hits: &mut Vec<(RectF, Hit)>) {
        let accent = p.theme.accent;
        let fg = p.theme.text;
        let sub = p.theme.subtext;
        let light = crate::ui::painter::is_light_theme(p.theme);
        // Subtle frosted glass sidebar surface + crisp vertical divider.
        p.round_rect(RectF { x: 0.0, y: 0.0, w: SIDEBAR_W, h }, 0.0, if light { Rgba(0xFF, 0xFF, 0xFF, 0x28) } else { Rgba(0x0A, 0x0E, 0x16, 0x38) });
        p.round_rect(RectF { x: SIDEBAR_W - 1.0, y: 14.0, w: 1.0, h: (h - 28.0).max(0.0) }, 0.0, Rgba(fg.0, fg.1, fg.2, 0x12));

        // Signature Vellun v5 Liquid Glass icon.
        let badge = RectF { x: 19.0, y: 21.0, w: 40.0, h: 40.0 };
        if let Some(bmp) = &self.logo {
            p.scaled_image(bmp, badge);
        } else {
            p.round_rect(badge.inset(2.0), 10.0, Rgba(0x0C, 0x14, 0x24, 0xEE));
            p.text("V", RectF { y: badge.y - 1.0, ..badge }, &TextStyle { size: 19.0, weight: 700, color: WHITE, align: Align::Center, ..TextStyle::default() });
        }

        p.text("Vellun", RectF { x: 66.0, y: 23.0, w: 148.0, h: 22.0 }, &TextStyle { size: 17.5, weight: 700, color: fg, ..TextStyle::default() });
        p.text(
            concat!("Cài đặt · v", env!("CARGO_PKG_VERSION")),
            RectF { x: 66.0, y: 44.0, w: 148.0, h: 16.0 },
            &TextStyle { size: 11.0, color: sub, ..TextStyle::default() },
        );

        let nav_top = 80.0;
        for (i, page) in self.pages.iter().enumerate() {
            let r = RectF { x: 12.0, y: nav_top + i as f32 * 40.0, w: SIDEBAR_W - 24.0, h: 35.0 };
            let on = self.search.trim().is_empty() && i == self.page;
            if on {
                p.round_rect(r, 11.0, if light { Rgba(0xFF, 0xFF, 0xFF, 0x7A) } else { Rgba(fg.0, fg.1, fg.2, 0x18) });
                p.stroke_round_rect_fresnel(r.inset(0.5), 10.5, 1.0, 0.9);
                p.glow(r.x + r.w - 13.0, r.y + r.h * 0.5, 6.5, Rgba(accent.0, accent.1, accent.2, 0x48));
                p.circle(r.x + r.w - 13.0, r.y + r.h * 0.5, 3.0, accent);
            }
            let icon_r = RectF { x: r.x + 11.0, w: 22.0, ..r };
            let icon_c = if on { accent } else { sub };
            if page.glyph == '\u{E99A}' {
                p.ai_sparkle(icon_r.x + icon_r.w * 0.5, icon_r.y + icon_r.h * 0.5, 6.2, icon_c);
            } else {
                p.icon(page.glyph, icon_r, 14.0, icon_c);
            }
            let st = TextStyle { size: 12.5, weight: if on { 600 } else { 400 }, color: if on { fg } else { sub }, ..TextStyle::default() };
            p.text(page.title, RectF { x: r.x + 41.0, w: r.w - 60.0, ..r }, &st);
            hits.push((r, Hit::Nav(i)));
        }

        // Subtle upstream credit footer anchored at bottom of sidebar.
        if h > 420.0 {
            p.text(
                "Từ PixelPerch & Smooth",
                RectF { x: 16.0, y: h - 28.0, w: SIDEBAR_W - 32.0, h: 16.0 },
                &TextStyle { size: 10.0, color: Rgba(sub.0, sub.1, sub.2, 0x99), align: Align::Center, ..TextStyle::default() },
            );
        }
    }

    fn visible_rows(&self) -> Vec<(usize, &Row)> {
        let q = self.search.trim().to_lowercase();
        if q.is_empty() {
            return self.pages[self.page].rows.iter().enumerate().collect();
        }
        let mut out = Vec::new();
        for page in &self.pages {
            for (i, row) in page.rows.iter().enumerate() {
                if row.label.to_lowercase().contains(&q) || row.desc.to_lowercase().contains(&q) || page.title.to_lowercase().contains(&q) {
                    out.push((i, row));
                }
            }
        }
        out
    }

    fn row_height(&self, r: &Row) -> f32 {
        row_height(r, self.size.0 - SIDEBAR_W - 2.0 * PAD, self.cfg.themes.len())
    }

    /// Keeps the page's scroll within its content.
    fn clamp_scroll(&mut self) {
        let searching = !self.search.trim().is_empty();
        let preview = if !searching && self.pages[self.page].title == "Giao diện" { 130.0 } else { 0.0 };
        let total: f32 = self.visible_rows().iter().map(|(_, r)| self.row_height(r) + ROW_GAP).sum::<f32>() + preview;
        let view_h = self.size.1 - TOP;
        self.scroll = self.scroll.clamp(0.0, (total - view_h + 20.0).max(0.0));
    }

    fn draw_page(&self, p: &mut Painter, area: RectF, hits: &mut Vec<(RectF, Hit)>) {
        let fg = p.theme.text;
        let sub = p.theme.subtext;
        let searching = !self.search.trim().is_empty();
        let heading = if searching { "Kết quả tìm kiếm" } else { self.pages[self.page].title };
        let title = TextStyle { size: 24.0, weight: 700, color: fg, ..TextStyle::default() };
        let sb_w = 220.0;
        p.text(heading, RectF { x: area.x + PAD, y: 22.0, w: (area.w - 2.0 * PAD - sb_w - 16.0).max(80.0), h: 34.0 }, &title);
        let search_r = RectF { x: area.x + area.w - PAD - sb_w, y: 24.0, w: sb_w, h: 32.0 };
        p.glass_card(search_r, 16.0);
        p.icon('\u{E721}', RectF { x: search_r.x + 10.0, y: search_r.y, w: 18.0, h: search_r.h }, 12.0, sub);
        let s_txt = if self.search.is_empty() { "Tìm cài đặt…" } else { self.search.as_str() };
        let s_col = if self.search.is_empty() { sub } else { fg };
        p.text(s_txt, RectF { x: search_r.x + 32.0, y: search_r.y, w: search_r.w - 44.0, h: search_r.h }, &TextStyle { size: 12.0, color: s_col, ..TextStyle::default() });
        p.round_rect(RectF { x: area.x + PAD, y: TOP - 10.0, w: (area.w - 2.0 * PAD).max(0.0), h: 1.0 }, 0.0, Rgba(fg.0, fg.1, fg.2, 0x10));
        let view = RectF { x: area.x, y: TOP, w: area.w, h: area.h - TOP };
        let x = area.x + PAD;
        let w = area.w - 2.0 * PAD;
        let preview = !searching && self.pages[self.page].title == "Giao diện";
        let rows = self.visible_rows();
        let total: f32 = rows.iter().map(|(_, r)| self.row_height(r) + ROW_GAP).sum::<f32>() + if preview { 130.0 } else { 0.0 };
        p.push_clip(view);
        let mut y = TOP - self.scroll;
        if preview {
            self.draw_preview(p, RectF { x, y, w, h: 122.0 });
            y += 130.0;
        }
        if rows.is_empty() {
            p.text("Không tìm thấy mục cài đặt phù hợp", RectF { x, y: TOP + 24.0, w, h: 24.0 }, &TextStyle { size: 13.0, color: sub, align: Align::Center, ..TextStyle::default() });
        }
        for (i, row) in rows {
            let r = RectF { x, y, w, h: self.row_height(row) };
            if r.y + r.h > view.y && r.y < view.y + view.h {
                self.draw_row(p, r, i, row, hits);
            }
            y += r.h + ROW_GAP;
        }
        p.pop_clip();
        p.v_scrollbar(RectF { x: area.x + area.w - 8.0, y: view.y, w: 4.0, h: view.h - 6.0 }, self.scroll, total + 20.0);
        hits.retain(|(r, h)| matches!(h, Hit::Nav(_)) || (r.y + r.h > view.y && r.y < view.y + view.h));
    }

    /// The island as it will look: closed and open, in the current theme.
    fn draw_preview(&self, p: &mut Painter, r: RectF) {
        p.glass_card(r, 16.0);
        let theme = self.cfg.active_theme();
        p.glow_in_round_rect(r, 16.0, r.x + r.w * 0.28, r.y + r.h * 0.5, r.h * 0.9, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x26));
        p.glow_in_round_rect(r, 16.0, r.x + r.w * 0.78, r.y + r.h * 0.45, r.h * 0.95, Rgba(0x7C, 0x4D, 0xFF, 0x24));
        let isl = &self.cfg.island;
        let fill = Rgba(theme.tint.0, theme.tint.1, theme.tint.2, theme.tint.3.max(0xC6));
        let cw = isl.collapsed_w.min(r.w / 2.0 - 44.0);
        let closed = RectF { x: r.x + r.w * 0.25 - cw / 2.0, y: r.y + r.h / 2.0 - isl.collapsed_h / 2.0, w: cw, h: isl.collapsed_h };
        let c_rad = isl.radius_collapsed.min(closed.h / 2.0);
        p.round_rect(closed, c_rad, fill);
        p.stroke_round_rect_fresnel(closed.inset(0.5), (c_rad - 0.5).max(0.0), 1.0, 0.95);
        p.text("12:30", RectF { x: closed.x + 14.0, w: closed.w - 38.0, ..closed }, &TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() });
        p.circle(closed.x + closed.w - 16.0, closed.y + closed.h / 2.0, 3.5, theme.accent);

        let k = (r.h - 24.0) / isl.expanded_h;
        let open = RectF { w: isl.expanded_w * k, h: isl.expanded_h * k, x: r.x + r.w * 0.72 - isl.expanded_w * k / 2.0, y: r.y + 12.0 };
        p.round_rect(open, isl.radius_expanded * k, fill);
        p.stroke_round_rect_fresnel(open.inset(0.5), (isl.radius_expanded * k - 0.5).max(0.0), 1.0, 0.95);
        let st = TextStyle { size: 10.5, weight: 600, align: Align::Center, ..TextStyle::default() };
        p.text("Nhạc · Agent · Nhớ tạm", RectF { y: open.y + 10.0, h: 16.0, ..open }, &TextStyle { color: theme.text, ..st });
        p.progress(RectF { x: open.x + 18.0, y: open.y + open.h - 20.0, w: (open.w - 36.0).max(16.0), h: 4.5 }, 0.62, theme.accent);
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, i: usize, row: &Row, hits: &mut Vec<(RectF, Hit)>) {
        let fg = p.theme.text;
        let sub = p.theme.subtext;
        p.glass_card(r, 13.0);
        let label = TextStyle { size: 13.0, weight: 600, color: fg, ..TextStyle::default() };
        let has_desc = !row.desc.is_empty();
        let ly = if has_desc { r.y + 12.0 } else { r.y + (TOP_ROW_H - 20.0) / 2.0 };
        p.text(row.label, RectF { x: r.x + 20.0, y: ly, w: r.w * 0.54, h: 20.0 }, &label);
        if has_desc {
            let d = TextStyle { size: 11.5, color: sub, ..TextStyle::default() };
            p.text(row.desc, RectF { x: r.x + 20.0, y: r.y + 33.0, w: r.w * 0.54, h: 18.0 }, &d);
        }
        let cy = r.y + if has_desc { 32.0 } else { TOP_ROW_H / 2.0 };
        let right = r.x + r.w - 20.0;
        match &row.control {
            Control::Toggle { table, key, get } => {
                let on = get(&self.cfg);
                let t = switch(p, right, cy, on);
                hits.push((t, Hit::Toggle(table, key, !on)));
            }
            Control::Panel(name) => {
                let on = self.cfg.panels.iter().any(|p| p == name);
                let t = switch(p, right, cy, on);
                hits.push((t, Hit::Panel(name, !on)));
            }
            Control::Choice { table, key, options, get } => {
                let cur = get(&self.cfg);
                let mut x = right - options.iter().map(|(_, l)| seg_w(l)).sum::<f32>() - 6.0;
                let bg = RectF { x: x - 3.0, y: cy - 16.0, w: right - x + 3.0, h: 32.0 };
                p.round_rect(bg, 16.0, Rgba(fg.0, fg.1, fg.2, 0x0C));
                p.stroke_round_rect_fresnel(bg.inset(0.5), 15.5, 1.0, 0.72);
                for (v, l) in options.iter() {
                    let s = RectF { x, y: cy - 13.0, w: seg_w(l), h: 26.0 };
                    let on = *v == cur;
                    if on {
                        p.round_rect(s, 13.0, Rgba(fg.0, fg.1, fg.2, 0x24));
                        p.stroke_round_rect_fresnel(s.inset(0.5), 12.5, 1.0, 0.9);
                    }
                    let st = TextStyle { size: 12.0, weight: if on { 600 } else { 400 }, color: if on { fg } else { sub }, align: Align::Center, ..TextStyle::default() };
                    p.text(l, s, &st);
                    hits.push((s, Hit::Choice(table, key, v)));
                    x += s.w;
                }
            }
            Control::Slider { min, max, step, unit, get, .. } => {
                let v = match self.drag {
                    Some((di, _, dv)) if di == i => dv,
                    _ => get(&self.cfg),
                };
                let track = RectF { x: right - 230.0, y: cy - 10.0, w: 230.0, h: 20.0 };
                p.slider(track, (v - min) / (max - min), p.theme.accent);
                let st = TextStyle { size: 12.0, color: faint(0xC8), align: Align::Right, mono: true, ..TextStyle::default() };
                p.text(&format!("{}{unit}", slider_toml(v, *step)), RectF { x: track.x - 92.0, y: cy - 9.0, w: 80.0, h: 18.0 }, &st);
                hits.push((RectF { x: track.x - 8.0, w: track.w + 16.0, ..track }, Hit::Slider(i, track)));
            }
            Control::Themes => self.draw_themes(p, r, hits),
            Control::Muted => self.draw_muted(p, r, hits),
            Control::DataFolder => draw_data(p, r, hits, self.status.as_ref()),
            Control::About => draw_about(p, r, hits, self.update_status.as_ref()),
        }
    }

    fn draw_themes(&self, p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>) {
        let in_row = themes_in_row(r.w);
        for (i, name) in self.cfg.theme_names().into_iter().enumerate() {
            let Some(t) = self.cfg.themes.get(name) else { continue };
            let x = r.x + 20.0 + (i % in_row) as f32 * (CARD_W + CARD_GAP);
            let card = RectF { x, y: r.y + 60.0 + (i / in_row) as f32 * CARD_STEP, w: CARD_W, h: 62.0 };
            let selected = *name == self.cfg.theme;
            if selected {
                p.round_rect(RectF { x: card.x - 2.5, y: card.y - 2.5, w: card.w + 5.0, h: card.h + 5.0 }, 13.5, p.theme.accent);
            }
            let fill = Rgba(t.tint.0, t.tint.1, t.tint.2, t.tint.3.max(0xD0));
            p.round_rect(card, 11.0, fill);
            p.stroke_round_rect_fresnel(card.inset(0.5), 10.5, 1.0, if selected { 1.0 } else { 0.8 });
            p.round_rect(RectF { x: card.x + 14.0, y: card.y + 14.0, w: 44.0, h: 10.0 }, 5.0, Rgba(t.text.0, t.text.1, t.text.2, 0xE0));
            p.circle(card.x + card.w - 18.0, card.y + 19.0, 5.0, t.accent);
            let st = TextStyle { size: 12.0, weight: 600, color: t.text, ..TextStyle::default() };
            p.text(&theme_label(name), RectF { x: card.x + 14.0, y: card.y + 34.0, w: card.w - 20.0, h: 18.0 }, &st);
            hits.push((card, Hit::Theme(name.to_string())));
        }
    }

    fn draw_muted(&self, p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>) {
        let muted = &self.cfg.notifications.muted_apps;
        let y = r.y + 58.0;
        if muted.is_empty() {
            let st = TextStyle { size: 12.0, color: faint(0x80), ..TextStyle::default() };
            p.text("Chưa có. Bấm nút tắt chuông trên thông báo để tắt tiếng ứng dụng đó.", RectF { x: r.x + 18.0, y, w: r.w - 36.0, h: 20.0 }, &st);
            return;
        }
        let mut x = r.x + 18.0;
        for app in muted {
            let w = 34.0 + app.chars().count() as f32 * 7.0;
            let chip = RectF { x, y, w, h: 26.0 };
            p.round_rect(chip, 13.0, faint(0x18));
            let st = TextStyle { size: 12.0, color: WHITE, ..TextStyle::default() };
            p.text(app, RectF { x: chip.x + 12.0, w: chip.w - 30.0, ..chip }, &st);
            let x_btn = RectF { x: chip.x + chip.w - 24.0, w: 22.0, ..chip };
            p.icon('\u{E711}', x_btn, 9.0, faint(0xC0));
            hits.push((x_btn, Hit::Unmute(app.clone())));
            x += w + 8.0;
        }
    }

    fn on_down(&mut self, (x, y): (f32, f32)) {
        let Some((_, hit)) = self.hits.iter().rev().find(|(r, _)| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h).cloned() else {
            return;
        };
        match hit {
            Hit::Nav(i) => {
                self.page = i;
                self.search.clear();
                self.scroll = 0.0;
                self.status = None;
            }
            Hit::Toggle(t, k, on) => self.write(t, k, &on.to_string()),
            Hit::Choice(t, k, v) => self.write(t, k, &toml_string(v)),
            Hit::Panel(name, on) => {
                let list = toggle_panel(&self.cfg.panels, name, on);
                if list.is_empty() {
                    return; // At least one tab stays.
                }
                self.write_all("", &[("panels", &toml_array(&list)), ("panels_version", &config::PANELS_VERSION.to_string())]);
            }
            Hit::Theme(name) => self.write("", "theme", &toml_string(&name)),
            Hit::Unmute(app) => {
                let list: Vec<String> = self.cfg.notifications.muted_apps.iter().filter(|a| **a != app).cloned().collect();
                self.write("notifications", "muted_apps", &toml_array(&list));
            }
            Hit::OpenData => shell_open(&config::data_dir().to_string_lossy()),
            Hit::OpenConfig => shell_open(&config::config_path().to_string_lossy()),
            Hit::ExportConfig => {
                if let Some(path) = pick_save_toml(self.hwnd) {
                    self.status = Some(match super::edit::export_config(&path) {
                        Ok(()) => ("Đã xuất cài đặt thành công".into(), false),
                        Err(e) => (format!("Xuất thất bại: {e}"), true),
                    });
                }
            }
            Hit::ImportConfig => {
                if let Some(path) = pick_open_toml(self.hwnd) {
                    self.status = Some(match super::edit::import_config_report(&path) {
                        Ok((cfg, msg)) => {
                            self.cfg = cfg;
                            (msg, false)
                        }
                        Err(e) => (format!("Tệp không hợp lệ: {e}"), true),
                    });
                }
            }
            Hit::Update => {
                let hwnd_raw = self.hwnd.0 as isize;
                crate::setup::updater::start_manual_update(move |msg, is_err| {
                    if let Ok(mut slot) = UPDATE_STATUS.lock() {
                        *slot = Some((msg, is_err));
                    }
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_UPDATE_STATUS, WPARAM(0), LPARAM(0));
                    }
                });
            }
            Hit::Project => shell_open("https://github.com/viettrieukhanh/Vellun"),
            Hit::Slider(i, track) => {
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.drag = Some((i, track, 0.0));
                self.on_drag(x);
                return;
            }
        }
        self.redraw();
    }

    fn slider_of(&self, i: usize) -> Option<(&'static str, &'static str, f32, f32, f32)> {
        match self.pages[self.page].rows.get(i)?.control {
            Control::Slider { table, key, min, max, step, .. } => Some((table, key, min, max, step)),
            _ => None,
        }
    }

    fn on_drag(&mut self, x: f32) {
        let Some((i, track, _)) = self.drag else { return };
        let Some((_, _, min, max, step)) = self.slider_of(i) else { return };
        let v = slider_value((x - track.x) / track.w, min, max, step);
        self.drag = Some((i, track, v));
        self.redraw();
    }

    fn on_drag_end(&mut self) {
        unsafe {
            let _ = ReleaseCapture();
        }
        let Some((i, _, v)) = self.drag.take() else { return };
        if let Some((t, k, _, _, step)) = self.slider_of(i) {
            self.write(t, k, &slider_toml(v, step));
        }
        self.redraw();
    }

    /// Sets one key in config.toml (the island reloads it by itself).
    fn write(&mut self, table: &str, key: &str, value: &str) {
        self.write_all(table, &[(key, value)]);
    }

    fn write_all(&mut self, table: &str, keys: &[(&str, &str)]) {
        match super::edit::save_keys(table, keys) {
            Ok(c) => self.cfg = c,
            Err(e) => log::debug(&format!("settings: {e}")),
        }
    }
}

/// The top part of a row (where label and control sit) for rows without a description.
const TOP_ROW_H: f32 = 52.0;

/// Theme cards.
const CARD_W: f32 = 104.0;
const CARD_GAP: f32 = 14.0;
const CARD_STEP: f32 = 76.0;

/// How many fit side by side in a row this wide.
fn themes_in_row(w: f32) -> usize {
    ((w - 36.0 + CARD_GAP) / (CARD_W + CARD_GAP)).max(1.0) as usize
}

fn row_height(r: &Row, w: f32, themes: usize) -> f32 {
    match r.control {
        Control::Themes => 62.0 + themes.div_ceil(themes_in_row(w)) as f32 * CARD_STEP,
        Control::Muted => 98.0,
        Control::DataFolder => 212.0,
        Control::About => 150.0,
        _ if r.desc.is_empty() => TOP_ROW_H,
        _ => 64.0,
    }
}

fn seg_w(label: &str) -> f32 {
    26.0 + label.chars().count() as f32 * 6.8
}

/// An on/off Liquid Glass switch with its right edge at `right`; returns its rect.
pub fn switch(p: &mut Painter, right: f32, cy: f32, on: bool) -> RectF {
    let t = RectF { x: right - 44.0, y: cy - 12.0, w: 44.0, h: 24.0 };
    if on {
        p.glow(t.x + t.w * 0.5, cy, 20.0, Rgba(p.theme.accent.0, p.theme.accent.1, p.theme.accent.2, 0x2A));
        p.round_rect(t, 12.0, p.theme.accent);
        p.stroke_round_rect_fresnel(t.inset(0.5), 11.5, 1.0, 0.7);
    } else {
        p.round_rect(t, 12.0, faint(0x20));
        p.stroke_round_rect_fresnel(t.inset(0.5), 11.5, 1.0, 0.65);
    }
    let kx = if on { t.x + t.w - 12.0 } else { t.x + 12.0 };
    p.circle(kx, cy, 8.5, if on { WHITE } else { faint(0xDD) });
    t
}

/// With Windows' transparency off there is no acrylic: paint a deep
/// background with soft colour glows so the frosted cards still read as glass.
pub fn aurora(p: &mut Painter, w: f32, h: f32) {
    p.round_rect(RectF { x: 0.0, y: 0.0, w, h }, 0.0, Rgba(0x0E, 0x0E, 0x14, 0xFF));
    let a = p.theme.accent;
    for (cx, cy, r, c) in [
        (w * 0.85, h * 0.10, h * 0.70, Rgba(a.0, a.1, a.2, 0x40)),
        (w * 0.30, h * 1.00, h * 0.80, Rgba(0x8A, 0x3F, 0xFC, 0x55)),
        (w * 0.02, h * 0.15, h * 0.45, Rgba(0xFF, 0x3D, 0x9A, 0x38)),
    ] {
        p.glow(cx, cy, r, c);
    }
}

fn draw_data(p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>, status: Option<&(String, bool)>) {
    let mono = TextStyle { size: 12.0, color: faint(0xD8), mono: true, ..TextStyle::default() };
    let dir = config::data_dir();
    p.text(&dir.to_string_lossy(), RectF { x: r.x + 20.0, y: r.y + 58.0, w: r.w - 40.0, h: 18.0 }, &mono);
    draw_buttons(p, r.x + 20.0, r.y + 86.0, [("Mở thư mục dữ liệu", Hit::OpenData), ("Mở tệp cấu hình", Hit::OpenConfig)], hits);
    draw_buttons(p, r.x + 20.0, r.y + 124.0, [("Xuất cài đặt", Hit::ExportConfig), ("Áp dụng cài đặt", Hit::ImportConfig)], hits);
    let ident = if crate::notifications::listener::has_package_identity() { "đã thiết lập" } else { "chưa thiết lập: xem thẻ Thông báo" };
    let st = TextStyle { size: 11.5, color: faint(0x88), ..TextStyle::default() };
    p.text(&format!("Thông báo: {ident}"), RectF { x: r.x + 20.0, y: r.y + 162.0, w: r.w - 40.0, h: 18.0 }, &st);
    if let Some((msg, is_err)) = status {
        let color = if *is_err { Rgba(0xFF, 0x6B, 0x6B, 0xFF) } else { p.theme.accent };
        let msg_st = TextStyle { size: 11.5, weight: 600, color, ..TextStyle::default() };
        p.text(msg, RectF { x: r.x + 20.0, y: r.y + 184.0, w: r.w - 40.0, h: 18.0 }, &msg_st);
    }
}

fn pick_save_toml(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST).ok()?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("Cấu hình TOML"), pszSpec: w!("*.toml") },
            COMDLG_FILTERSPEC { pszName: w!("Tất cả tệp"), pszSpec: w!("*.*") },
        ];
        dialog.SetFileTypes(&filters).ok()?;
        dialog.SetDefaultExtension(w!("toml")).ok()?;
        dialog.SetFileName(w!("Vellun-config.toml")).ok()?;
        dialog.SetTitle(w!("Xuất cài đặt")).ok()?;
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(pw.to_string().ok()?);
        CoTaskMemFree(Some(pw.0.cast()));
        Some(path)
    }
}

fn pick_open_toml(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST).ok()?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("Cấu hình TOML"), pszSpec: w!("*.toml") },
            COMDLG_FILTERSPEC { pszName: w!("Tất cả tệp"), pszSpec: w!("*.*") },
        ];
        dialog.SetFileTypes(&filters).ok()?;
        dialog.SetTitle(w!("Áp dụng cài đặt")).ok()?;
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(pw.to_string().ok()?);
        CoTaskMemFree(Some(pw.0.cast()));
        Some(path)
    }
}

fn draw_buttons<const N: usize>(p: &mut Painter, mut x: f32, y: f32, all: [(&str, Hit); N], hits: &mut Vec<(RectF, Hit)>) {
    for (label, hit) in all {
        let b = button(p, x, y, label);
        hits.push((b, hit));
        x += b.w + 10.0;
    }
}

/// A Liquid Glass pill button at (`x`, `y`); returns where it is.
fn button(p: &mut Painter, x: f32, y: f32, label: &str) -> RectF {
    let b = RectF { x, y, w: 28.0 + label.chars().count() as f32 * 6.8, h: 31.0 };
    p.round_rect(b, 15.5, faint(0x16));
    p.stroke_round_rect_fresnel(b.inset(0.5), 15.0, 1.0, 0.85);
    let st = TextStyle { size: 12.0, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() };
    p.text(label, b, &st);
    b
}

fn draw_about(p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>, status: Option<&(String, bool)>) {
    let st = TextStyle { size: 12.0, weight: 600, color: WHITE, ..TextStyle::default() };
    let sub = TextStyle { size: 11.0, color: faint(0x9E), ..TextStyle::default() };
    let line = format!("Vellun · Phiên bản {}", env!("CARGO_PKG_VERSION"));
    p.text(&line, RectF { x: r.x + 20.0, y: r.y + 38.0, w: r.w - 40.0, h: 18.0 }, &st);
    p.text(
        "Copyright © 2026 Rover1218 (PixelPerch) & viettrieukhanh (Vellun) · Lấy cảm hứng từ Smooth",
        RectF { x: r.x + 20.0, y: r.y + 56.0, w: r.w - 40.0, h: 16.0 },
        &sub,
    );
    draw_buttons(p, r.x + 20.0, r.y + 82.0, [("Cập nhật", Hit::Update), ("Trang dự án", Hit::Project)], hits);
    if let Some((msg, is_err)) = status {
        let color = if *is_err { Rgba(0xFF, 0x6B, 0x6B, 0xFF) } else { p.theme.accent };
        let msg_st = TextStyle { size: 11.5, weight: 600, color, ..TextStyle::default() };
        p.text(msg, RectF { x: r.x + 20.0, y: r.y + 118.0, w: r.w - 40.0, h: 18.0 }, &msg_st);
    }
}

fn theme_label(name: &str) -> String {
    match name {
        "wallpaper" => "Hình nền".into(),
        "glass" => "Kính mờ".into(),
        "black" => "Đen".into(),
        "graphite" => "Than chì".into(),
        "light" => "Sáng".into(),
        "ocean" => "Đại dương".into(),
        "forest" => "Rừng xanh".into(),
        "sunset" => "Hoàng hôn".into(),
        "rose" => "Hồng".into(),
        "violet" => "Tím".into(),
        _ => capitalise(name),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn read_config() -> Config {
    let text = std::fs::read_to_string(config::config_path()).unwrap_or_default();
    config::parse(&text).unwrap_or_default()
}

fn shell_open(path: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL);
    }
}
