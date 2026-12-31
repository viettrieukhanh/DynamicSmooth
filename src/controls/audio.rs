//! Speaker volume, output device and microphone mute (Core Audio).

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{Interface, PCWSTR, Result};

use crate::support::{Support, guard};

/// An output device: endpoint id, friendly name, whether it is the default.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// An active application's audio session volume on the default output device.
#[derive(Clone, Debug, PartialEq)]
pub struct AppVolume {
    pub pid: u32,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
}

/// Resolves a readable app name from a session display name or executable path.
pub fn clean_app_name(display: &str, exe: Option<&str>) -> String {
    let trimmed = display.trim();
    if !trimmed.is_empty() && !trimmed.starts_with('@') {
        return trimmed.to_string();
    }
    if let Some(path) = exe {
        let stem = std::path::Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if !stem.is_empty() {
            let mut cs = stem.chars();
            if let Some(first) = cs.next() {
                return format!("{}{}", first.to_ascii_uppercase(), cs.as_str());
            }
        }
    }
    "Ứng dụng".to_string()
}

/// Merges multiple audio sessions belonging to the same `pid` and sorts by name.
pub fn aggregate_sessions(raw: Vec<AppVolume>) -> Vec<AppVolume> {
    let mut out: Vec<AppVolume> = Vec::new();
    for s in raw {
        if let Some(existing) = out.iter_mut().find(|x| x.pid == s.pid) {
            existing.volume = existing.volume.max(s.volume);
            existing.muted &= s.muted;
        } else {
            out.push(s);
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

pub struct Audio {
    enumerator: IMMDeviceEnumerator,
}

impl Audio {
    pub fn new() -> Result<Audio> {
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Audio { enumerator })
    }

    fn endpoint(&self, flow: EDataFlow) -> Result<IAudioEndpointVolume> {
        unsafe { self.enumerator.GetDefaultAudioEndpoint(flow, eConsole)?.Activate(CLSCTX_ALL, None) }
    }

    /// Speaker level (0..=1) and mute, or None without an output device.
    pub fn volume(&self) -> Option<(f32, bool)> {
        let e = self.endpoint(eRender).ok()?;
        unsafe { Some((e.GetMasterVolumeLevelScalar().ok()?, e.GetMute().ok()?.as_bool())) }
    }

    pub fn set_volume(&self, v: f32) -> Result<()> {
        let e = self.endpoint(eRender)?;
        unsafe {
            e.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null())?;
            if v > 0.0 && e.GetMute()?.as_bool() {
                e.SetMute(false, std::ptr::null())?;
            }
        }
        Ok(())
    }

    pub fn set_speaker_mute(&self, on: bool) -> Result<()> {
        unsafe { self.endpoint(eRender)?.SetMute(on, std::ptr::null()) }
    }

    pub fn mic_muted(&self) -> Option<bool> {
        let e = self.endpoint(eCapture).ok()?;
        unsafe { e.GetMute().ok().map(|b| b.as_bool()) }
    }

    pub fn set_mic_mute(&self, on: bool) -> Result<()> {
        unsafe { self.endpoint(eCapture)?.SetMute(on, std::ptr::null()) }
    }

    pub fn list_outputs(&self) -> Vec<Output> {
        let default = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok().and_then(|d| device_id(&d));
        let Ok(all) = (unsafe { self.enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }) else { return Vec::new() };
        let n = unsafe { all.GetCount() }.unwrap_or(0);
        (0..n)
            .filter_map(|i| {
                let d = unsafe { all.Item(i) }.ok()?;
                let id = device_id(&d)?;
                let name = friendly_name(&d).unwrap_or_else(|| "Speakers".into());
                Some(Output { default: default.as_deref() == Some(id.as_str()), id, name })
            })
            .collect()
    }

    /// Lists active per-application audio sessions on the default output device.
    pub fn list_app_volumes(&self) -> Vec<AppVolume> {
        let Ok(device) = (unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }) else {
            return Vec::new();
        };
        let Ok(mgr) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else {
            return Vec::new();
        };
        let Ok(list) = (unsafe { mgr.GetSessionEnumerator() }) else {
            return Vec::new();
        };
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        let mut raw = Vec::new();
        for i in 0..count {
            let Ok(ctrl) = (unsafe { list.GetSession(i) }) else { continue };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            if unsafe { ctrl2.IsSystemSoundsSession() } == S_OK {
                continue;
            }
            if unsafe { ctrl2.GetState() }.ok() == Some(AudioSessionStateExpired) {
                continue;
            }
            let pid = unsafe { ctrl2.GetProcessId() }.unwrap_or(0);
            if pid == 0 {
                continue;
            }
            let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() else { continue };
            let volume = unsafe { vol.GetMasterVolume() }.unwrap_or(1.0).clamp(0.0, 1.0);
            let muted = unsafe { vol.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
            let display = unsafe { ctrl2.GetDisplayName() }.ok().and_then(|p| unsafe {
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as _));
                s
            }).unwrap_or_default();
            let exe = super::system::exe_path(pid);
            raw.push(AppVolume { pid, name: clean_app_name(&display, exe.as_deref()), volume, muted });
        }
        aggregate_sessions(raw)
    }

    pub fn set_app_volume(&self, target_pid: u32, level: f32) -> Result<()> {
        let level = level.clamp(0.0, 1.0);
        self.for_each_app_session(target_pid, |vol| unsafe {
            vol.SetMasterVolume(level, std::ptr::null())?;
            if level > 0.0 && vol.GetMute()?.as_bool() {
                vol.SetMute(false, std::ptr::null())?;
            }
            Ok(())
        })
    }

    pub fn set_app_mute(&self, target_pid: u32, muted: bool) -> Result<()> {
        self.for_each_app_session(target_pid, |vol| unsafe { vol.SetMute(muted, std::ptr::null()) })
    }

    /// Returns lowercase executable stems that currently have a muted or 0% active audio session.
    pub fn muted_exe_stems(&self) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let Ok(device) = (unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }) else {
            return out;
        };
        let Ok(mgr) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else {
            return out;
        };
        let Ok(list) = (unsafe { mgr.GetSessionEnumerator() }) else {
            return out;
        };
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        for i in 0..count {
            let Ok(ctrl) = (unsafe { list.GetSession(i) }) else { continue };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            if unsafe { ctrl2.IsSystemSoundsSession() } == S_OK || unsafe { ctrl2.GetState() }.ok() == Some(AudioSessionStateExpired) {
                continue;
            }
            let pid = unsafe { ctrl2.GetProcessId() }.unwrap_or(0);
            let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() else { continue };
            let muted = unsafe { vol.GetMute() }.map(|b| b.as_bool()).unwrap_or(false)
                || unsafe { vol.GetMasterVolume() }.unwrap_or(1.0) <= 0.001;
            if muted
                && let Some(stem) = super::system::exe_path(pid)
                    .and_then(|p| std::path::Path::new(&p).file_stem().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()))
            {
                out.insert(stem);
            }
        }
        out
    }

    /// Adjusts volume by `delta` for sessions matching any PID in `pids` or executable stem `exe_stem`.
    /// Returns `(display_name, new_level)` when at least one active session matched.
    pub fn step_app_volume(&self, pids: &[u32], exe_stem: &str, delta: f32) -> Option<(String, f32)> {
        let device = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()? };
        let mgr: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None).ok()? };
        let list = unsafe { mgr.GetSessionEnumerator().ok()? };
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        let stem_lc = exe_stem.trim().to_ascii_lowercase();
        let mut matched: Option<(String, f32)> = None;
        for i in 0..count {
            let Ok(ctrl) = (unsafe { list.GetSession(i) }) else { continue };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            if unsafe { ctrl2.IsSystemSoundsSession() } == S_OK {
                continue;
            }
            if unsafe { ctrl2.GetState() }.ok() == Some(AudioSessionStateExpired) {
                continue;
            }
            let pid = unsafe { ctrl2.GetProcessId() }.unwrap_or(0);
            if pid == 0 {
                continue;
            }
            let pid_hit = pids.contains(&pid);
            let exe = super::system::exe_path(pid);
            let stem_hit = !stem_lc.is_empty()
                && exe
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).file_stem().and_then(|s| s.to_str()))
                    .is_some_and(|s| s.eq_ignore_ascii_case(&stem_lc));
            if !pid_hit && !stem_hit {
                continue;
            }
            let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() else { continue };
            let cur = unsafe { vol.GetMasterVolume() }.unwrap_or(1.0).clamp(0.0, 1.0);
            let next = (cur + delta).clamp(0.0, 1.0);
            let ok = unsafe {
                let r = vol.SetMasterVolume(next, std::ptr::null());
                if next > 0.0 && vol.GetMute().map(|b| b.as_bool()).unwrap_or(false) {
                    let _ = vol.SetMute(false, std::ptr::null());
                }
                r.is_ok()
            };
            if ok && matched.is_none() {
                let display = unsafe { ctrl2.GetDisplayName() }
                    .ok()
                    .and_then(|p| unsafe {
                        let s = p.to_string().ok();
                        CoTaskMemFree(Some(p.0 as _));
                        s
                    })
                    .unwrap_or_default();
                matched = Some((clean_app_name(&display, exe.as_deref()), next));
            }
        }
        matched
    }

    fn for_each_app_session(&self, target_pid: u32, mut f: impl FnMut(&ISimpleAudioVolume) -> Result<()>) -> Result<()> {
        let device = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
        let mgr: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let list = unsafe { mgr.GetSessionEnumerator()? };
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        for i in 0..count {
            let Ok(ctrl) = (unsafe { list.GetSession(i) }) else { continue };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            if unsafe { ctrl2.GetProcessId() }.unwrap_or(0) != target_pid {
                continue;
            }
            if let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() {
                let _ = f(&vol);
            }
        }
        Ok(())
    }
}

