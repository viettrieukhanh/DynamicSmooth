//! The compositor visual tree for the island.
//!
//! ```text
//! root (ContainerVisual, window-sized)
//! └── island (ContainerVisual, rounded geometric clip)
//!     ├── backdrop (SpriteVisual: host-backdrop blur, or solid colour)
//!     ├── tint     (SpriteVisual: theme tint colour over the blur)
//!     ├── hl_layer (ContainerVisual, pinned to the window like content)
//!     │   └── hl   (SpriteVisual: rounded hover highlight; taskbar)
//!     └── content  (SpriteVisual: D2D drawing surface)
//! └── shoulders (two corner pieces for the hanging notch; see shoulder.rs)
//! ```
//!
//! Size, offset and corner radius are animated by the compositor itself
//! (spring animations), so the app does no per-frame work.

use std::collections::{HashMap, VecDeque};
use std::sync::Once;
use std::time::Instant;

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::{IReference, TimeSpan, TypedEventHandler};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionBatchTypes, CompositionBrush, CompositionDrawingSurface, CompositionGeometry,
    CompositionNineGridBrush, CompositionPropertySet, CompositionRoundedRectangleGeometry, CompositionShape,
    CompositionSpriteShape, CompositionStretch, Compositor, ContainerVisual, ShapeVisual, SpriteVisual,
    Vector2KeyFrameAnimation, Vector3KeyFrameAnimation,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, LWA_ALPHA, PostMessageW, RegisterClassExW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos,
    ShowWindow, WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{HSTRING, Interface, Result, w};

use crate::config::{Backdrop, MotionStyle, Rgba, Theme};
use crate::events::WM_APP_ANIM_DONE;
use crate::layout::{RectF, RectI};
use crate::render::device::RenderDevice;
use crate::render::motion::{Animated, Motion, Spring};
use crate::render::shoulder::{Edge, Shoulders, body_clip};
use crate::ui::painter::is_light_theme;

/// Light-weight backdrop window sitting behind floating glass islands to render
/// a soft 2-tier GPU `CompositionNineGridBrush` drop shadow without clipping.
struct ShadowHost {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    dev: RenderDevice,
    brushes: HashMap<u32, CompositionNineGridBrush>,
    cur: [u32; 3],
    s1: SpriteVisual,
    s2: SpriteVisual,
    s3: SpriteVisual,
    reach: f32,
    drop_y: f32,
    origin: (i32, i32),
    main_origin: (i32, i32),
    scale: f32,
    dark: bool,
    visible: bool,
}

