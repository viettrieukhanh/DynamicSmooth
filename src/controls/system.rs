//! Smaller Windows switches and shortcuts for the Quick Controls tiles:
//! opening Windows' own pages and flyouts, live captions, nearby sharing,
//! energy saver and the battery.

use std::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicI32, Ordering};

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CR_SUCCESS,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING, WPARAM};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Power::{
    BATTERY_INFORMATION, BATTERY_QUERY_INFORMATION, BATTERY_STATUS, BATTERY_WAIT_STATUS, BatteryDeviceName, BatteryInformation,
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, GetSystemPowerStatus, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS,
    IOCTL_BATTERY_QUERY_TAG, POWERBROADCAST_SETTING, PowerSettingRegisterNotification, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SHGetIDListFromObject, SHOpenFolderAndSelectItems, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DEVICE_NOTIFY_CALLBACK, EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PBT_POWERSETTINGCHANGE, PostMessageW, SW_SHOWNORMAL, WM_CLOSE,
};
use windows::core::{BOOL, GUID, HSTRING, PCWSTR, PWSTR, w};

pub const VK_LWIN: u16 = 0x5B;
pub const KEYS_CAST: &[u16] = &[VK_LWIN, b'K' as u16];
pub const KEYS_PROJECT: &[u16] = &[VK_LWIN, b'P' as u16];
const LIVE_CAPTIONS_EXE: &str = "LiveCaptions.exe";
const CDP_KEY: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\CDP");
const NEAR_SHARE: windows::core::PCWSTR = w!("NearShareChannelUserAuthzPolicy");
/// Nearby sharing with "My devices only", what Windows' tile turns on.
const NEAR_SHARE_MY_DEVICES: u32 = 1;
const NO_BATTERY: u8 = 128;
const UNKNOWN_PERCENT: u8 = 255;

/// Presses `keys` together: down in order, up in reverse.
pub fn key_sequence(keys: &[u16]) -> Vec<(u16, bool)> {
    keys.iter().map(|k| (*k, false)).chain(keys.iter().rev().map(|k| (*k, true))).collect()
}

pub fn send_keys(keys: &[u16]) {
    let inputs: Vec<INPUT> = key_sequence(keys)
        .into_iter()
        .map(|(vk, up)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
            },
        })
        .collect();
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Opens a Windows page or flyout (`ms-settings:…`, `ms-availablenetworks:`).
pub fn open(target: &str) {
    unsafe {
        // Another program shows the page: it may come to the front for this
        // click, or it would open behind the window in use.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
    }
}

/// Opens the folder `path` is in, with it selected.
pub fn show_in_folder(path: &str) {
    let shown = || -> windows::core::Result<()> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let list = SHGetIDListFromObject(&item)?;
            let done = SHOpenFolderAndSelectItems(list, None, 0);
            CoTaskMemFree(Some(list as *const _));
            done
        }
    };
    if let Err(e) = shown() {
        crate::log::debug(&format!("showing a file in its folder failed: {e}"));
    }
}

/// (percent, charging) from GetSystemPowerStatus fields; None without a battery.
pub fn battery_from(flag: u8, percent: u8, ac_line: u8) -> Option<(u8, bool)> {
    if flag & NO_BATTERY != 0 || percent == UNKNOWN_PERCENT {
        return None;
    }
    Some((percent.min(100), ac_line == 1))
}

pub fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    battery_from(s.BatteryFlag, s.BatteryLifePercent, s.ACLineStatus)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtraBattery {
    pub name: String,
    pub percent: u8,
}

const GUID_DEVINTERFACE_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);

