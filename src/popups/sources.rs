//! Where popups come from. Each source only sends `AppEvent`s; the app
//! decides whether to show them (`popups.*` flags) and how.
//!
//! - Volume / mic: `IAudioEndpointVolumeCallback` on the default render and
//!   capture endpoints, re-bound when the default device changes.
//! - Caps lock: raw keyboard input (`RIDEV_INPUTSINK`) delivered as `WM_INPUT`.
//! - Brightness: `GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS` power notifications.
//! - Bluetooth: `DeviceWatcher`s on connected Classic and LE devices.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::{BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationUpdate, DeviceWatcher};
use windows::Foundation::Collections::IMapView;
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
};
use windows::Win32::System::SystemServices::GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE,
    RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE, RI_KEY_BREAK};
use windows::core::{HSTRING, IInspectable, Interface, PCWSTR, Result, implement};

use crate::events::{AppEvent, EventSender};
use crate::log;

// ---------------------------------------------------------------- audio

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback {
    tx: EventSender,
    capture: bool,
    /// Last mute state seen (-1 = unknown) so the mic reports changes only.
    last_muted: AtomicI8,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // SAFETY: the audio service passes a valid pointer for the call.
        let Some(d) = (unsafe { data.as_ref() }) else { return Ok(()) };
        let muted = d.bMuted.as_bool();
        if self.capture {
            let prev = self.last_muted.swap(muted as i8, Ordering::Relaxed);
            if prev != muted as i8 {
                self.tx.send(AppEvent::MicMuted(muted));
            }
        } else {
            self.tx.send(AppEvent::Volume { level: d.fMasterVolume, muted });
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceCallback {
    tx: EventSender,
}

impl IMMNotificationClient_Impl for DeviceCallback_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        // Fires once per role; one is enough. Re-binding happens on the UI
        // thread (registering from inside this callback is not allowed).
        if role == eConsole {
            self.tx.send(AppEvent::AudioDeviceChanged);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

struct Bound {
    endpoint: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl Drop for Bound {
    fn drop(&mut self) {
        unsafe {
            let _ = self.endpoint.UnregisterControlChangeNotify(&self.callback);
        }
    }
}

/// Volume and mic-mute watcher for the default devices.
pub struct AudioWatch {
    tx: EventSender,
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    render: Option<Bound>,
    capture: Option<Bound>,
}

impl AudioWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IMMNotificationClient = DeviceCallback { tx: tx.clone() }.into();
            enumerator.RegisterEndpointNotificationCallback(&client)?;
            let mut w = AudioWatch { tx, enumerator, client, render: None, capture: None };
            w.rebind();
            Ok(w)
        }
    }

    /// (Re)binds to the current default render and capture endpoints.
    pub fn rebind(&mut self) {
        self.render = self.bind(eRender, false);
        self.capture = self.bind(eCapture, true);
    }

    fn bind(&self, flow: EDataFlow, capture: bool) -> Option<Bound> {
        unsafe {
            let device = self.enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
            let muted = endpoint.GetMute().map(|m| m.as_bool() as i8).unwrap_or(-1);
            let callback: IAudioEndpointVolumeCallback =
                VolumeCallback { tx: self.tx.clone(), capture, last_muted: AtomicI8::new(muted) }.into();
            if let Err(e) = endpoint.RegisterControlChangeNotify(&callback) {
                log::debug(&format!("volume notify failed: {e}"));
                return None;
            }
            Some(Bound { endpoint, callback })
        }
    }
}

impl Drop for AudioWatch {
    fn drop(&mut self) {
        self.render = None;
        self.capture = None;
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

// ------------------------------------------------------------ caps lock

/// Asks for keyboard raw input even while another app has focus.
pub fn register_caps_lock(hwnd: HWND) -> Result<()> {
    let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
    unsafe { RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) }
}

/// Stops raw keyboard input (caps lock popups turned off).
pub fn unregister_caps_lock() {
    let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
    unsafe {
        let _ = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32);
    }
}

/// From `WM_INPUT`: on a Caps Lock key release, the new caps lock state.
pub fn caps_lock_from_raw_input(lparam: LPARAM) -> Option<bool> {
    unsafe {
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some(&mut raw as *mut _ as *mut _),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        );
        if got == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
            return None;
        }
        let kb = raw.data.keyboard;
        if kb.VKey != VK_CAPITAL.0 || (kb.Flags as u32 & RI_KEY_BREAK) == 0 {
            return None;
        }
        Some(GetKeyState(VK_CAPITAL.0 as i32) & 1 == 1)
    }
}