impl ShadowHost {
    fn create(dev: &RenderDevice, scale: f32, dark: bool) -> Result<Self> {
        unsafe extern "system" fn shadow_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> windows::Win32::Foundation::LRESULT {
            if msg == WM_NCHITTEST {
                return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        static ONCE: Once = Once::new();
        let cls = w!("PixelPerchShadow");
        ONCE.call_once(|| unsafe {
            if let Ok(inst) = GetModuleHandleW(None) {
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(shadow_wndproc),
                    hInstance: inst.into(),
                    lpszClassName: cls,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            }
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP,
                cls,
                w!("PixelPerch shadow"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)? };
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        target.SetRoot(&root)?;

        let reach = (26.0 * scale).round().max(8.0);
        let drop_y = (reach * 0.15).round();
        let s1 = c.CreateSpriteVisual()?;
        s1.SetIsVisible(false)?;
        let s2 = c.CreateSpriteVisual()?;
        s2.SetIsVisible(false)?;
        let s3 = c.CreateSpriteVisual()?;
        s3.SetIsVisible(false)?;
        let kids = root.Children()?;
        kids.InsertAtTop(&s1)?;
        kids.InsertAtTop(&s2)?;
        kids.InsertAtTop(&s3)?;

        Ok(Self {
            hwnd,
            _target: target,
            root,
            dev: dev.clone(),
            brushes: HashMap::new(),
            cur: [0; 3],
            s1,
            s2,
            s3,
            reach,
            drop_y,
            origin: (0, 0),
            main_origin: (0, 0),
            scale,
            dark,
            visible: false,
        })
    }

    fn ensure_brush(&mut self, slot: usize, size: Vector2, radius: f32) -> Result<()> {
        let key = radius.min(size.x * 0.5).min(size.y * 0.5).round().max(4.0) as u32;
        if self.cur[slot] == key {
            return Ok(());
        }
        if !self.brushes.contains_key(&key) {
            if self.brushes.len() >= 16 {
                self.brushes.clear();
            }
            let (nine, reach, drop_y) = self.dev.shadow_brush(self.scale, key as f32, self.dark)?;
            self.reach = reach;
            self.drop_y = drop_y;
            self.brushes.insert(key, nine);
        }
        let brush = &self.brushes[&key];
        match slot {
            0 => self.s1.SetBrush(brush)?,
            1 => self.s2.SetBrush(brush)?,
            _ => self.s3.SetBrush(brush)?,
        }
        self.cur[slot] = key;
        Ok(())
    }

    fn set_theme(&mut self, dark: bool) -> Result<()> {
        if self.dark == dark {
            return Ok(());
        }
        self.dark = dark;
        self.brushes.clear();
        for slot in 0..3 {
            let key = self.cur[slot];
            if key != 0 {
                if !self.brushes.contains_key(&key) {
                    let (nine, reach, drop_y) = self.dev.shadow_brush(self.scale, key as f32, dark)?;
                    self.reach = reach;
                    self.drop_y = drop_y;
                    self.brushes.insert(key, nine);
                }
                let brush = &self.brushes[&key];
                match slot {
                    0 => self.s1.SetBrush(brush)?,
                    1 => self.s2.SetBrush(brush)?,
                    _ => self.s3.SetBrush(brush)?,
                }
            }
        }
        Ok(())
    }

    fn sprite_geom(&self, size: Vector2, offset: Vector2) -> (Vector2, Vector3) {
        let r = self.reach;
        let dx = (self.main_origin.0 - self.origin.0) as f32;
        let dy = (self.main_origin.1 - self.origin.1) as f32;
        (
            Vector2 { x: size.x + 2.0 * r, y: size.y + 2.0 * r },
            Vector3 { x: offset.x + dx - r, y: offset.y + dy - r + self.drop_y, z: 0.0 },
        )
    }
}

pub struct IslandVisual {
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    island: ContainerVisual,
    geometry: CompositionRoundedRectangleGeometry,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    rim: ShapeVisual,
    rim_shape: CompositionSpriteShape,
    island2: ContainerVisual,
    geometry2: CompositionRoundedRectangleGeometry,
    backdrop2: SpriteVisual,
    tint2: SpriteVisual,
    rim2: ShapeVisual,
    rim_shape2: CompositionSpriteShape,
    island3: ContainerVisual,
    geometry3: CompositionRoundedRectangleGeometry,
    backdrop3: SpriteVisual,
    tint3: SpriteVisual,
    rim3: ShapeVisual,
    rim_shape3: CompositionSpriteShape,
    multi: bool,
    hl_layer: ContainerVisual,
    content: SpriteVisual,
    /// The glass highlight under the hovered taskbar icon.
    hl: SpriteVisual,
    hl_geo: CompositionRoundedRectangleGeometry,
    hl_on: bool,
    blooms: VecDeque<ContainerVisual>,
    surface: CompositionDrawingSurface,
    /// Equaliser bars shown on the closed island while music plays; animated
    /// by the compositor so the app does no per-frame work.
    bars: ContainerVisual,
    bar_sprites: Vec<SpriteVisual>,
    bars_on: bool,
    hwnd: isize,
    dev_compositor: windows::UI::Composition::Compositor,
    shoulders: Shoulders,
    /// `at`: where the content's corner is in the window. The content stays
    /// there while the island's offset springs.
    anchor: CompositionPropertySet,
    /// The content is drawn from the island's corner (see
    /// `content_from_island`), not the window's.
    content_from_island: bool,
    /// Where the content goes once a shrink has settled (`settle_content`):
    /// it stays put while it fades out.
    content_after: Option<Vector3>,
    /// The island's size as last set.
    shape_size: Vector2,
    motion: Motion,
    anim1: [Animated; 5],
    anim2: [Animated; 5],
    anim3: [Animated; 5],
    lifted: f32,
    pressed: bool,
    shadow: Option<ShadowHost>,
}

fn color(c: Rgba) -> Color {
    Color { A: c.3, R: c.0, G: c.1, B: c.2 }
}

/// The hover highlight's fade in and out.
const HIGHLIGHT_FADE_MS: i64 = 120;
/// A popup's entrance: it grows from this scale while fading in, and leaves
/// shrinking back to it while fading out (ms).
const POP_SCALE: f32 = 0.92;
const POP_IN_MS: i64 = 140;
const POP_OUT_MS: i64 = 120;
/// The shortest an animation can be.
const AT_ONCE: TimeSpan = TimeSpan { duration: 10_000 };
/// A sliding dock's fade.
const SLIDE_FADE_MS: i64 = 200;

/// Puts a property somewhere at once. Setting it plainly is ignored while a
/// spring still moves it, even after `StopAnimation`: it stays wherever the
/// spring had taken it. An animation that stands still takes over for sure,
/// but a spring started at once after it starts from the plain value: set
/// both.
fn at_once2(c: &Compositor, v: Vector2) -> Result<Vector2KeyFrameAnimation> {
    let a = c.CreateVector2KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

fn at_once3(c: &Compositor, v: Vector3) -> Result<Vector3KeyFrameAnimation> {
    let a = c.CreateVector3KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

fn spring2(
    c: &Compositor,
    s: Spring,
    v: Vector2,
    vel: Vector2,
) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    let a = c.CreateSpringVector2Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetInitialVelocity(vel)?;
    a.SetDampingRatio(s.zeta)?;
    a.SetPeriod(TimeSpan { duration: s.period_100ns() })?;
    Ok(a)
}

fn spring3(
    c: &Compositor,
    s: Spring,
    v: Vector3,
    vel: Vector3,
) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    let a = c.CreateSpringVector3Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetInitialVelocity(vel)?;
    a.SetDampingRatio(s.zeta)?;
    a.SetPeriod(TimeSpan { duration: s.period_100ns() })?;
    Ok(a)
}

fn make_rim(c: &Compositor, target: &CompositionRoundedRectangleGeometry) -> Result<(ShapeVisual, CompositionSpriteShape)> {
    let sv = c.CreateShapeVisual()?;
    sv.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
    let geo = c.CreateRoundedRectangleGeometry()?;
    let bind = |prop: &str, expr: &str| -> Result<()> {
        let anim = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
        anim.SetReferenceParameter(&HSTRING::from("g"), target)?;
        geo.StartAnimation(&HSTRING::from(prop), &anim)
    };
    bind("Size", "Vector2(Max(g.Size.X - 1.0, 0.0), Max(g.Size.Y - 1.0, 0.0))")?;
    bind("Offset", "Vector2(g.Offset.X + 0.5, g.Offset.Y + 0.5)")?;
    bind("CornerRadius", "Vector2(Max(g.CornerRadius.X - 0.5, 0.0), Max(g.CornerRadius.Y - 0.5, 0.0))")?;
    let base_geo: CompositionGeometry = geo.cast()?;
    let shape = c.CreateSpriteShapeWithGeometry(&base_geo)?;
    shape.SetStrokeThickness(1.0)?;
    let comp_shape: CompositionShape = shape.clone().cast()?;
    sv.Shapes()?.Append(&comp_shape)?;
    Ok((sv, shape))
}

fn fade(c: &windows::UI::Composition::Compositor, pace: f32, to: f32, ms: i64) -> Result<windows::UI::Composition::ScalarKeyFrameAnimation> {
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(1.0, to)?;
    a.SetDuration(TimeSpan { duration: (ms as f32 * pace) as i64 * 10_000 })?;
    Ok(a)
}

impl IslandVisual {
    pub fn new(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, true)
    }

    /// Drawn beneath what Windows itself puts on the window (live previews
    /// of other windows).
    pub fn beneath(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, false)
    }

    fn build(dev: &RenderDevice, hwnd: HWND, topmost: bool) -> Result<Self> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, topmost)? };

        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        target.SetRoot(&root)?;

        let island = c.CreateContainerVisual()?;
        let geometry = c.CreateRoundedRectangleGeometry()?;
        let clip = c.CreateGeometricClipWithGeometry(&geometry)?;
        island.SetClip(&clip)?;
        root.Children()?.InsertAtTop(&island)?;

        let island2 = c.CreateContainerVisual()?;
        let geometry2 = c.CreateRoundedRectangleGeometry()?;
        let clip2 = c.CreateGeometricClipWithGeometry(&geometry2)?;
        island2.SetClip(&clip2)?;
        island2.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&island2)?;

        let island3 = c.CreateContainerVisual()?;
        let geometry3 = c.CreateRoundedRectangleGeometry()?;
        let clip3 = c.CreateGeometricClipWithGeometry(&geometry3)?;
        island3.SetClip(&clip3)?;
        island3.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&island3)?;

        let full = Vector2 { x: 1.0, y: 1.0 };
        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(full)?;
        let tint = c.CreateSpriteVisual()?;
        tint.SetRelativeSizeAdjustment(full)?;
        let backdrop2 = c.CreateSpriteVisual()?;
        backdrop2.SetRelativeSizeAdjustment(full)?;
        let tint2 = c.CreateSpriteVisual()?;
        tint2.SetRelativeSizeAdjustment(full)?;
        let backdrop3 = c.CreateSpriteVisual()?;
        backdrop3.SetRelativeSizeAdjustment(full)?;
        let tint3 = c.CreateSpriteVisual()?;
        tint3.SetRelativeSizeAdjustment(full)?;
        let (rim, rim_shape) = make_rim(c, &geometry)?;
        let (rim2, rim_shape2) = make_rim(c, &geometry2)?;
        let (rim3, rim_shape3) = make_rim(c, &geometry3)?;
        let kids2 = island2.Children()?;
        kids2.InsertAtTop(&backdrop2)?;
        kids2.InsertAtTop(&tint2)?;
        kids2.InsertAtTop(&rim2)?;
        let kids3 = island3.Children()?;
        kids3.InsertAtTop(&backdrop3)?;
        kids3.InsertAtTop(&tint3)?;
        kids3.InsertAtTop(&rim3)?;
        let content = c.CreateSpriteVisual()?;
        let hl_layer = c.CreateContainerVisual()?;
        let hl = c.CreateSpriteVisual()?;
        hl.SetOpacity(0.0)?;
        let hl_geo = c.CreateRoundedRectangleGeometry()?;
        hl.SetClip(&c.CreateGeometricClipWithGeometry(&hl_geo)?)?;
        // The clip follows the highlight's (animated) size.
        let follow = c.CreateExpressionAnimationWithExpression(&HSTRING::from("hl.Size"))?;
        follow.SetReferenceParameter(&HSTRING::from("hl"), &hl)?;
        hl_geo.StartAnimation(&HSTRING::from("Size"), &follow)?;
        hl_layer.Children()?.InsertAtTop(&hl)?;
        let kids = island.Children()?;
        kids.InsertAtTop(&backdrop)?;
        kids.InsertAtTop(&tint)?;
        kids.InsertAtTop(&hl_layer)?;
        kids.InsertAtTop(&content)?;
        kids.InsertAtTop(&rim)?;
        let bars = c.CreateContainerVisual()?;
        bars.SetIsVisible(false)?;
        kids.InsertAtTop(&bars)?;

        let surface = dev.create_surface(1.0, 1.0)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        content.SetBrush(&brush)?;

        // Keep the content where the island is going while the island's
        // offset animates, so the clip reveals/hides it instead of sliding it.
        let shoulders = Shoulders::new(c, &dev.d2d_factory, &root, &island)?;
        let anchor = c.CreatePropertySet()?;
        anchor.InsertVector3(&HSTRING::from("at"), Vector3::default())?;
        let pin = c.CreateExpressionAnimationWithExpression(&HSTRING::from("anchor.at - island.Offset"))?;
        pin.SetReferenceParameter(&HSTRING::from("island"), &island)?;
        pin.SetReferenceParameter(&HSTRING::from("anchor"), &anchor)?;
        content.StartAnimation(&HSTRING::from("Offset"), &pin)?;
        hl_layer.StartAnimation(&HSTRING::from("Offset"), &pin)?;

        Ok(Self {
            _target: target,
            root,
            island,
            geometry,
            backdrop,
            tint,
            rim,
            rim_shape,
            island2,
            geometry2,
            backdrop2,
            tint2,
            rim2,
            rim_shape2,
            island3,
            geometry3,
            backdrop3,
            tint3,
            rim3,
            rim_shape3,
            multi: false,
            hl_layer,
            content,
            hl,
            hl_geo,
            hl_on: false,
            blooms: VecDeque::new(),
            surface,
            bars,
            bar_sprites: Vec::new(),
            bars_on: false,
            hwnd: hwnd.0 as isize,
            dev_compositor: c.clone(),
            shoulders,
            anchor,
            content_from_island: false,
            content_after: None,
            shape_size: Vector2 { x: 0.0, y: 0.0 },
            motion: Motion::default(),
            anim1: [Animated::new(0.0); 5],
            anim2: [Animated::new(0.0); 5],
            anim3: [Animated::new(0.0); 5],
            lifted: 0.0,
            pressed: false,
            shadow: None,
        })
    }

    /// Switches this visual into multi-island mode so `island` and `island2`
    /// render independent glass capsules while `hl_layer` and `content` sit
    /// above both in window coordinates.
    pub fn enable_multi_island(&mut self) -> Result<()> {
        if self.multi {
            return Ok(());
        }
        self.multi = true;
        self.content.StopAnimation(&HSTRING::from("Offset"))?;
        self.hl_layer.StopAnimation(&HSTRING::from("Offset"))?;
        self.content.SetOffset(Vector3::default())?;
        self.hl_layer.SetOffset(Vector3::default())?;
        let kids = self.island.Children()?;
        kids.Remove(&self.hl_layer)?;
        kids.Remove(&self.content)?;
        let root_kids = self.root.Children()?;
        root_kids.InsertAtTop(&self.hl_layer)?;
        root_kids.InsertAtTop(&self.content)?;
        Ok(())
    }

    /// Makes its animations take `pace` times as long (1 is the usual).
    /// The content is drawn from the island's own corner and goes where the
    /// island goes (the notch, whose window has room for every size). Others
    /// draw from the window's corner.
    pub fn content_from_island(&mut self) {
        self.content_from_island = true;
    }

    /// A shrink has settled: the content goes where the island now is.
    pub fn settle_content(&mut self) -> Result<()> {
        match self.content_after.take() {
            Some(at) => self.anchor.InsertVector3(&HSTRING::from("at"), at),
            None => Ok(()),
        }
    }

    pub fn set_pace(&mut self, pace: f32) {
        self.motion.pace = pace.clamp(0.25, 4.0);
    }

    pub fn set_motion_style(&mut self, style: MotionStyle) {
        self.motion.style = style;
    }

    pub fn enable_shadow(&mut self, dev: &RenderDevice, scale: f32, theme: &Theme) -> Result<()> {
        if self.shadow.is_some() {
            return Ok(());
        }
        let dark = !is_light_theme(theme);
        self.shadow = Some(ShadowHost::create(dev, scale, dark)?);
        Ok(())
    }

    pub fn shadow_reach_px(&self) -> i32 {
        self.shadow.as_ref().map_or(0, |s| (s.reach + s.drop_y).ceil() as i32)
    }

    pub fn sync_shadow(&mut self, main_rect: RectI, shadow_bounds: RectI, show: bool) -> Result<()> {
        let Some(sh) = &mut self.shadow else { return Ok(()) };
        sh.origin = (shadow_bounds.left, shadow_bounds.top);
        sh.main_origin = (main_rect.left, main_rect.top);
        sh.visible = show;
        unsafe {
            SetWindowPos(
                sh.hwnd,
                Some(HWND(self.hwnd as *mut _)),
                shadow_bounds.left,
                shadow_bounds.top,
                shadow_bounds.width(),
                shadow_bounds.height(),
                SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW },
            )?;
        }
        Ok(())
    }

    pub fn refresh_shadow_theme(&mut self, _dev: &RenderDevice, theme: &Theme) -> Result<()> {
        if let Some(sh) = &mut self.shadow {
            sh.set_theme(!is_light_theme(theme))?;
        }
        Ok(())
    }

    pub fn set_theme(&mut self, t: &Theme) -> Result<()> {
        let c = &self.dev_compositor;
        let light = is_light_theme(t);
        let rim_brush = c.CreateLinearGradientBrush()?;
        rim_brush.SetStartPoint(Vector2 { x: 0.0, y: 0.0 })?;
        rim_brush.SetEndPoint(Vector2 { x: 0.0, y: 1.0 })?;
        let mix_ch = |a: u8, b: u8, k: f32| (a as f32 + (b as f32 - a as f32) * k).round() as u8;
        let (r_top, r_bot) = if light {
            (Rgba(0xFF, 0xFF, 0xFF, 0xC8), Rgba(0x00, 0x00, 0x00, 0x20))
        } else {
            let rim_rgb = Rgba(mix_ch(0xFF, t.accent.0, 0.28), mix_ch(0xFF, t.accent.1, 0.28), mix_ch(0xFF, t.accent.2, 0.28), 0x4C);
            (rim_rgb, Rgba(rim_rgb.0, rim_rgb.1, rim_rgb.2, 0x16))
        };
        rim_brush.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(r_top))?)?;
        rim_brush.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(r_bot))?)?;
        let rim_comp: CompositionBrush = rim_brush.cast()?;
        self.rim_shape.SetStrokeBrush(&rim_comp)?;
        self.rim_shape2.SetStrokeBrush(&rim_comp)?;
        self.rim_shape3.SetStrokeBrush(&rim_comp)?;

        match t.backdrop {
            // Transparency effects off: Windows would paint the blur as a flat
            // colour, so show the desktop through a denser tint instead.
            Backdrop::Glass if !super::transparency_enabled() => {
                let tint: CompositionBrush = c.CreateColorBrushWithColor(color(super::glass_tint(t.tint, false)))?.cast()?;
                self.backdrop.SetBrush(None::<&CompositionBrush>)?;
                self.tint.SetBrush(&tint)?;
                self.backdrop2.SetBrush(None::<&CompositionBrush>)?;
                self.tint2.SetBrush(&tint)?;
                self.backdrop3.SetBrush(None::<&CompositionBrush>)?;
                self.tint3.SetBrush(&tint)?;
                self.shoulders.set_brushes(&tint, None)?;
            }
            Backdrop::Glass => {
                let back: CompositionBrush = c.CreateHostBackdropBrush()?.cast()?;
                let (top, bot) = if light {
                    (
                        Rgba(t.tint.0.saturating_add(4), t.tint.1.saturating_add(4), t.tint.2.saturating_add(4), t.tint.3),
                        Rgba(t.tint.0.saturating_sub(8), t.tint.1.saturating_sub(8), t.tint.2.saturating_sub(6), t.tint.3.saturating_add(12).min(248)),
                    )
                } else {
                    (
                        Rgba(t.tint.0.saturating_add(8), t.tint.1.saturating_add(8), t.tint.2.saturating_add(10), t.tint.3.saturating_sub(8)),
                        Rgba(t.tint.0.saturating_sub(5), t.tint.1.saturating_sub(5), t.tint.2.saturating_sub(4), t.tint.3.saturating_add(10).min(244)),
                    )
                };
                let grad = c.CreateLinearGradientBrush()?;
                grad.SetStartPoint(Vector2 { x: 0.0, y: 0.0 })?;
                grad.SetEndPoint(Vector2 { x: 0.0, y: 1.0 })?;
                grad.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(top))?)?;
                grad.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(bot))?)?;
                let tint: CompositionBrush = grad.cast()?;
                let solid_tint: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(&tint)?;
                self.backdrop2.SetBrush(&back)?;
                self.tint2.SetBrush(&tint)?;
                self.backdrop3.SetBrush(&back)?;
                self.tint3.SetBrush(&tint)?;
                self.shoulders.set_brushes(&back, Some(&solid_tint))?;
            }
            Backdrop::Solid => {
                let back: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(None::<&CompositionBrush>)?;
                self.backdrop2.SetBrush(&back)?;
                self.tint2.SetBrush(None::<&CompositionBrush>)?;
                self.backdrop3.SetBrush(&back)?;
                self.tint3.SetBrush(None::<&CompositionBrush>)?;
                self.shoulders.set_brushes(&back, None)?;
            }
        }
        Ok(())
    }

    /// Shows or hides the whole island (fullscreen apps, tray "Pause").
    pub fn set_visible(&self, visible: bool) -> Result<()> {
        if let Some(sh) = &self.shadow {
            let show = visible && sh.visible;
            let _ = sh.root.SetIsVisible(show);
            unsafe {
                let _ = ShowWindow(sh.hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
        self.root.SetIsVisible(visible)
    }

    /// Sets the island's size, its offset inside the window and its corner
    /// radius (all physical pixels). An island that `hang`s from an edge has
    /// square corners on that edge (flush with the screen) and, with
    /// `shoulder` > 0, curved shoulders at both ends of the body there.
    /// With `animate`, the compositor springs to the new values and
    /// `WM_APP_ANIM_DONE` is posted when it settles.
    pub fn set_shape(&mut self, size: Vector2, offset: Vector2, radius: f32, hang: Option<Edge>, shoulder: f32, animate: bool) -> Result<()> {
        let r = Vector2 { x: radius, y: radius };
        let off3 = Vector3 { x: offset.x, y: offset.y, z: 0.0 };
        let (geo_off, geo_size) = body_clip(hang, size, radius, shoulder);
        let sh = if hang.is_some() { shoulder } else { 0.0 };
        self.shoulders.set_size(hang.unwrap_or(Edge::Top), sh)?;
        self.rim.SetIsVisible(hang.is_none())?;
        let growing = size.x * size.y >= self.shape_size.x * self.shape_size.y;
        if self.content_from_island {
            let shrinks = animate && !growing;
            if shrinks {
                self.content_after = Some(off3);
            } else {
                self.content_after = None;
                self.anchor.InsertVector3(&HSTRING::from("at"), off3)?;
            }
        }
        self.shape_size = size;
        let now = Instant::now();
        let sp = animate.then(|| if growing { self.motion.panel() } else { self.motion.retreat() });
        let vx = self.anim1[0].go(now, offset.x, sp);
        let vy = self.anim1[1].go(now, offset.y, sp);
        let vw = self.anim1[2].go(now, size.x, sp);
        let vh = self.anim1[3].go(now, size.y, sp);
        let _vr = self.anim1[4].go(now, radius, sp);
        let vel_off3 = Vector3 { x: vx, y: vy, z: 0.0 };
        let vel_size = Vector2 { x: vw, y: vh };
        let c = &self.dev_compositor;

        if let Some(sh_host) = self.shadow.as_mut() {
            sh_host.s1.SetIsVisible(hang.is_none())?;
            if hang.is_none() {
                sh_host.ensure_brush(0, size, radius)?;
                let (sh_sz, sh_off) = sh_host.sprite_geom(size, offset);
                if let Some(sp) = sp {
                    sh_host.s1.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, sh_sz, vel_size)?)?;
                    sh_host.s1.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, sh_off, vel_off3)?)?;
                } else {
                    sh_host.s1.SetSize(sh_sz)?;
                    sh_host.s1.SetOffset(sh_off)?;
                    sh_host.s1.StartAnimation(&HSTRING::from("Size"), &at_once2(c, sh_sz)?)?;
                    sh_host.s1.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, sh_off)?)?;
                }
            }
        }

        let Some(sp) = sp else {
            self.island.SetSize(size)?;
            self.island.SetOffset(off3)?;
            self.geometry.SetSize(geo_size)?;
            self.geometry.SetOffset(geo_off)?;
            self.geometry.SetCornerRadius(r)?;
            self.island.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            self.island.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off3)?)?;
            self.geometry.StartAnimation(&HSTRING::from("Size"), &at_once2(c, geo_size)?)?;
            self.geometry.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, geo_off)?)?;
            return self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &at_once2(c, r)?);
        };

        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.island.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, size, vel_size)?)?;
        self.island.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, off3, vel_off3)?)?;
        self.geometry.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, geo_size, vel_size)?)?;
        self.geometry.StartAnimation(&HSTRING::from("Offset"), &spring2(c, sp, geo_off, Vector2::default())?)?;
        self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &spring2(c, sp, r, Vector2::default())?)?;
        batch.End()?;

        let hwnd = self.hwnd;
        batch.Completed(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(0), LPARAM(0));
            }
            Ok(())
        }))?;
        Ok(())
    }

    /// Positions 1, 2, or 3 independent floating glass islands in window px.
    pub fn set_islands(&mut self, panes: &[(Vector2, Vector2, f32)], animate: bool) -> Result<()> {
        let Some(&(size1, off1, rad1)) = panes.first() else { return Ok(()) };
        self.set_shape(size1, off1, rad1, None, 0.0, animate)?;

        let Some(&(size2, off2, rad2)) = panes.get(1) else {
            if let Some(sh) = &self.shadow {
                let _ = sh.s2.SetIsVisible(false);
                let _ = sh.s3.SetIsVisible(false);
            }
            let _ = self.island3.SetIsVisible(false);
            return self.island2.SetIsVisible(false);
        };
        self.island2.SetIsVisible(true)?;
        let off3 = Vector3 { x: off2.x, y: off2.y, z: 0.0 };
        let r = Vector2 { x: rad2, y: rad2 };
        let now = Instant::now();
        let growing = size2.x >= self.anim2[2].at(now).0;
        let sp = animate.then(|| if growing { self.motion.panel() } else { self.motion.retreat() });
        let vx = self.anim2[0].go(now, off2.x, sp);
        let vy = self.anim2[1].go(now, off2.y, sp);
        let vw = self.anim2[2].go(now, size2.x, sp);
        let vh = self.anim2[3].go(now, size2.y, sp);
        let _vr = self.anim2[4].go(now, rad2, sp);
        let vel_off3 = Vector3 { x: vx, y: vy, z: 0.0 };
        let vel_size = Vector2 { x: vw, y: vh };
        let c = &self.dev_compositor;

        if let Some(sh_host) = self.shadow.as_mut() {
            sh_host.s2.SetIsVisible(true)?;
            sh_host.ensure_brush(1, size2, rad2)?;
            let (sh_sz, sh_off) = sh_host.sprite_geom(size2, off2);
            if let Some(sp) = sp {
                sh_host.s2.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, sh_sz, vel_size)?)?;
                sh_host.s2.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, sh_off, vel_off3)?)?;
            } else {
                sh_host.s2.SetSize(sh_sz)?;
                sh_host.s2.SetOffset(sh_off)?;
                sh_host.s2.StartAnimation(&HSTRING::from("Size"), &at_once2(c, sh_sz)?)?;
                sh_host.s2.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, sh_off)?)?;
            }
        }

        if let Some(sp) = sp {
            self.island2.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, size2, vel_size)?)?;
            self.island2.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, off3, vel_off3)?)?;
            self.geometry2.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, size2, vel_size)?)?;
            self.geometry2.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, Vector2::default())?)?;
            self.geometry2.StartAnimation(&HSTRING::from("CornerRadius"), &spring2(c, sp, r, Vector2::default())?)?;
        } else {
            self.island2.SetSize(size2)?;
            self.island2.SetOffset(off3)?;
            self.geometry2.SetSize(size2)?;
            self.geometry2.SetOffset(Vector2::default())?;
            self.geometry2.SetCornerRadius(r)?;
            self.island2.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size2)?)?;
            self.island2.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off3)?)?;
            self.geometry2.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size2)?)?;
            self.geometry2.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, Vector2::default())?)?;
            self.geometry2.StartAnimation(&HSTRING::from("CornerRadius"), &at_once2(c, r)?)?;
        }

        let Some(&(size3, off3_p, rad3)) = panes.get(2) else {
            if let Some(sh) = &self.shadow {
                let _ = sh.s3.SetIsVisible(false);
            }
            return self.island3.SetIsVisible(false);
        };
        self.island3.SetIsVisible(true)?;
        let off3_v = Vector3 { x: off3_p.x, y: off3_p.y, z: 0.0 };
        let r3 = Vector2 { x: rad3, y: rad3 };
        let growing3 = size3.x >= self.anim3[2].at(now).0;
        let sp3 = animate.then(|| if growing3 { self.motion.panel() } else { self.motion.retreat() });
        let vx3 = self.anim3[0].go(now, off3_p.x, sp3);
        let vy3 = self.anim3[1].go(now, off3_p.y, sp3);
        let vw3 = self.anim3[2].go(now, size3.x, sp3);
        let vh3 = self.anim3[3].go(now, size3.y, sp3);
        let _vr3 = self.anim3[4].go(now, rad3, sp3);
        let vel_off3_v = Vector3 { x: vx3, y: vy3, z: 0.0 };
        let vel_size3 = Vector2 { x: vw3, y: vh3 };

        if let Some(sh_host) = self.shadow.as_mut() {
            sh_host.s3.SetIsVisible(true)?;
            sh_host.ensure_brush(2, size3, rad3)?;
            let (sh_sz, sh_off) = sh_host.sprite_geom(size3, off3_p);
            if let Some(sp) = sp3 {
                sh_host.s3.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, sh_sz, vel_size3)?)?;
                sh_host.s3.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, sh_off, vel_off3_v)?)?;
            } else {
                sh_host.s3.SetSize(sh_sz)?;
                sh_host.s3.SetOffset(sh_off)?;
                sh_host.s3.StartAnimation(&HSTRING::from("Size"), &at_once2(c, sh_sz)?)?;
                sh_host.s3.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, sh_off)?)?;
            }
        }

        if let Some(sp) = sp3 {
            self.island3.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, size3, vel_size3)?)?;
            self.island3.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, off3_v, vel_off3_v)?)?;
            self.geometry3.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, size3, vel_size3)?)?;
            self.geometry3.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, Vector2::default())?)?;
            self.geometry3.StartAnimation(&HSTRING::from("CornerRadius"), &spring2(c, sp, r3, Vector2::default())?)
        } else {
            self.island3.SetSize(size3)?;
            self.island3.SetOffset(off3_v)?;
            self.geometry3.SetSize(size3)?;
            self.geometry3.SetOffset(Vector2::default())?;
            self.geometry3.SetCornerRadius(r3)?;
            self.island3.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size3)?)?;
            self.island3.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off3_v)?)?;
            self.geometry3.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size3)?)?;
            self.geometry3.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, Vector2::default())?)?;
            self.geometry3.StartAnimation(&HSTRING::from("CornerRadius"), &at_once2(c, r3)?)
        }
    }

    /// Moves the hover highlight to `r` (physical px, window coordinates),
    /// gliding there with the island's spring if it is already showing;
    /// `None` fades it out.
    pub fn set_highlight(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba) -> Result<()> {
        let c = &self.dev_compositor;
        let Some(r) = r else {
            if self.hl_on {
                self.hl_on = false;
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, 0.0, HIGHLIGHT_FADE_MS)?)?;
            }
            return Ok(());
        };
        self.hl.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
        self.hl_geo.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        let sp = self.motion.follow();
        if self.hl_on {
            self.hl.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, off, Vector3::default())?)?;
            self.hl.StartAnimation(&HSTRING::from("Size"), &spring2(c, sp, size, Vector2::default())?)?;
        } else {
            self.hl.SetOffset(off)?;
            self.hl.SetSize(size)?;
            self.hl.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off)?)?;
            self.hl.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, 1.0, HIGHLIGHT_FADE_MS)?)?;
            self.hl_on = true;
        }
        Ok(())
    }

    /// Radial light spreading from a click inside `rect_px` (window px).
    pub fn bloom(&mut self, rect_px: RectF, radius_px: f32, at_px: (f32, f32), col: Rgba) -> Result<()> {
        if rect_px.w <= 2.0 || rect_px.h <= 2.0 {
            return Ok(());
        }
        let c = &self.dev_compositor;
        let spot = c.CreateContainerVisual()?;
        spot.SetOffset(Vector3 { x: rect_px.x, y: rect_px.y, z: 0.0 })?;
        spot.SetSize(Vector2 { x: rect_px.w, y: rect_px.h })?;
        let geo = c.CreateRoundedRectangleGeometry()?;
        geo.SetSize(Vector2 { x: rect_px.w, y: rect_px.h })?;
        let q = radius_px.min(rect_px.w / 2.0).min(rect_px.h / 2.0);
        geo.SetCornerRadius(Vector2 { x: q, y: q })?;
        spot.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;

        let (lx, ly) = ((at_px.0 - rect_px.x).clamp(0.0, rect_px.w), (at_px.1 - rect_px.y).clamp(0.0, rect_px.h));
        let reach = lx.max(rect_px.w - lx).hypot(ly.max(rect_px.h - ly)) * 1.35;
        let v = c.CreateSpriteVisual()?;
        v.SetSize(Vector2 { x: reach * 2.0, y: reach * 2.0 })?;
        v.SetOffset(Vector3 { x: lx - reach, y: ly - reach, z: 0.0 })?;
        v.SetCenterPoint(Vector3 { x: reach, y: reach, z: 0.0 })?;
        let grad = c.CreateRadialGradientBrush()?;
        grad.SetEllipseCenter(Vector2 { x: 0.5, y: 0.5 })?;
        grad.SetEllipseRadius(Vector2 { x: 0.5, y: 0.5 })?;
        let stops = grad.ColorStops()?;
        stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(col))?)?;
        stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.55, color(Rgba(col.0, col.1, col.2, col.3 / 3)))?)?;
        stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(Rgba(col.0, col.1, col.2, 0)))?)?;
        v.SetBrush(&grad)?;
        spot.Children()?.InsertAtTop(&v)?;

        let ms = self.motion.bloom_ms();
        let dur = TimeSpan { duration: ms * 10_000 };
        let ease = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.16, y: 1.0 }, Vector2 { x: 0.3, y: 1.0 })?;
        let sc = c.CreateVector3KeyFrameAnimation()?;
        sc.InsertKeyFrame(0.0, Vector3 { x: 0.12, y: 0.12, z: 1.0 })?;
        sc.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: 1.0, y: 1.0, z: 1.0 }, &ease)?;
        sc.SetDuration(dur)?;
        v.StartAnimation(&HSTRING::from("Scale"), &sc)?;

        let op = c.CreateScalarKeyFrameAnimation()?;
        for (t, val) in [(0.0_f32, 0.7_f32), (0.15, 1.0), (0.4, 0.75), (1.0, 0.0)] {
            op.InsertKeyFrame(t, val)?;
        }
        op.SetDuration(dur)?;
        v.StartAnimation(&HSTRING::from("Opacity"), &op)?;

        let kids = self.hl_layer.Children()?;
        kids.InsertAtTop(&spot)?;
        self.blooms.push_back(spot);
        while self.blooms.len() > 3 {
            if let Some(old) = self.blooms.pop_front() {
                let _ = kids.Remove(&old);
            }
        }
        Ok(())
    }

    /// Subtle lift along Y when hovered (px).
    pub fn lift(&mut self, dy_px: f32) -> Result<()> {
        if (self.lifted - dy_px).abs() < 0.1 {
            return Ok(());
        }
        self.lifted = dy_px;
        let c = &self.dev_compositor;
        let sp = self.motion.follow();
        let to = Vector3 { x: 0.0, y: dy_px, z: 0.0 };
        if let Some(sh) = &self.shadow {
            let _ = sh.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, to, Vector3::default())?);
        }
        self.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, to, Vector3::default())?)
    }

    /// Subtle tactile press squash toward `center_px`.
    pub fn press(&mut self, down: bool, center_px: Vector2) -> Result<()> {
        if self.pressed == down {
            return Ok(());
        }
        self.pressed = down;
        let c = &self.dev_compositor;
        let sp = if down { self.motion.feedback() } else { self.motion.bounce() };
        let s = if down { 0.975 } else { 1.0 };
        let target = Vector3 { x: s, y: s, z: 1.0 };
        let cp = Vector3 { x: center_px.x, y: center_px.y, z: 0.0 };
        self.root.SetCenterPoint(cp)?;
        if let Some(sh) = &self.shadow {
            let _ = sh.root.SetCenterPoint(Vector3 {
                x: center_px.x + (sh.main_origin.0 - sh.origin.0) as f32,
                y: center_px.y + (sh.main_origin.1 - sh.origin.1) as f32,
                z: 0.0,
            });
            let _ = sh.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, sp, target, Vector3::default())?);
        }
        self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, sp, target, Vector3::default())?)
    }

    /// Springs the whole visual to `by` px from its place, fading to
    /// `opacity`. With `notify`, `WM_APP_ANIM_DONE` is posted when it
    /// settles.
    pub fn slide(&self, by: Vector2, opacity: f32, notify: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let to = Vector3 { x: by.x, y: by.y, z: 0.0 };
        let sp = if opacity > 0.5 { self.motion.panel() } else { self.motion.retreat() };
        if let Some(sh) = &self.shadow {
            let _ = sh.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, to, Vector3::default())?);
            let _ = sh.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, opacity, SLIDE_FADE_MS)?);
        }
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, sp, to, Vector3::default())?)?;
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, opacity, SLIDE_FADE_MS)?)?;
        batch.End()?;
        if notify {
            let hwnd = self.hwnd;
            batch.Completed(&TypedEventHandler::new(move |_, _| {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(0), LPARAM(0));
                }
                Ok(())
            }))?;
        }
        Ok(())
    }

    /// Springs the whole visual in from `origin` (px, from the window's
    /// corner), growing and fading in; with `open` false, shrinks it back
    /// toward `origin` and fades it out.
    pub fn pop(&self, origin: Vector2, open: bool) -> Result<()> {
        let c = &self.dev_compositor;
        self.root.SetCenterPoint(Vector3 { x: origin.x, y: origin.y, z: 0.0 })?;
        let small = Vector3 { x: POP_SCALE, y: POP_SCALE, z: 1.0 };
        if open {
            self.root.SetOpacity(0.0)?;
            self.root.SetScale(small)?;
            let sp = self.motion.panel();
            if let Some(sh) = &self.shadow {
                let _ = sh.root.SetCenterPoint(Vector3 {
                    x: origin.x + (sh.main_origin.0 - sh.origin.0) as f32,
                    y: origin.y + (sh.main_origin.1 - sh.origin.1) as f32,
                    z: 0.0,
                });
                let _ = sh.root.SetOpacity(0.0);
                let _ = sh.root.SetScale(small);
                let _ = sh.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, sp, Vector3 { x: 1.0, y: 1.0, z: 1.0 }, Vector3::default())?);
                let _ = sh.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, 1.0, POP_IN_MS)?);
            }
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, sp, Vector3 { x: 1.0, y: 1.0, z: 1.0 }, Vector3::default())?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, 1.0, POP_IN_MS)?)
        } else {
            let sp = self.motion.retreat();
            if let Some(sh) = &self.shadow {
                let _ = sh.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, sp, small, Vector3::default())?);
                let _ = sh.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, 0.0, POP_OUT_MS)?);
            }
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, sp, small, Vector3::default())?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.motion.pace, 0.0, POP_OUT_MS)?)
        }
    }

    /// Sets the content layer's opacity at once (stops any running fade).
    pub fn set_content_opacity(&self, v: f32) -> Result<()> {
        self.content.StopAnimation(&HSTRING::from("Opacity"))?;
        self.content.SetOpacity(v)
    }

    /// Fades the content layer to `to` over `duration_ms`, after `delay_ms`.
    pub fn fade_content(&self, to: f32, duration_ms: i64, delay_ms: i64) -> Result<()> {
        let a = self.dev_compositor.CreateScalarKeyFrameAnimation()?;
        a.InsertKeyFrame(1.0, to)?;
        a.SetDuration(TimeSpan { duration: duration_ms * 10_000 })?;
        a.SetDelayTime(TimeSpan { duration: delay_ms * 10_000 })?;
        self.content.StartAnimation(&HSTRING::from("Opacity"), &a)
    }

    /// Shows animated equaliser bars at `(x, y)` (physical px, island-relative),
    /// `h` tall, in `color`; `None` hides and stops them.
    pub fn set_bars(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>) -> Result<()> {
        const DURATIONS_MS: [i64; 4] = [820, 640, 960, 720];
        let Some((x, y, h, scale, col)) = place else {
            if self.bars_on {
                for b in &self.bar_sprites {
                    b.StopAnimation(&HSTRING::from("Scale.Y"))?;
                }
                self.bars.SetIsVisible(false)?;
                self.bars_on = false;
            }
            return Ok(());
        };
        let c = &self.dev_compositor;
        while self.bar_sprites.len() < DURATIONS_MS.len() {
            let b = c.CreateSpriteVisual()?;
            self.bars.Children()?.InsertAtTop(&b)?;
            self.bar_sprites.push(b);
        }
        let (w, gap) = (3.0 * scale, 2.5 * scale);
        self.bars.SetOffset(Vector3 { x, y, z: 0.0 })?;
        for (i, b) in self.bar_sprites.iter().enumerate() {
            b.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
            b.SetSize(Vector2 { x: w, y: h })?;
            b.SetOffset(Vector3 { x: i as f32 * (w + gap), y: 0.0, z: 0.0 })?;
            b.SetCenterPoint(Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 })?;
            if !self.bars_on {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, 0.3)?;
                a.InsertKeyFrame(0.5, 1.0)?;
                a.InsertKeyFrame(1.0, 0.3)?;
                a.SetDuration(TimeSpan { duration: DURATIONS_MS[i] * 10_000 })?;
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
            }
        }
        self.bars.SetIsVisible(true)?;
        self.bars_on = true;
        Ok(())
    }

    /// Resizes the content drawing surface (physical pixels) and the visual showing it.
    pub fn resize_content(&mut self, dev: &RenderDevice, w: f32, h: f32) -> Result<()> {
        self.surface = dev.create_surface(w, h)?;
        let brush = self.dev_compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(Vector2 { x: w, y: h })
    }

    pub fn content_surface(&self) -> &CompositionDrawingSurface {
        &self.surface
    }
}