fn device_id(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn friendly_name(d: &IMMDevice) -> Option<String> {
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ).ok()?;
        let v = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        Some(v.to_string()).filter(|s| !s.is_empty())
    }
}

/// Makes `id` the default output for every role. Windows has no public API
/// for this; the policy-config COM object Windows' own sound settings use
/// does it, and may be missing on some builds.
pub fn set_default_output(id: &str) -> Support<()> {
    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
    guard(|| policy::set_default(PCWSTR(wide.as_ptr())))
}

#[allow(non_snake_case)]
mod policy {
    use windows::Win32::Media::Audio::{ERole, eCommunications, eConsole, eMultimedia};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::core::{GUID, HRESULT, IUnknown, PCWSTR, Result, interface};

    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

    /// `id` (a NUL-terminated endpoint id) becomes the default for every role.
    pub fn set_default(id: PCWSTR) -> Result<()> {
        unsafe {
            let pc: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
            for role in [eConsole, eMultimedia, eCommunications] {
                pc.SetDefaultEndpoint(id, role).ok()?;
            }
        }
        Ok(())
    }

    /// Undocumented; only `SetDefaultEndpoint` is called. The earlier slots
    /// keep the vtable layout and are never used.
    #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    unsafe trait IPolicyConfig: IUnknown {
        fn GetMixFormat(&self) -> HRESULT;
        fn GetDeviceFormat(&self) -> HRESULT;
        fn ResetDeviceFormat(&self) -> HRESULT;
        fn SetDeviceFormat(&self) -> HRESULT;
        fn GetProcessingPeriod(&self) -> HRESULT;
        fn SetProcessingPeriod(&self) -> HRESULT;
        fn GetShareMode(&self) -> HRESULT;
        fn SetShareMode(&self) -> HRESULT;
        fn GetPropertyValue(&self) -> HRESULT;
        fn SetPropertyValue(&self) -> HRESULT;
        fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_prefers_clean_display_else_capitalizes_exe_stem() {
        assert_eq!(clean_app_name("Spotify", Some(r"C:\Apps\spotify.exe")), "Spotify");
        assert_eq!(clean_app_name("@%SystemRoot%\\System32\\AudioSrv.Dll,-202", Some(r"C:\Program Files\chrome.exe")), "Chrome");
        assert_eq!(clean_app_name("", None), "Ứng dụng");
    }

    #[test]
    fn aggregates_multiple_sessions_for_same_pid() {
        let got = aggregate_sessions(vec![
            AppVolume { pid: 2, name: "Zebra".into(), volume: 0.4, muted: true },
            AppVolume { pid: 1, name: "Alpha".into(), volume: 0.2, muted: true },
            AppVolume { pid: 2, name: "Zebra".into(), volume: 0.9, muted: false },
        ]);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "Alpha");
        assert_eq!((got[1].volume, got[1].muted), (0.9, false));
    }
}
