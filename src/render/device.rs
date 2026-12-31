//! Graphics devices: D3D11 on the low-power (integrated) GPU, Direct2D,
//! DirectWrite, and the Windows compositor with its D2D interop device.

use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Composition::{
    CompositionBrush, CompositionDrawingSurface, CompositionGraphicsDevice, CompositionNineGridBrush, CompositionStretch, Compositor,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES1, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device,
    ID2D1DeviceContext, ID2D1Factory1, ID2D1RenderTarget,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter1, IDXGIDevice, IDXGIDevice3, IDXGIFactory6};
use windows::Win32::System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorInterop};
use windows::core::{Interface, Result};

#[derive(Clone)]
pub struct RenderDevice {
    pub d3d: ID3D11Device,
    pub d2d_factory: ID2D1Factory1,
    pub d2d: ID2D1Device,
    pub dwrite: IDWriteFactory,
    pub compositor: Compositor,
    pub graphics: CompositionGraphicsDevice,
}

impl RenderDevice {
    /// Needs a DispatcherQueue on the current thread (created in `main`).
    /// Prefers WARP for D2D surface painting so GPU drivers aren't loaded into
    /// this process (~30 MB RAM savings), while DWM runs blur/springs on GPU.
    pub fn new() -> Result<Self> {
        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
            let mut d3d = None;
            let warp = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            );
            if warp.is_err() || d3d.is_none() {
                d3d = None;
                let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
                let adapter: IDXGIAdapter1 = factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)?;
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )?;
            }
            let d3d: ID3D11Device = d3d.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;

            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dxgi_device: IDXGIDevice = d3d.cast()?;
            let d2d = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let compositor = Compositor::new()?;
            let interop: ICompositorInterop = compositor.cast()?;
            let graphics = interop.CreateGraphicsDevice(&d2d)?;

            Ok(Self { d3d, d2d_factory, d2d, dwrite, compositor, graphics })
        }
    }

    /// Builds a 2-tier (soft ambient + tight contact) nine-grid drop shadow brush
    /// tailored to `corner_px`, with a hollow center so Liquid Glass stays clear.
    pub fn shadow_brush(&self, scale: f32, corner_px: f32, dark: bool) -> Result<(CompositionNineGridBrush, f32, f32)> {
        let reach = (26.0 * scale).round().max(8.0);
        let drop_y = (reach * 0.15).round();
        let corner = corner_px.round().max(4.0);
        let inset = reach + corner;
        let n = (inset * 2.0) as u32 + 2;
        let nine = self.build_sdf_nine_grid(n, inset, true, |d| {
            let a = shadow_alpha(d, reach, corner, drop_y, scale, dark);
            [0, 0, 0, (a * 255.0).round() as u8]
        }, reach, corner)?;
        Ok((nine, reach, drop_y))
    }

    /// Analytic anti-aliased rounded-rectangle alpha mask (`NineGridBrush`) for
    /// silky outer curves on `backdrop` and `tint` without `GeometricClip` stairstepping.
    /// `inset = corner + pad` keeps the corner slice strictly inside `min(w, h) / 2`
    /// so `NineGridBrush` never squashes circular arcs into ovals.
    pub fn rounded_mask_brush(&self, corner_px: f32) -> Result<CompositionNineGridBrush> {
        let pad = 1.0_f32;
        let corner = corner_px.round().max(2.0);
        let inset = corner + pad;
        let n = (inset * 2.0) as u32 + 4;
        self.build_sdf_nine_grid(n, inset, false, |d| {
            let a = smoothstep(0.8, -0.8, d);
            let ab = (a * 255.0).round() as u8;
            [ab, ab, ab, ab]
        }, pad, corner)
    }

    /// Analytic anti-aliased rounded-rectangle ring alpha mask (`NineGridBrush`)
    /// for razor-smooth Liquid Glass Fresnel rims and arrival pulse outlines.
    pub fn rounded_rim_mask(&self, corner_px: f32, stroke_px: f32) -> Result<CompositionNineGridBrush> {
        let pad = 1.0_f32;
        let corner = corner_px.round().max(2.0);
        let half_w = (stroke_px * 0.5).max(0.55);
        let ring_center = -(half_w + 0.35);
        let inset = corner + pad;
        let n = (inset * 2.0) as u32 + 4;
        self.build_sdf_nine_grid(n, inset, true, |d| {
            let dist = (d - ring_center).abs() - half_w;
            let a = smoothstep(0.95, -0.95, dist);
            let ab = (a * 255.0).round() as u8;
            [ab, ab, ab, ab]
        }, pad, corner)
    }

    fn build_sdf_nine_grid(
        &self,
        n: u32,
        inset: f32,
        hollow: bool,
        pixel_fn: impl Fn(f32) -> [u8; 4],
        pad: f32,
        corner: f32,
    ) -> Result<CompositionNineGridBrush> {
        let half = n as f32 / 2.0;
        let edge = half - pad;
        let mut px = Vec::with_capacity((n * n * 4) as usize);
        for y in 0..n {
            for x in 0..n {
                let (cx, cy) = ((x as f32 + 0.5 - half).abs(), (y as f32 + 0.5 - half).abs());
                let (qx, qy) = (cx - edge + corner, cy - edge + corner);
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner;
                px.extend_from_slice(&pixel_fn(d));
            }
        }
        let surface = self.create_surface(n as f32, n as f32)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut offset = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            ctx.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let how = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                ..Default::default()
            };
            let bmp = ctx.CreateBitmap(D2D_SIZE_U { width: n, height: n }, Some(px.as_ptr().cast()), n * 4, &how)?;
            let dst = D2D_RECT_F { left: 0.0, top: 0.0, right: n as f32, bottom: n as f32 };
            ID2D1RenderTarget::DrawBitmap(&ctx, &bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&dst));
            interop.EndDraw()?;
        }

        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        let nine = self.compositor.CreateNineGridBrush()?;
        nine.SetInsets(inset)?;
        nine.SetIsCenterHollow(hollow)?;
        let base: CompositionBrush = brush.cast()?;
        nine.SetSource(&base)?;
        Ok(nine)
    }

    /// A premultiplied BGRA surface for D2D drawing, in physical pixels.
    pub fn create_surface(&self, w: f32, h: f32) -> Result<CompositionDrawingSurface> {
        self.graphics.CreateDrawingSurface(
            windows::Foundation::Size { Width: w.max(1.0), Height: h.max(1.0) },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }

    /// Asks the graphics driver to release temporary staging/cache memory
    /// when the island collapses.
    pub fn trim(&self) {
        if let Ok(dxgi) = self.d3d.cast::<IDXGIDevice3>() {
            unsafe { dxgi.Trim() };
        }
    }
}