impl Drop for IslandVisual {
    fn drop(&mut self) {
        if let Some(sh) = self.shadow.take() {
            unsafe {
                let _ = DestroyWindow(sh.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{RectF, RectI};
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    const W: i32 = 420;
    const H: i32 = 60;

    /// Lets the compositor work for `ms`.
    fn wait(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The box around everything red in the window.
    fn red(at: RectI) -> Option<(i32, i32, i32, i32)> {
        let shot = crate::tools::capture::grab(at).unwrap();
        let mut b: Option<(i32, i32, i32, i32)> = None;
        for (k, p) in shot.px.chunks_exact(4).enumerate() {
            if p[2] > 200 && p[1] < 60 && p[0] < 60 {
                let (x, y) = (k as i32 % W, k as i32 / W);
                b = Some(b.map_or((x, y, x + 1, y + 1), |b| (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))));
            }
        }
        b
    }

    /// A small black window with nothing in it, in the corner of the screen.
    struct Stage {
        dev: RenderDevice,
        hwnd: HWND,
        at: RectI,
        _queue: windows::System::DispatcherQueueController,
    }

    impl Stage {
        fn new() -> (Stage, IslandVisual) {
            let _queue = crate::ui_thread().unwrap();
            let dev = RenderDevice::new().unwrap();
            let at = RectI { left: 40, top: 200, right: 40 + W, bottom: 200 + H };
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
            let hwnd =
                unsafe { CreateWindowExW(ex, w!("Static"), w!("PixelPerch test"), WS_POPUP, at.left, at.top, W, H, None, None, None, None).unwrap() };
            let mut v = IslandVisual::new(&dev, hwnd).unwrap();
            v.resize_content(&dev, W as f32, H as f32).unwrap();
            unsafe {
                SetWindowPos(hwnd, Some(HWND_TOPMOST), at.left, at.top, W, H, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            }
            (Stage { dev, hwnd, at, _queue }, v)
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    fn solid(c: Rgba) -> Theme {
        Theme { backdrop: Backdrop::Solid, tint: c, ..Theme::default() }
    }

    const RED: Rgba = Rgba(255, 0, 0, 255);

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        let mut show = |r: Option<(f32, f32, f32)>, ms: u64| {
            v.set_highlight(r.map(|(x, y, side)| RectF { x, y, w: side, h: side }), 8.0, RED).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        // On one button, on to the next, off it for a moment, on a third.
        for (rest, gap) in [(0, 0), (0, 30), (0, 125), (130, 0), (130, 30), (130, 125), (400, 0), (400, 125)] {
            show(Some((20.0, 4.0, 48.0)), 300);
            show(Some((100.0, 4.0, 48.0)), rest);
            show(None, gap);
            show(Some((170.0, 12.0, 34.0)), 450);
            let seen = red(stage.at);
            if seen != Some((170, 12, 204, 46)) {
                wrong.push((rest, gap, seen));
            }
            show(None, 150);
        }
        assert!(wrong.is_empty(), "(rested, gap, seen): {wrong:?}");
    }

    /// The pointer going along the dock a hundred times at each speed. Takes
    /// six minutes.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_follows_the_pointer_at_every_speed() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        // Xorshift: the same moves every time.
        let mut seed = 0x2545_F491u32;
        let mut pick = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut wrong = Vec::new();
        // How long it stays on a button, or between two (ms).
        let speeds = [("fast", 0, 60, 12), ("medium", 60, 190, 6), ("slow", 250, 650, 3)];
        for (speed, least, more, steps) in speeds.iter().flat_map(|s| std::iter::repeat_n(*s, 100)) {
            let mut last = None;
            for _ in 0..2 + pick(steps) {
                last = (pick(4) > 0).then(|| {
                    let (k, side) = (pick(8) as i32, if pick(2) == 0 { 34 } else { 48 });
                    (10 + k * 50, (H - side) / 2, side)
                });
                v.set_highlight(last.map(|(x, y, s)| RectF { x: x as f32, y: y as f32, w: s as f32, h: s as f32 }), 8.0, RED).unwrap();
                wait(u64::from(least + pick(more)));
            }
            wait(500);
            let seen = red(stage.at);
            if seen != last.map(|(x, y, s)| (x, y, x + s, y + s)) {
                wrong.push((speed, last, seen));
            }
        }
        assert!(wrong.is_empty(), "(speed, wanted, seen): {wrong:?}");
    }

    /// Put somewhere, then sprung on from there at once (the island opening
    /// from its slim line): it never starts from anywhere else.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_a_spring_starts_where_the_shape_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut wrong = Vec::new();
        for settled in [true, false] {
            v.set_shape(Vector2 { x: 60.0, y: 20.0 }, Vector2 { x: 300.0, y: 30.0 }, 0.0, None, 0.0, false).unwrap();
            wait(if settled { 300 } else { 0 });
            v.set_shape(Vector2 { x: 80.0, y: 10.0 }, Vector2 { x: 200.0, y: 40.0 }, 0.0, None, 0.0, false).unwrap();
            v.set_shape(Vector2 { x: 200.0, y: 50.0 }, Vector2 { x: 100.0, y: 5.0 }, 0.0, None, 0.0, true).unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                // It goes from 200 to 100, overshooting a little. Until the next
                // frame (60 Hz) the screen may still show what was there.
                let before = settled && start.elapsed() < Duration::from_millis(17);
                if let Some(seen) = red(stage.at).filter(|s| (s.0 < 85 || s.0 > 201) && !(before && s.0 == 300)) {
                    wrong.push((settled, start.elapsed().as_millis(), seen));
                }
                wait(4);
            }
            wait(600);
        }
        assert!(wrong.is_empty(), "(settled, ms, seen): {wrong:?}");
    }

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_shape_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut shape = |x: f32, y: f32, w: f32, h: f32, animate: bool, ms: u64| {
            v.set_shape(Vector2 { x: w, y: h }, Vector2 { x, y }, 0.0, None, 0.0, animate).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        for gap in [0, 30, 125, 300, 600] {
            shape(20.0, 4.0, 100.0, 40.0, false, 100);
            shape(120.0, 4.0, 140.0, 40.0, true, gap);
            shape(200.0, 14.0, 90.0, 36.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((200, 14, 290, 50)) {
                wrong.push((gap, seen));
            }
            // To the very place a spring is heading for.
            shape(60.0, 8.0, 120.0, 30.0, true, gap);
            shape(60.0, 8.0, 120.0, 30.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((60, 8, 180, 38)) {
                wrong.push((gap, seen));
            }
        }
        assert!(wrong.is_empty(), "(gap, seen): {wrong:?}");
    }

    /// The running app's island, opened by putting the pointer on it for a
    /// moment (it goes back after): it grows where it is, never first moving
    /// aside. Prints edges only.
    #[test]
    #[ignore = "moves the pointer onto the running app's island"]
    fn live_the_running_island_opens_where_it_is() {
        use windows::Win32::Foundation::{POINT, RECT};
        let hwnd = unsafe { FindWindowW(crate::window::overlay::CLASS_NAME, None) }.expect("PixelPerch is running");
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r).unwrap() };
        let at = RectI { left: r.left - 40, top: r.top, right: r.right + 40, bottom: r.top + 70 };
        // The island against the wallpaper: brighter than black.
        let edges = || {
            let shot = crate::tools::capture::grab(at).unwrap();
            let w = at.width() as usize;
            let mut cols = (0..w).filter(|x| (0..70usize).any(|y| {
                let p = &shot.px[(y * w + x) * 4..][..4];
                p[0].max(p[1]).max(p[2]) > 14
            }));
            let left = cols.next();
            (left, cols.last().or(left))
        };
        let mut was = POINT::default();
        unsafe { GetCursorPos(&mut was).unwrap() };
        let before = edges();
        let centre = ((r.left + r.right) / 2, r.top + 12);
        unsafe { SetCursorPos(centre.0, centre.1).unwrap() };
        let start = Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < Duration::from_millis(500) {
            seen.push((start.elapsed().as_millis(), edges()));
        }
        unsafe { SetCursorPos(was.x, was.y).unwrap() };
        println!("closed: {before:?}");
        let (Some(l0), Some(r0)) = before else { panic!("no island seen") };
        let mut jumped = Vec::new();
        for (ms, e) in &seen {
            if let (Some(l), Some(rt)) = e {
                if *rt + 6 < r0 || *l > l0 + 6 {
                    jumped.push((*ms, *l, *rt));
                }
            }
        }
        println!("frames: {}, last: {:?}, aside: {jumped:?}", seen.len(), seen.last());
        assert!(jumped.is_empty(), "moved aside: (ms, left, right) {jumped:?}");
    }
}