/// Reads battery percentages from non-ACPI Windows Battery interfaces
/// (e.g. USB/2.4GHz HID peripherals that implement Windows HID Battery).
pub fn extra_batteries() -> Vec<ExtraBattery> {
    let paths = unsafe {
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(&mut len, &GUID_DEVINTERFACE_BATTERY, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS
            || len <= 1
        {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(&GUID_DEVINTERFACE_BATTERY, PCWSTR::null(), &mut buf, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect::<Vec<_>>()
    };
    let mut out = Vec::new();
    for path in paths {
        let lower = path.to_ascii_lowercase();
        if lower.contains("acpi#pnp0c0a") {
            continue;
        }
        if let Some(b) = read_hid_battery(&path) {
            out.push(b);
        }
    }
    out
}

fn read_hid_battery(path: &str) -> Option<ExtraBattery> {
    unsafe {
        let h = CreateFileW(
            &HSTRING::from(path),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;
        let res = (|| -> Option<ExtraBattery> {
            let wait = 0u32;
            let mut tag = 0u32;
            let mut ret = 0u32;
            DeviceIoControl(
                h,
                IOCTL_BATTERY_QUERY_TAG,
                Some((&wait as *const u32).cast()),
                size_of::<u32>() as u32,
                Some((&mut tag as *mut u32).cast()),
                size_of::<u32>() as u32,
                Some(&mut ret),
                None,
            )
            .ok()?;
            if tag == 0 {
                return None;
            }
            let bqi_info = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryInformation, AtRate: 0 };
            let mut info = BATTERY_INFORMATION::default();
            DeviceIoControl(
                h,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some((&bqi_info as *const BATTERY_QUERY_INFORMATION).cast()),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some((&mut info as *mut BATTERY_INFORMATION).cast()),
                size_of::<BATTERY_INFORMATION>() as u32,
                Some(&mut ret),
                None,
            )
            .ok()?;
            if info.FullChargedCapacity == 0 || info.FullChargedCapacity == u32::MAX {
                return None;
            }
            let bws = BATTERY_WAIT_STATUS { BatteryTag: tag, ..Default::default() };
            let mut status = BATTERY_STATUS::default();
            DeviceIoControl(
                h,
                IOCTL_BATTERY_QUERY_STATUS,
                Some((&bws as *const BATTERY_WAIT_STATUS).cast()),
                size_of::<BATTERY_WAIT_STATUS>() as u32,
                Some((&mut status as *mut BATTERY_STATUS).cast()),
                size_of::<BATTERY_STATUS>() as u32,
                Some(&mut ret),
                None,
            )
            .ok()?;
            if status.Capacity == u32::MAX {
                return None;
            }
            let percent = ((u64::from(status.Capacity) * 100) / u64::from(info.FullChargedCapacity)).min(100) as u8;
            let bqi_name = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryDeviceName, AtRate: 0 };
            let mut name_buf = [0u16; 128];
            let name = if DeviceIoControl(
                h,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some((&bqi_name as *const BATTERY_QUERY_INFORMATION).cast()),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some(name_buf.as_mut_ptr().cast()),
                size_of_val(&name_buf) as u32,
                Some(&mut ret),
                None,
            )
            .is_ok()
            {
                let end = name_buf.iter().position(|c| *c == 0).unwrap_or((ret as usize / 2).min(name_buf.len()));
                let s = String::from_utf16_lossy(&name_buf[..end]).trim().to_string();
                if s.is_empty() { "Thiết bị HID".into() } else { s }
            } else {
                "Thiết bị HID".into()
            };
            Some(ExtraBattery { name, percent })
        })();
        let _ = CloseHandle(h);
        res
    }
}

/// GUID_ENERGY_SAVER_STATUS: 0 off, 1 standard, 2 high savings.
const GUID_ENERGY_SAVER_STATUS: GUID = GUID::from_u128(0x550e8400_e29b_41d4_a716_446655440000);
/// The notification state Windows' own Energy saver switch publishes
/// (seen in SettingsHandlers_OneCore_BatterySaver.dll): 1 on, 2 off.
const WNF_ENERGY_SAVER_OVERRIDE: u64 = 0x41C6_013D_A3BC_3075;
/// The latest status Windows sent, -1 before the first.
static SAVER_STATUS: AtomicI32 = AtomicI32::new(-1);

pub fn saver_override(on: bool) -> u32 {
    if on { 1 } else { 2 }
}

pub fn saver_on(status: i32) -> Option<bool> {
    (status >= 0).then_some(status > 0)
}

unsafe extern "system" fn on_saver_status(_ctx: *const c_void, kind: u32, setting: *const c_void) -> u32 {
    if kind == PBT_POWERSETTINGCHANGE && !setting.is_null() {
        let s = unsafe { &*setting.cast::<POWERBROADCAST_SETTING>() };
        if s.PowerSetting == GUID_ENERGY_SAVER_STATUS && s.DataLength >= 4 {
            let v = unsafe { std::ptr::read_unaligned(s.Data.as_ptr().cast::<i32>()) };
            SAVER_STATUS.store(v, Ordering::Relaxed);
        }
    }
    0
}

/// Subscribes once, for the life of the app; Windows calls back straight
/// away with the current status and again on every change.
fn watch_saver_status() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let params = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(on_saver_status), Context: std::ptr::null_mut() }));
        let mut handle = std::ptr::null_mut();
        let recipient = HANDLE(std::ptr::from_mut(params).cast());
        let r = unsafe { PowerSettingRegisterNotification(&GUID_ENERGY_SAVER_STATUS, DEVICE_NOTIFY_CALLBACK, recipient, &mut handle) };
        if r.0 != 0 {
            crate::log::debug(&format!("energy saver status subscription failed: {}", r.0));
        }
    });
}

