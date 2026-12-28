//! The Bluetooth device list shown inside the island: paired devices, which
//! are connected, and connect/disconnect for headphones and speakers.
//!
//! The list comes from Windows' own record of paired devices (the classic
//! Bluetooth calls): its device search can take half a minute after
//! Bluetooth is turned on, and was often late to say a device connected.
//!
//! Windows has no public "connect this paired device" call. For audio
//! devices the Bluetooth audio driver takes a one-shot reconnect or
//! disconnect request on its kernel-streaming filter, which is what this
//! uses; other devices (mice, keyboards) connect by themselves when used.

use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_ID_ListW,
    CM_Get_Device_ID_List_SizeW, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CM_Get_DevNode_PropertyW,
    CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROP_TYPE_BYTE};
use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice,
};
use windows::Win32::Foundation::{CloseHandle, DEVPROPKEY, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::{GUID, HSTRING, PCWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtKind {
    Headphones,
    Speaker,
    Mouse,
    Keyboard,
    Generic,
}

impl BtKind {
    /// Segoe MDL2 / Fluent glyph matching the device category.
    pub fn glyph(self) -> char {
        match self {
            Self::Headphones => '\u{E7F6}',
            Self::Speaker => '\u{E7F5}',
            Self::Mouse => '\u{E962}',
            Self::Keyboard => '\u{E765}',
            Self::Generic => '\u{E702}',
        }
    }
}

/// Infers device category from Bluetooth Class of Device (`ulClassofDevice`) and name.
pub fn classify_device(cod: Option<u32>, name: &str) -> BtKind {
    if let Some(c) = cod.filter(|&v| v != 0) {
        let major = (c >> 8) & 0x1F;
        match major {
            // Audio/Video
            0x04 => {
                let minor = (c >> 2) & 0x3F;
                return if matches!(minor, 0x05 | 0x08 | 0x0A) {
                    BtKind::Speaker
                } else {
                    BtKind::Headphones
                };
            }
            // Peripheral (HID): bits 6..7 distinguish keyboard (1) vs pointing/mouse (2).
            0x05 => match (c >> 6) & 0x03 {
                2 => return BtKind::Mouse,
                1 | 3 => return BtKind::Keyboard,
                _ => {}
            },
            _ => {}
        }
    }
    let lower = name.to_ascii_lowercase();
    if ["airpods", "buds", "headphone", "headset", "earbud", "earphone", "pods", "wh-", "wf-", "tai nghe"]
        .iter()
        .any(|k| lower.contains(k))
    {
        return BtKind::Headphones;
    }
    if ["speaker", "soundbar", "jbl", "marshall", "bose", "boom", "loa"]
        .iter()
        .any(|k| lower.contains(k))
    {
        return BtKind::Speaker;
    }
    if ["mouse", "chuột", "mx master", "mx anywhere", "superlight", "viper", "deathadder", "g304", "g305", "basilisk"]
        .iter()
        .any(|k| lower.contains(k))
    {
        return BtKind::Mouse;
    }
    if ["keyboard", "keychron", "kbd", "hhkb", "bàn phím"].iter().any(|k| lower.contains(k)) {
        return BtKind::Keyboard;
    }
    BtKind::Generic
}

#[derive(Clone, Debug, PartialEq)]
pub struct BtDevice {
    /// "00:11:22:aa:bb:cc".
    pub address: String,
    pub name: String,
    pub connected: bool,
    /// Headphones or a speaker: these can be connected from the list.
    pub audio: bool,
    /// Battery percentage (0..=100) when Windows exposes DEVPKEY_Bluetooth_Battery.
    pub battery: Option<u8>,
}

/// Whether a kernel-streaming filter path belongs to the Bluetooth device
/// with `address` (paths carry the address as 12 hex digits).
pub fn address_in_path(address: &str, path: &str) -> bool {
    let hex: String = address.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_ascii_lowercase();
    let path = path.to_ascii_lowercase();
    hex.len() == 12 && (path.contains("bthenum") || path.contains("bthhfenum") || path.contains("bthle")) && path.contains(&hex)
}

/// `DEVPKEY_Bluetooth_Battery` (`{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2`).
const DEVPKEY_BT_BATTERY: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5), pid: 2 };

