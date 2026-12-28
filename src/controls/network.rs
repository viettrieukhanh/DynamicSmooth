//! The active network connection (LAN, Wi-Fi, cellular, or offline) and mobile hotspot.

use windows::Networking::Connectivity::{
    ConnectionProfile, NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler,
};
use windows::Networking::NetworkOperators::{
    NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationStatus, TetheringOperationalState,
};

use crate::events::{AppEvent, EventSender};

/// Segoe Fluent Icons for Wi-Fi signal strength (0..=4 bars) and wired Ethernet.
pub const WIFI_BARS: [char; 5] = ['\u{E871}', '\u{E872}', '\u{E873}', '\u{E874}', '\u{E701}'];
pub const GLYPH_ETHERNET: char = '\u{E839}';
pub const GLYPH_CELLULAR: char = '\u{EC3B}';
pub const GLYPH_OFFLINE: char = '\u{E774}';

/// IANA interface types reported by `NetworkAdapter::IanaInterfaceType`.
const IANA_ETHERNET: u32 = 6;
const IANA_WIFI: u32 = 71;
const IANA_WWAN_PP: u32 = 243;
const IANA_WWAN_PP2: u32 = 244;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkKind {
    #[default]
    Offline,
    Ethernet,
    Wifi,
    Cellular,
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkStatus {
    pub kind: NetworkKind,
    /// Profile name (Wi-Fi SSID, Ethernet network name, etc.).
    pub name: Option<String>,
    /// Signal strength bars (0..=4) for wireless connections.
    pub bars: Option<u8>,
}

impl NetworkStatus {
    pub fn is_online(&self) -> bool {
        self.kind != NetworkKind::Offline
    }

    /// Segoe Fluent Icons glyph representing the active network type.
    pub fn glyph(&self) -> char {
        match self.kind {
            NetworkKind::Ethernet => GLYPH_ETHERNET,
            NetworkKind::Wifi => self.bars.map_or('\u{E701}', |b| WIFI_BARS[usize::from(b.min(4))]),
            NetworkKind::Cellular => GLYPH_CELLULAR,
            NetworkKind::Other | NetworkKind::Offline => GLYPH_OFFLINE,
        }
    }

    /// Compact label showing network type + name (e.g. for Quick Controls).
    pub fn short_label(&self) -> String {
        match (self.kind, &self.name) {
            (NetworkKind::Offline, _) => "Offline".into(),
            (NetworkKind::Ethernet, Some(n)) => format!("LAN · {n}"),
            (NetworkKind::Ethernet, None) => "Mạng LAN".into(),
            (NetworkKind::Wifi, Some(n)) => format!("Wi-Fi · {n}"),
            (NetworkKind::Wifi, None) => "Wi-Fi".into(),
            (NetworkKind::Cellular, Some(n)) => format!("Di động · {n}"),
            (NetworkKind::Cellular, None) => "Mạng di động".into(),
            (NetworkKind::Other, Some(n)) => format!("Mạng · {n}"),
            (NetworkKind::Other, None) => "Đã kết nối".into(),
        }
    }

    /// Tooltip text shown when hovering the Dock's network icon.
    pub fn tooltip(&self) -> String {
        match (self.kind, &self.name) {
            (NetworkKind::Offline, _) => "Offline · Không có kết nối mạng".into(),
            (NetworkKind::Ethernet, Some(n)) => format!("Mạng dây (LAN): {n}"),
            (NetworkKind::Ethernet, None) => "Mạng dây (LAN)".into(),
            (NetworkKind::Wifi, Some(n)) => format!("Wi-Fi: {n}"),
            (NetworkKind::Wifi, None) => "Wi-Fi".into(),
            (NetworkKind::Cellular, Some(n)) => format!("Mạng di động: {n}"),
            (NetworkKind::Cellular, None) => "Mạng di động".into(),
            (NetworkKind::Other, Some(n)) => format!("Mạng: {n}"),
            (NetworkKind::Other, None) => "Đã kết nối mạng".into(),
        }
    }
}

/// Pure classification from Windows profile properties.
pub fn classify_network(
    connected: bool,
    is_wlan: bool,
    is_wwan: bool,
    iana_type: Option<u32>,
    name: Option<String>,
    bars: Option<u8>,
) -> NetworkStatus {
    if !connected {
        return NetworkStatus::default();
    }
    let kind = if is_wlan || iana_type == Some(IANA_WIFI) {
        NetworkKind::Wifi
    } else if is_wwan || matches!(iana_type, Some(IANA_WWAN_PP | IANA_WWAN_PP2)) {
        NetworkKind::Cellular
    } else if iana_type == Some(IANA_ETHERNET) {
        NetworkKind::Ethernet
    } else {
        NetworkKind::Other
    };
    let clean_name = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let signal = matches!(kind, NetworkKind::Wifi | NetworkKind::Cellular).then(|| bars.map(|b| b.min(4))).flatten();
    NetworkStatus { kind, name: clean_name, bars: signal }
}

fn internet() -> Option<ConnectionProfile> {
    NetworkInformation::GetInternetConnectionProfile().ok()
}

fn from_profile(p: &ConnectionProfile) -> NetworkStatus {
    let connected = p.GetNetworkConnectivityLevel().is_ok_and(|l| l != NetworkConnectivityLevel::None);
    let is_wlan = p.IsWlanConnectionProfile().unwrap_or(false);
    let is_wwan = p.IsWwanConnectionProfile().unwrap_or(false);
    let iana = p.NetworkAdapter().ok().and_then(|a| a.IanaInterfaceType().ok());
    let name = p.ProfileName().ok().map(|s| s.to_string_lossy());
    let bars = p.GetSignalBars().ok().and_then(|r| r.Value().ok());
    classify_network(connected, is_wlan, is_wwan, iana, name, bars)
}

fn connected_profiles() -> Vec<NetworkStatus> {
    let Ok(list) = NetworkInformation::GetConnectionProfiles() else { return Vec::new() };
    list.into_iter().map(|p| from_profile(&p)).filter(NetworkStatus::is_online).collect()
}

/// Picks the most informative active connection: the internet profile when it is
/// physical (LAN / Wi-Fi / cellular), otherwise a connected physical profile if
/// one exists (e.g. when a VPN tunnel sits on top, or on a local-only LAN).
pub fn status() -> NetworkStatus {
    let inet = internet().map(|p| from_profile(&p)).filter(NetworkStatus::is_online);
    if let Some(s) = &inet
        && matches!(s.kind, NetworkKind::Ethernet | NetworkKind::Wifi | NetworkKind::Cellular)
    {
        return s.clone();
    }
    let all = connected_profiles();
    pick_physical(&all).or(inet).or_else(|| all.into_iter().next()).unwrap_or_default()
}

fn pick_physical(list: &[NetworkStatus]) -> Option<NetworkStatus> {
    for wanted in [NetworkKind::Ethernet, NetworkKind::Wifi, NetworkKind::Cellular] {
        if let Some(s) = list.iter().find(|s| s.kind == wanted) {
            return Some(s.clone());
        }
    }
    None
}

/// Watches Windows network status changes and pushes `AppEvent::NetworkChanged`.
pub struct NetworkWatch {
    token: i64,
}

impl NetworkWatch {
    pub fn new(tx: EventSender) -> windows::core::Result<NetworkWatch> {
        let cb_tx = tx.clone();
        let token = NetworkInformation::NetworkStatusChanged(&NetworkStatusChangedEventHandler::new(move |_| {
            cb_tx.send(AppEvent::NetworkChanged(status()));
            Ok(())
        }))?;
        crate::net::spawn("network-init", move || tx.send(AppEvent::NetworkChanged(status())));
        Ok(NetworkWatch { token })
    }
}

impl Drop for NetworkWatch {
    fn drop(&mut self) {
        let _ = NetworkInformation::RemoveNetworkStatusChanged(self.token);
    }
}

/// The connected Wi-Fi network, shown under the Wi-Fi tile like Windows does.
pub fn wifi_name() -> Option<String> {
    if let Some(p) = internet()
        && p.IsWlanConnectionProfile().unwrap_or(false)
    {
        return p.ProfileName().ok().map(|s| s.to_string_lossy()).filter(|s| !s.is_empty());
    }
    connected_profiles().into_iter().find(|s| s.kind == NetworkKind::Wifi).and_then(|s| s.name)
}

fn tethering() -> Option<NetworkOperatorTetheringManager> {
    let p = internet()?;
    let cap = NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&p).ok()?;
    if cap != TetheringCapability::Enabled {
        return None;
    }
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&p).ok()
}