/// Energy saver's live status (WinRT's PowerManager can report a stale one).
pub fn energy_saver() -> Option<bool> {
    watch_saver_status();
    saver_on(SAVER_STATUS.load(Ordering::Relaxed))
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtUpdateWnfStateData(name: *const u64, buffer: *const c_void, length: u32, type_id: *const c_void, scope: *const c_void, stamp: u32, check: u32) -> i32;
}

/// Publishes a Windows notification state (WNF), as Windows' own switches do.
pub fn publish_wnf(name: u64, data: &[u8]) -> Result<(), String> {
    let len = u32::try_from(data.len()).map_err(|_| "notification too large".to_string())?;
    let buf = if data.is_empty() { std::ptr::null() } else { data.as_ptr().cast() };
    let status = unsafe { NtUpdateWnfStateData(&name, buf, len, std::ptr::null(), std::ptr::null(), 0, 0) };
    if status < 0 { Err(format!("Windows refused the change ({status:#x})")) } else { Ok(()) }
}

/// Turns Energy saver on or off the way Windows' Settings switch does.
pub fn set_energy_saver(on: bool) -> Result<(), String> {
    publish_wnf(WNF_ENERGY_SAVER_OVERRIDE, &saver_override(on).to_le_bytes())
}

#[repr(C)]
struct SpiHead {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UNICODE_STRING,
    base_priority: i32,
    unique_process_id: usize,
}
const _: () = assert!(std::mem::offset_of!(SpiHead, image_name) == 56);
const _: () = assert!(std::mem::offset_of!(SpiHead, unique_process_id) == 80);

pub struct ProcEntry {
    pub pid: u32,
    pub image: String,
}

/// Reusable buffer for listing running processes (one syscall per read).
#[derive(Default)]
pub struct ProcReader {
    buf: Vec<u64>,
}

impl ProcReader {
    /// Every running process except the System Idle Process (pid 0).
    pub fn read(&mut self) -> Vec<ProcEntry> {
        if self.buf.is_empty() {
            self.buf = vec![0; 64 * 1024];
        }
        loop {
            let bytes = (self.buf.len() * 8) as u32;
            let mut needed = 0u32;
            let st = unsafe { NtQuerySystemInformation(SystemProcessInformation, self.buf.as_mut_ptr().cast(), bytes, &mut needed) };
            if st == STATUS_INFO_LENGTH_MISMATCH {
                self.buf = vec![0; (needed as usize + 64 * 1024) / 8];
                continue;
            }
            if st.is_err() {
                return Vec::new();
            }
            return unsafe { parse_spi(self.buf.as_ptr().cast(), bytes as usize) };
        }
    }
}

