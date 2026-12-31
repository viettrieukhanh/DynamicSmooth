//! Custom Windows Composition frosted-glass backdrop effect (`HostBackdropBrush`
//! → `GaussianBlur` → `Saturation`) implemented via `IGraphicsEffectD2D1Interop`.
//!
//! Uses a lower blur radius than Windows' default Desktop Acrylic so text and
//! shapes behind the island stay softly recognizable (iOS 26 Liquid Glass style)
//! with zero external crates and zero per-frame CPU work.

use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl};
use windows::UI::Composition::{CompositionBrush, CompositionEffectSourceParameter, Compositor};
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION,
    D2D1_SATURATION_PROP_SATURATION,
};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, implement};

/// `D2D1_BORDER_MODE_HARD` (1) keeps blur edges clean inside clipped islands.
const D2D1_BORDER_MODE_HARD: u32 = 1;

/// Standard deviation (px) for Liquid Glass blur: soft enough to look frosted,
/// crisp enough that silhouettes behind the glass stay legible.
pub const LIQUID_BLUR_STD_DEV: f32 = 7.5;
/// Subtle saturation lift so colors shining through dark glass stay vibrant.
pub const LIQUID_SATURATION: f32 = 1.32;

/// COM effect source held immutably inside the effect graph until
/// `Compositor::CreateEffectFactory` compiles it on the UI thread.
struct SendSource(IGraphicsEffectSource);
// Safety: `IGraphicsEffectSource` is only cloned and returned read-only during
// effect factory compilation on the creating thread (WinRT agile semantics).
unsafe impl Send for SendSource {}
unsafe impl Sync for SendSource {}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct BlurEffect {
    std_dev: f32,
    source: SendSource,
}

impl IGraphicsEffectSource_Impl for BlurEffect_Impl {}

impl IGraphicsEffect_Impl for BlurEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::from("LiquidBlur"))
    }
    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for BlurEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let insp = match index {
            x if x == D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32 => PropertyValue::CreateSingle(self.std_dev)?,
            x if x == D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32 => {
                PropertyValue::CreateUInt32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32)?
            }
            x if x == D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32 => PropertyValue::CreateUInt32(D2D1_BORDER_MODE_HARD)?,
            _ => return Err(E_NOTIMPL.into()),
        };
        insp.cast()
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.0.clone())
        } else {
            Err(E_NOTIMPL.into())
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct SaturationEffect {
    saturation: f32,
    source: SendSource,
}

impl IGraphicsEffectSource_Impl for SaturationEffect_Impl {}

impl IGraphicsEffect_Impl for SaturationEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::from("LiquidSaturation"))
    }
    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for SaturationEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1Saturation)
    }

    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        if index == D2D1_SATURATION_PROP_SATURATION.0 as u32 {
            PropertyValue::CreateSingle(self.saturation)?.cast()
        } else {
            Err(E_NOTIMPL.into())
        }
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.0.clone())
        } else {
            Err(E_NOTIMPL.into())
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// Builds a Liquid Glass backdrop brush (`HostBackdrop` → `GaussianBlur` →
/// `Saturation`), falling back to Windows' plain `HostBackdropBrush` if effect
/// compilation is unavailable (e.g. RDP or software compositor).
pub fn liquid_glass_brush(c: &Compositor, blur_std_dev: f32, saturation: f32) -> Result<CompositionBrush> {
    let host = c.CreateHostBackdropBrush()?;
    let custom = (|| -> Result<CompositionBrush> {
        let param_name = HSTRING::from("backdrop");
        let param: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&param_name)?.cast()?;
        let blur: IGraphicsEffectSource = BlurEffect { std_dev: blur_std_dev, source: SendSource(param) }.into();
        let sat: IGraphicsEffect = SaturationEffect { saturation, source: SendSource(blur) }.into();
        let factory = c.CreateEffectFactory(&sat)?;
        let brush = factory.CreateBrush()?;
        brush.SetSourceParameter(&param_name, &host)?;
        brush.cast()
    })();
    match custom {
        Ok(b) => Ok(b),
        Err(_) => host.cast(),
    }
}