/// Reads `DEVPKEY_Bluetooth_Battery` from present Bluetooth PnP devnodes.
fn pnp_batteries() -> Vec<(String, u8)> {
    let mut out = Vec::new();
    for enumerator in [w!("BTHENUM"), w!("BTHLEDevice"), w!("BTHLE")] {
        let flags = CM_GETIDLIST_FILTER_PRESENT | CM_GETIDLIST_FILTER_ENUMERATOR;
        let mut len = 0u32;
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, enumerator, flags) } != CR_SUCCESS || len <= 1 {
            continue;
        }
        let mut buf = vec![0u16; len as usize];
        if unsafe { CM_Get_Device_ID_ListW(enumerator, &mut buf, flags) } != CR_SUCCESS {
            continue;
        }
        for id in buf.split(|c| *c == 0).filter(|s| !s.is_empty()) {
            let mut devinst = 0u32;
            if unsafe { CM_Locate_DevNodeW(&mut devinst, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
                continue;
            }
            let mut prop_type = DEVPROPTYPE::default();
            let mut val = 0u8;
            let mut size = size_of::<u8>() as u32;
            let r = unsafe { CM_Get_DevNode_PropertyW(devinst, &DEVPKEY_BT_BATTERY, &mut prop_type, Some(&mut val), &mut size, 0) };
            if r == CR_SUCCESS && prop_type == DEVPROP_TYPE_BYTE && size == 1 && val <= 100 {
                out.push((String::from_utf16_lossy(id), val));
            }
        }
    }
    out
}

fn battery_for(address: &str, bats: &[(String, u8)]) -> Option<u8> {
    bats.iter().find(|(id, _)| address_in_path(address, id)).map(|(_, pct)| *pct)
}

const KSCATEGORY_AUDIO: GUID = GUID::from_u128(0x6994ad04_93ef_11d0_a3cc_00a0c9223196);
const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7fa06c40_b8f6_4c7e_8556_e8c33a12e54d);
const ONESHOT_RECONNECT: u32 = 0;
const ONESHOT_DISCONNECT: u32 = 1;
const KSPROPERTY_TYPE_GET: u32 = 1;
const IOCTL_KS_PROPERTY: u32 = 0x002F_0003;

#[repr(C)]
struct KsProperty {
    set: GUID,
    id: u32,
    flags: u32,
}

/// Kernel-streaming audio filter paths (headphones and speakers among them).
fn audio_filters() -> Vec<String> {
    unsafe {
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(&mut len, &KSCATEGORY_AUDIO, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(&KSCATEGORY_AUDIO, PCWSTR::null(), &mut buf, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }
}

/// Association endpoints (paired or nearby devices) matching `aqs`, with
/// the extra `props` read.
pub fn aep_find(aqs: &str, props: &[&str]) -> Vec<DeviceInformation> {
    let props: Vec<HSTRING> = props.iter().map(|p| HSTRING::from(*p)).collect();
    let props = windows::Foundation::Collections::IIterable::<HSTRING>::from(props);
    DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(aqs), &props, DeviceInformationKind::AssociationEndpoint)
        .and_then(|op| op.join())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

/// "a1:b2:c3:d4:e5:f6" for a device address as Windows keeps it.
fn address_text(raw: u64) -> String {
    (0..6).rev().map(|i| format!("{:02x}", (raw >> (8 * i)) & 0xFF)).collect::<Vec<_>>().join(":")
}

fn name_text(raw: &[u16]) -> String {
    let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..end])
}

/// `(address, name, connected, class_of_device)` of each paired device, from Windows' record:
/// no search, so it answers at once.
fn paired() -> Vec<(String, String, bool, u32)> {
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        fReturnUnknown: false.into(),
        fReturnConnected: true.into(),
        fIssueInquiry: false.into(),
        cTimeoutMultiplier: 0,
        hRadio: HANDLE::default(),
    };
    let fresh = || BLUETOOTH_DEVICE_INFO { dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32, ..Default::default() };
    let mut info = fresh();
    let mut out: Vec<(String, String, bool, u32)> = Vec::new();
    unsafe {
        // None paired, or no Bluetooth at all.
        let Ok(find) = BluetoothFindFirstDevice(&params, &mut info) else { return out };
        loop {
            if info.fRemembered.as_bool() || info.fAuthenticated.as_bool() {
                let address = address_text(info.Address.Anonymous.ullLong);
                if !out.iter().any(|d| d.0 == address) {
                    out.push((address, name_text(&info.szName), info.fConnected.as_bool(), info.ulClassofDevice));
                }
            }
            info = fresh();
            if BluetoothFindNextDevice(find, &mut info).is_err() {
                break;
            }
        }
        let _ = BluetoothFindDeviceClose(find);
    }
    out
}