// ----------------------------------------------------------- brightness

/// Registers for brightness changes; Windows sends the current value once
/// right away, which the caller should ignore.
pub fn register_brightness(hwnd: HWND) -> Option<HPOWERNOTIFY> {
    unsafe {
        RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
        .ok()
    }
}

pub fn unregister_brightness(h: HPOWERNOTIFY) {
    unsafe {
        let _ = UnregisterPowerSettingNotification(h);
    }
}

/// From `WM_POWERBROADCAST`: the new brightness percentage, if that's what it is.
pub fn brightness_from_broadcast(wparam: WPARAM, lparam: LPARAM) -> Option<u8> {
    if wparam.0 as u32 != PBT_POWERSETTINGCHANGE {
        return None;
    }
    // SAFETY: for PBT_POWERSETTINGCHANGE, lparam points at a POWERBROADCAST_SETTING.
    let s = unsafe { (lparam.0 as *const POWERBROADCAST_SETTING).as_ref()? };
    if s.PowerSetting != GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS || s.DataLength < 4 {
        return None;
    }
    let v = unsafe { std::ptr::read_unaligned(s.Data.as_ptr() as *const u32) };
    Some(v.min(100) as u8)
}

// ------------------------------------------------------------ bluetooth

/// `DEVPKEY_Bluetooth_Battery`, when the device exposes it.
const BATTERY_KEY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
const AEP_CONNECTED_KEY: &str = "System.Devices.Aep.IsConnected";
const AEP_ADDR_KEY: &str = "System.Devices.Aep.DeviceAddress";
const BT_DEDUP_WINDOW: Duration = Duration::from_millis(2500);
const BT_BATTERY_RETRY_DELAY: Duration = Duration::from_millis(700);

#[derive(Clone, Debug)]
struct TrackedBt {
    name: String,
    addr_hint: String,
    connected: bool,
    connected_at: Option<Instant>,
}

#[derive(Default)]
struct BtWatchState {
    devices: HashMap<String, TrackedBt>,
    /// `(connected, emitted_at, had_battery)` per normalized device key to
    /// coalesce Classic + BLE dual-mode duplicates within `BT_DEDUP_WINDOW`.
    last_emit: HashMap<String, (bool, Instant, bool)>,
}

impl BtWatchState {
    fn should_emit(&mut self, key: &str, connected: bool, has_battery: bool, now: Instant) -> bool {
        if let Some(&(prev_conn, at, prev_bat)) = self.last_emit.get(key) {
            if prev_conn == connected && now.duration_since(at) < BT_DEDUP_WINDOW {
                // Allow one follow-up emission when late battery arrives for a fresh connection.
                if !(connected && !prev_bat && has_battery) {
                    return false;
                }
            }
        }
        self.last_emit.insert(key.to_string(), (connected, now, has_battery));
        true
    }
}

fn bt_dedup_key(name: &str) -> String {
    crate::controls::bluetooth::strip_le_prefix(name).to_ascii_lowercase()
}

/// Watches paired Bluetooth Classic and LE devices for connect and disconnect
/// transitions, enriching icons and late-arriving PnP battery readings.
pub struct BluetoothWatch {
    watchers: Vec<DeviceWatcher>,
}