unsafe fn parse_spi(base: *const u8, len: usize) -> Vec<ProcEntry> {
    let mut out = Vec::with_capacity(400);
    let mut off = 0usize;
    loop {
        if off + size_of::<SpiHead>() > len {
            break;
        }
        let e = unsafe { &*(base.add(off) as *const SpiHead) };
        let pid = e.unique_process_id as u32;
        if pid != 0 {
            let name = &e.image_name;
            let image = if name.Buffer.is_null() || name.Length == 0 {
                if pid == 4 { "System".to_string() } else { String::new() }
            } else {
                let s = unsafe { std::slice::from_raw_parts(name.Buffer.0, name.Length as usize / 2) };
                String::from_utf16_lossy(s)
            };
            out.push(ProcEntry { pid, image });
        }
        if e.next_entry_offset == 0 {
            break;
        }
        off += e.next_entry_offset as usize;
    }
    out
}

fn pids_of(exe: &str, procs: &mut ProcReader) -> Vec<u32> {
    procs.read().into_iter().filter(|p| p.image.eq_ignore_ascii_case(exe)).map(|p| p.pid).collect()
}

/// Full Win32 path of a process's exe (None for protected processes).
pub fn exe_path(pid: u32) -> Option<String> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let r = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(h);
    }
    r.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// True when we are denied PROCESS_TERMINATE (elevated or another user).
pub fn needs_admin(pid: u32) -> bool {
    match unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            false
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

pub fn live_captions(procs: &mut ProcReader) -> bool {
    !pids_of(LIVE_CAPTIONS_EXE, procs).is_empty()
}

/// `name` inside the Windows System32 folder, as a full path, so a file of
/// the same name elsewhere (e.g. next to our exe) is never the one started.
pub fn system32(name: &str) -> Option<String> {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (n > 0 && n < buf.len()).then(|| format!("{}\\{name}",String::from_utf16_lossy(&buf[..n])))
}

pub fn set_live_captions(on: bool, procs: &mut ProcReader) {
    set_app_running(LIVE_CAPTIONS_EXE, on, procs);
}

/// Starts a Windows app from System32, or closes its windows (as its own
/// close button would).
pub fn set_app_running(exe: &str, on: bool, procs: &mut ProcReader) {
    if on {
        if let Some(path) = system32(exe) {
            open(&path);
        }
        return;
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let pids = unsafe { &*(l.0 as *const Vec<u32>) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pids.contains(&pid) && unsafe { IsWindowVisible(h) }.as_bool() {
            unsafe {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        BOOL(1)
    }
    let pids = pids_of(exe, procs);
    if !pids.is_empty() {
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&pids as *const Vec<u32> as isize));
        }
    }
}

/// Nearby sharing on (any audience) or off; Some(false) when never set.
pub fn nearby() -> Option<bool> {
    let mut v = 0u32;
    let mut len = size_of::<u32>() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, CDP_KEY, NEAR_SHARE, RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut len)) };
    Some(r.is_ok() && v != 0)
}

pub fn set_nearby(on: bool) -> Result<(), String> {
    super::registry::write_number(CDP_KEY, NEAR_SHARE, if on { NEAR_SHARE_MY_DEVICES } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_saver_sends_the_settings_switch_values_and_reads_any_saving_level_as_on() {
        assert_eq!(saver_override(true), 1);
        assert_eq!(saver_override(false), 2);
        assert_eq!(saver_on(-1), None);
        assert_eq!(saver_on(0), Some(false));
        assert_eq!(saver_on(1), Some(true));
        assert_eq!(saver_on(2), Some(true));
    }

    #[test]
    fn shortcut_keys_go_down_in_order_and_up_in_reverse() {
        assert_eq!(key_sequence(KEYS_CAST), [(VK_LWIN, false), (b'K' as u16, false), (b'K' as u16, true), (VK_LWIN, true)]);
    }

    #[test]
    fn live_captions_starts_from_its_full_system32_path() {
        let p = system32(LIVE_CAPTIONS_EXE).expect("system folder");
        assert!(p.to_ascii_lowercase().ends_with(r"\system32\livecaptions.exe"), "{p}");
        assert_eq!(&p[1..3], r":\");
    }

    #[test]
    fn battery_is_none_without_one_and_reports_charging() {
        assert_eq!(battery_from(NO_BATTERY, 100, 1), None);
        assert_eq!(battery_from(0, UNKNOWN_PERCENT, 0), None);
        assert_eq!(battery_from(8, 83, 1), Some((83, true)));
        assert_eq!(battery_from(0, 40, 0), Some((40, false)));
    }
}