/// Paired classic Bluetooth devices, connected first.
pub fn devices() -> Vec<BtDevice> {
    let filters = audio_filters();
    let bats = pnp_batteries();
    let mut list: Vec<BtDevice> = paired()
        .into_iter()
        .map(|(address, name, connected, _)| {
            let battery = if connected { battery_for(&address, &bats) } else { None };
            BtDevice { audio: filters.iter().any(|f| address_in_path(&address, f)), connected, battery, address, name }
        })
        .collect();
    list.sort_by(|a, b| b.connected.cmp(&a.connected).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    list
}

/// Resolves `(BtKind, Option<battery_pct>)` for a device identified by optional
/// address/AEP id and display `name`, using paired CoD records and PnP devnodes.
pub fn device_info_hint(address_or_id: Option<&str>, name: &str) -> (BtKind, Option<u8>) {
    let list = paired();
    let bats = pnp_batteries();
    let hint_hex = address_or_id.and_then(extract_hex_address);
    let clean_name = strip_le_prefix(name);
    let matched = list.iter().find(|(addr, pname, _, _)| {
        hint_hex.as_deref().is_some_and(|h| addr.replace(':', "").eq_ignore_ascii_case(h))
            || strip_le_prefix(pname).eq_ignore_ascii_case(clean_name)
    });
    let cod = matched.map(|(_, _, _, c)| *c);
    let battery = hint_hex
        .as_deref()
        .and_then(|h| battery_for(h, &bats))
        .or_else(|| matched.and_then(|(addr, _, _, _)| battery_for(addr, &bats)));
    (classify_device(cod, name), battery)
}

pub fn strip_le_prefix(name: &str) -> &str {
    let t = name.trim();
    t.strip_prefix("LE_")
        .or_else(|| t.strip_prefix("LE-"))
        .or_else(|| t.strip_prefix("le_"))
        .or_else(|| t.strip_prefix("le-"))
        .unwrap_or(t)
}

/// Extracts the remote device's 12-hex-digit MAC address (`Bluetooth#Bluetooth<host>-<dev>`).
fn extract_hex_address(raw: &str) -> Option<String> {
    let mut last = None;
    let mut run = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_hexdigit() {
            run.push(ch.to_ascii_lowercase());
            if run.len() == 12 {
                last = Some(std::mem::take(&mut run));
            }
        } else if !matches!(ch, ':' | '-') {
            run.clear();
        }
    }
    last
}

/// Short label (`"40% · Device"`) for the first connected Bluetooth device
/// reporting a battery level.
pub fn connected_battery_label() -> Option<String> {
    let bats = pnp_batteries();
    if bats.is_empty() {
        return None;
    }
    paired()
        .into_iter()
        .filter(|(_, _, connected, _)| *connected)
        .find_map(|(addr, name, _, _)| battery_for(&addr, &bats).map(|pct| format!("{pct}% · {name}")))
}