impl BluetoothWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        let selectors = [
            BluetoothDevice::GetDeviceSelectorFromPairingState(true)?,
            BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)?,
        ];
        let state = Arc::new(Mutex::new(BtWatchState::default()));
        let mut watchers = Vec::new();
        for sel in selectors {
            let props: windows::Foundation::Collections::IIterable<HSTRING> =
                vec![HSTRING::from(AEP_CONNECTED_KEY), HSTRING::from(AEP_ADDR_KEY), HSTRING::from(BATTERY_KEY)].into();
            let w = DeviceInformation::CreateWatcherAqsFilterAndAdditionalProperties(&sel, &props)?;
            let ready = Arc::new(AtomicBool::new(false));

            {
                let r = ready.clone();
                w.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
                    r.store(true, Ordering::Relaxed);
                    Ok(())
                }))?;
            }
            {
                let r = ready.clone();
                let st = state.clone();
                let tx = tx.clone();
                w.Added(&TypedEventHandler::new(move |_, info: windows::core::Ref<DeviceInformation>| {
                    let Some(info) = info.as_ref() else { return Ok(()) };
                    let Ok(id) = info.Id().map(|s| s.to_string_lossy()) else { return Ok(()) };
                    let name = info.Name().map(|n| n.to_string_lossy()).unwrap_or_default();
                    if name.trim().is_empty() {
                        return Ok(());
                    }
                    let props = info.Properties().ok();
                    let connected = props.as_ref().and_then(|p| read_bool_prop(p, AEP_CONNECTED_KEY)).unwrap_or(false);
                    let addr_hint = props
                        .as_ref()
                        .and_then(|p| read_string_prop(p, AEP_ADDR_KEY))
                        .unwrap_or_else(|| id.clone());
                    let winrt_bat = props.as_ref().and_then(|p| read_u8_prop(p, BATTERY_KEY));
                    let should_send = {
                        let mut guard = st.lock().unwrap();
                        let now = Instant::now();
                        guard.devices.insert(
                            id,
                            TrackedBt {
                                name: name.clone(),
                                addr_hint: addr_hint.clone(),
                                connected,
                                connected_at: connected.then_some(now),
                            },
                        );
                        r.load(Ordering::Relaxed) && connected
                    };
                    if should_send {
                        emit_bt_event(&st, &tx, &name, &addr_hint, true, winrt_bat);
                    }
                    Ok(())
                }))?;
            }
            {
                let r = ready.clone();
                let st = state.clone();
                let tx = tx.clone();
                w.Updated(&TypedEventHandler::new(move |_, upd: windows::core::Ref<DeviceInformationUpdate>| {
                    let Some(upd) = upd.as_ref() else { return Ok(()) };
                    let Ok(id) = upd.Id().map(|s| s.to_string_lossy()) else { return Ok(()) };
                    let props = upd.Properties().ok();
                    let new_conn = props.as_ref().and_then(|p| read_bool_prop(p, AEP_CONNECTED_KEY));
                    let winrt_bat = props.as_ref().and_then(|p| read_u8_prop(p, BATTERY_KEY));
                    let transition = {
                        let mut guard = st.lock().unwrap();
                        let Some(dev) = guard.devices.get_mut(&id) else { return Ok(()) };
                        let old_conn = dev.connected;
                        let now = Instant::now();
                        if let Some(c) = new_conn {
                            dev.connected = c;
                            dev.connected_at = c.then_some(now);
                        }
                        if !r.load(Ordering::Relaxed) {
                            None
                        } else if let Some(c) = new_conn && c != old_conn {
                            Some((dev.name.clone(), dev.addr_hint.clone(), c))
                        } else if dev.connected
                            && winrt_bat.is_some()
                            && dev.connected_at.is_some_and(|t| now.duration_since(t) < Duration::from_secs(5))
                        {
                            Some((dev.name.clone(), dev.addr_hint.clone(), true))
                        } else {
                            None
                        }
                    };
                    if let Some((name, addr_hint, connected)) = transition {
                        emit_bt_event(&st, &tx, &name, &addr_hint, connected, winrt_bat);
                    }
                    Ok(())
                }))?;
            }
            {
                let r = ready.clone();
                let st = state.clone();
                let tx = tx.clone();
                w.Removed(&TypedEventHandler::new(move |_, upd: windows::core::Ref<DeviceInformationUpdate>| {
                    let Some(upd) = upd.as_ref() else { return Ok(()) };
                    let Ok(id) = upd.Id().map(|s| s.to_string_lossy()) else { return Ok(()) };
                    let removed = st.lock().unwrap().devices.remove(&id);
                    if r.load(Ordering::Relaxed)
                        && let Some(dev) = removed
                        && dev.connected
                    {
                        emit_bt_event(&st, &tx, &dev.name, &dev.addr_hint, false, None);
                    }
                    Ok(())
                }))?;
            }

            w.Start()?;
            watchers.push(w);
        }
        Ok(BluetoothWatch { watchers })
    }
}