/// Cubic Hermite smoothstep mapping `edge0..edge1` to `0..1`.
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Computes smooth drop-shadow alpha at signed distance `d` from the island edge.
fn shadow_alpha(d: f32, reach: f32, corner: f32, drop_y: f32, scale: f32, dark: bool) -> f32 {
    let strength = if dark { 0.44_f32 } else { 0.22_f32 };
    let span = (reach - 1.0).max(1.0);
    let rim_hold = drop_y.min(corner * 0.45);
    let fade_in = (corner - rim_hold).clamp(2.0 * scale, 8.0 * scale);
    if d >= 0.0 {
        let t = (d / span).clamp(0.0, 1.0);
        let soft = (1.0 - t).powi(3) * (-1.6 * t * t).exp() * 0.68;
        let tight = (1.0 - (d / (reach * 0.22)).clamp(0.0, 1.0)).powi(2) * 0.26;
        ((soft + tight) * strength).clamp(0.0, 1.0)
    } else {
        let in_k = if d >= -rim_hold {
            1.0
        } else {
            (1.0 + (d + rim_hold) / fade_in).clamp(0.0, 1.0).powi(2)
        };
        (0.94 * strength * in_k).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::shadow_alpha;

    #[test]
    fn shadow_alpha_vanishes_at_outer_perimeter() {
        let reach = 26.0;
        assert_eq!(shadow_alpha(reach - 1.0, reach, 30.0, 4.0, 1.0, true), 0.0);
        assert_eq!(shadow_alpha(reach, reach, 12.0, 4.0, 1.0, false), 0.0);
    }

    #[test]
    fn shadow_alpha_is_continuous_across_edge() {
        let reach = 26.0;
        let out = shadow_alpha(0.0, reach, 30.0, 4.0, 1.0, true);
        let inn = shadow_alpha(-0.01, reach, 30.0, 4.0, 1.0, true);
        assert!((out - inn).abs() < 0.01, "out={out} inn={inn}");
    }

    #[test]
    fn shadow_alpha_vanishes_at_center_for_small_and_circle_radii() {
        let reach = 26.0;
        assert_eq!(shadow_alpha(-12.0, reach, 12.0, 4.0, 1.0, true), 0.0);
        assert_eq!(shadow_alpha(-30.0, reach, 30.0, 4.0, 1.0, true), 0.0);
    }

    #[test]
    fn smoothstep_is_monotonic_and_clamped() {
        assert_eq!(super::smoothstep(0.6, -0.6, 1.0), 0.0);
        assert_eq!(super::smoothstep(0.6, -0.6, -1.0), 1.0);
        assert!((super::smoothstep(0.6, -0.6, 0.0) - 0.5).abs() < 1e-4);
    }
}