/// Connects or disconnects a paired headphone or speaker.
pub fn set_connected(address: &str, on: bool) -> Result<(), String> {
    let prop = KsProperty { set: KSPROPSETID_BT_AUDIO, id: if on { ONESHOT_RECONNECT } else { ONESHOT_DISCONNECT }, flags: KSPROPERTY_TYPE_GET };
    let mut any = false;
    for path in audio_filters().iter().filter(|p| address_in_path(address, p)) {
        unsafe {
            let Ok(h) = CreateFileW(&HSTRING::from(path.as_str()), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None)
            else {
                continue;
            };
            let mut returned = 0u32;
            let ok = DeviceIoControl(h, IOCTL_KS_PROPERTY, Some((&prop as *const KsProperty).cast()), size_of::<KsProperty>() as u32, None, 0, Some(&mut returned), None);
            any |= ok.is_ok();
            let _ = CloseHandle(h);
        }
    }
    if any { Ok(()) } else { Err("That device can only be connected from Windows' Bluetooth settings".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_paths_match_the_device_address() {
        let path = r"\\?\BTHENUM#{0000110b-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002#7&2a1b&0&A1B2C3D4E5F6_C00000000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\whsbtsnk";
        assert!(address_in_path("a1:b2:c3:d4:e5:f6", path));
        assert!(!address_in_path("00:11:22:33:44:55", path));
        let usb = r"\\?\USB#VID_1234&PID_5678&MI_00#A1B2C3D4E5F6#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\global";
        assert!(!address_in_path("a1:b2:c3:d4:e5:f6", usb));
        let bthle = r"BTHLE\Dev_a1b2c3d4e5f6\8&1234&0&a1b2c3d4e5f6";
        assert!(address_in_path("a1:b2:c3:d4:e5:f6", bthle));
        assert_eq!(battery_for("a1:b2:c3:d4:e5:f6", &[(bthle.into(), 40)]), Some(40));
    }

    #[test]
    fn a_device_address_reads_as_text_that_finds_its_filters() {
        let a = address_text(0xA1B2_C3D4_E5F6);
        assert_eq!(a, "a1:b2:c3:d4:e5:f6");
        let path = r"\\?\BTHENUM#{0000110b-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002#7&2a1b&0&A1B2C3D4E5F6_C00000000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\whsbtsnk";
        assert!(address_in_path(&a, path));
        assert_eq!(address_text(0x0000_0000_0A0B), "00:00:00:00:0a:0b");
    }

    #[test]
    fn a_name_ends_at_its_first_nul() {
        let mut raw = [0u16; 248];
        for (i, c) in "Buds".encode_utf16().enumerate() {
            raw[i] = c;
        }
        assert_eq!(name_text(&raw), "Buds");
        assert_eq!(name_text(&[0u16; 4]), "");
    }

    #[test]
    fn classifies_bt_devices_from_cod_and_name() {
        // Audio headphones (major=0x04, minor=0x06 -> 0x0418)
        assert_eq!(classify_device(Some(0x240418), "Device"), BtKind::Headphones);
        // Loudspeaker (major=0x04, minor=0x05 -> 0x0414)
        assert_eq!(classify_device(Some(0x200414), "Box"), BtKind::Speaker);
        // HID Mouse (major=0x05, pointing bit=2 -> 0x0580)
        assert_eq!(classify_device(Some(0x000580), "Device"), BtKind::Mouse);
        // HID Keyboard (major=0x05, keyboard bit=1 -> 0x0540)
        assert_eq!(classify_device(Some(0x000540), "Device"), BtKind::Keyboard);
        // BLE fallback by name
        assert_eq!(classify_device(None, "Logitech MX Master 3S"), BtKind::Mouse);
        assert_eq!(classify_device(None, "AirPods Pro"), BtKind::Headphones);
        assert_eq!(classify_device(None, "Keychron K2"), BtKind::Keyboard);
        assert_eq!(classify_device(None, "JBL Flip 6"), BtKind::Speaker);
        assert_eq!(classify_device(None, "Unknown Gadget"), BtKind::Generic);
        assert_eq!(
            extract_hex_address("Bluetooth#Bluetooth00:11:22:AA:BB:CC-d4:e5:f6:01:02:03").as_deref(),
            Some("d4e5f6010203")
        );
        assert_eq!(extract_hex_address("a1:b2:c3:d4:e5:f6").as_deref(), Some("a1b2c3d4e5f6"));
    }

    /// Counts only: the devices' names are the user's.
    #[test]
    #[ignore = "reads this PC's paired devices"]
    fn live_paired_devices_are_listed() {
        let t = std::time::Instant::now();
        let list = devices();
        println!("paired: {}, connected: {}, audio: {}, took {} ms", list.len(), list.iter().filter(|d| d.connected).count(), list.iter().filter(|d| d.audio).count(), t.elapsed().as_millis());
        println!("Bluetooth on (Windows' switch): {:?}", super::super::radios::Radios::new().states().1);
    }

    /// As the app asks: on a thread of its own, from a UI thread, with the
    /// "just connected" watcher running. Counts only.
    #[test]
    #[ignore = "reads this PC's paired devices"]
    fn live_paired_devices_are_listed_as_the_app_asks() {
        let _queue = crate::ui_thread().unwrap();
        let (tx, _rx) = crate::events::EventSender::new(windows::Win32::Foundation::HWND::default());
        let _watch = crate::popups::sources::BluetoothWatch::new(tx).unwrap();
        for round in 0..3 {
            let (send, got) = std::sync::mpsc::channel();
            let t = std::time::Instant::now();
            crate::net::spawn("controls-list", move || {
                let _ = send.send(devices().len());
            });
            let n = got.recv_timeout(std::time::Duration::from_secs(20));
            println!("round {round}: {n:?} after {} ms", t.elapsed().as_millis());
        }
    }
}