fn emit_bt_event(
    state: &Arc<Mutex<BtWatchState>>,
    tx: &EventSender,
    name: &str,
    addr_hint: &str,
    connected: bool,
    winrt_bat: Option<u8>,
) {
    let (kind, pnp_bat) = crate::controls::bluetooth::device_info_hint(Some(addr_hint), name);
    let battery = if connected { winrt_bat.or(pnp_bat) } else { None };
    let key = bt_dedup_key(name);
    let now = Instant::now();
    if !state.lock().unwrap().should_emit(&key, connected, battery.is_some(), now) {
        return;
    }
    tx.send(AppEvent::Bluetooth { name: name.to_string(), connected, battery, kind });
    if connected && battery.is_none() {
        let st = state.clone();
        let tx = tx.clone();
        let name = name.to_string();
        let addr_hint = addr_hint.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(BT_BATTERY_RETRY_DELAY);
            let (kind, late_bat) = crate::controls::bluetooth::device_info_hint(Some(&addr_hint), &name);
            let Some(pct) = late_bat else { return };
            if st.lock().unwrap().should_emit(&bt_dedup_key(&name), true, true, Instant::now()) {
                tx.send(AppEvent::Bluetooth { name, connected: true, battery: Some(pct), kind });
            }
        });
    }
}

fn read_u8_prop(props: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<u8> {
    let v: IInspectable = props.Lookup(&HSTRING::from(key)).ok()?;
    let r: IReference<u8> = v.cast().ok()?;
    r.Value().ok().filter(|&b| b <= 100)
}

fn read_bool_prop(props: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<bool> {
    let v: IInspectable = props.Lookup(&HSTRING::from(key)).ok()?;
    let r: IReference<bool> = v.cast().ok()?;
    r.Value().ok()
}

fn read_string_prop(props: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<String> {
    let v: IInspectable = props.Lookup(&HSTRING::from(key)).ok()?;
    let r: IReference<HSTRING> = v.cast().ok()?;
    r.Value().ok().map(|s| s.to_string_lossy()).filter(|s| !s.is_empty())
}

impl Drop for BluetoothWatch {
    fn drop(&mut self) {
        for w in &self.watchers {
            let _ = w.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_coalesces_dual_mode_and_allows_late_battery_fill() {
        let mut st = BtWatchState::default();
        let t0 = Instant::now();
        let key = bt_dedup_key("LE_WH-1000XM4");
        assert_eq!(key, "wh-1000xm4");
        assert!(st.should_emit(&key, true, false, t0));
        // Duplicate connect without battery within window is suppressed.
        assert!(!st.should_emit(&key, true, false, t0 + Duration::from_millis(200)));
        // Late battery arrival is allowed once.
        assert!(st.should_emit(&key, true, true, t0 + Duration::from_millis(700)));
        assert!(!st.should_emit(&key, true, true, t0 + Duration::from_millis(900)));
        // Opposite transition (disconnect) is always emitted immediately.
        assert!(st.should_emit(&key, false, false, t0 + Duration::from_millis(1000)));
    }
}