/// None when this PC (or its current connection) can't share a hotspot.
pub fn hotspot() -> Option<bool> {
    Some(tethering()?.TetheringOperationalState().ok()? == TetheringOperationalState::On)
}

pub fn set_hotspot(on: bool) -> Result<(), String> {
    let m = tethering().ok_or_else(|| "Mobile hotspot isn't available on this connection".to_string())?;
    let op = if on { m.StartTetheringAsync() } else { m.StopTetheringAsync() };
    let r = op.and_then(|op| op.join()).map_err(|e| e.message().to_string())?;
    match r.Status() {
        Ok(TetheringOperationStatus::Success) => Ok(()),
        _ => Err("Windows didn't change the mobile hotspot".into()),
    }
}

const MIRACAST_PROTOCOL: &str = "{0407d24e-53de-4c9a-9ba1-9ced54641188}";

/// Wireless displays Windows has found for casting.
pub fn cast_targets() -> Vec<String> {
    let aqs = format!("System.Devices.Aep.ProtocolId:=\"{MIRACAST_PROTOCOL}\"");
    let mut names: Vec<String> = super::bluetooth::aep_find(&aqs, &[])
        .iter()
        .filter_map(|d| d.Name().ok().map(|n| n.to_string_lossy()))
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_profiles_always_report_offline() {
        let s = classify_network(false, true, false, Some(IANA_WIFI), Some("Home".into()), Some(4));
        assert_eq!(s, NetworkStatus { kind: NetworkKind::Offline, name: None, bars: None });
        assert!(!s.is_online());
        assert_eq!(s.short_label(), "Offline");
        assert_eq!(s.tooltip(), "Offline · Không có kết nối mạng");
        assert_eq!(s.glyph(), GLYPH_OFFLINE);
    }

    #[test]
    fn ethernet_and_wifi_are_classified_with_clean_names_and_glyphs() {
        let lan = classify_network(true, false, false, Some(IANA_ETHERNET), Some("  Network 2 ".into()), Some(3));
        assert_eq!(lan.kind, NetworkKind::Ethernet);
        assert_eq!(lan.name.as_deref(), Some("Network 2"));
        assert_eq!(lan.bars, None);
        assert_eq!(lan.glyph(), GLYPH_ETHERNET);
        assert_eq!(lan.short_label(), "LAN · Network 2");
        assert_eq!(lan.tooltip(), "Mạng dây (LAN): Network 2");

        let wifi = classify_network(true, true, false, Some(IANA_WIFI), Some("Cafe".into()), Some(9));
        assert_eq!(wifi.kind, NetworkKind::Wifi);
        assert_eq!(wifi.name.as_deref(), Some("Cafe"));
        assert_eq!(wifi.bars, Some(4));
        assert_eq!(wifi.glyph(), WIFI_BARS[4]);
        assert_eq!(wifi.short_label(), "Wi-Fi · Cafe");
        assert_eq!(wifi.tooltip(), "Wi-Fi: Cafe");
    }

    #[test]
    fn physical_connections_prefer_ethernet_over_wifi_over_cellular() {
        let wifi = classify_network(true, true, false, Some(IANA_WIFI), Some("Home".into()), Some(3));
        let lan = classify_network(true, false, false, Some(IANA_ETHERNET), Some("Ethernet".into()), None);
        let vpn = classify_network(true, false, false, Some(53), Some("Warp".into()), None);
        assert_eq!(pick_physical(&[vpn.clone(), wifi.clone(), lan.clone()]), Some(lan));
        assert_eq!(pick_physical(&[vpn.clone(), wifi.clone()]), Some(wifi));
        assert_eq!(pick_physical(&[vpn]), None);
    }
}
