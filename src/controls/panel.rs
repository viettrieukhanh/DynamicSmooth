//! The Quick Controls tab, laid out like Windows' quick settings: volume
//! (with the output device) and brightness on the left, two pages of
//! tiles on the right, battery and a settings button underneath. The work
//! runs on a service thread that exists only while the tab is open.

use windows::Win32::System::SystemInformation::GetTickCount64;

use super::access::AccessItem;
use super::network::NetworkKind;
use super::project::{self, ProjectMode};
use super::service::{ControlAction, ControlsState, DetailKind, Service};
use super::system::KEYS_CAST;
use crate::config::{Rgba, Theme};
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slider {
    Volume,
    Brightness,
    App(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileId {
    Wifi,
    Bluetooth,
    Airplane,
    Accessibility,
    EnergySaver,
    LiveCaptions,
    NightLight,
    Hotspot,
    Nearby,
    Cast,
    Project,
    Mic,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CtlAction {
    /// A slider's region; dragging it reports `Slide`.
    Slider(Slider),
    /// Dragged to a fraction; `true` when released.
    Slide(Slider, f32, bool),
    SpeakerMute,
    ShowOutputs,
    OpenMixer,
    AppMute(u32),
    PickOutput(usize),
    /// The tile's switch.
    Toggle(TileId),
    /// The tile's › part, or a tile that opens something.
    More(TileId),
    Page(usize),
    Network,
    Settings,
    /// Back from an in-island page to the tiles.
    Back,
    Rescan,
    /// The page's "More … settings" link.
    MoreSettings,
    /// The button under an empty page's text (see `detail_help`).
    Help,
    WifiRow(usize),
    BtRow(usize),
    AccessRow(AccessItem),
    ProjectRow(ProjectMode),
    CastRow,
}

/// What sits at the right end of a page row.
#[derive(Clone, Debug, PartialEq)]
pub enum RowControl {
    None,
    Switch(bool),
    Button(&'static str),
}

/// One row of an in-island page (a network, a device, a switch).
#[derive(Clone, Debug, PartialEq)]
pub struct DetailRow {
    pub glyph: char,
    pub title: String,
    pub sub: Option<String>,
    /// Highlighted like Windows' connected or current row.
    pub selected: bool,
    pub control: RowControl,
    pub action: Option<CtlAction>,
}

const WIFI_BARS: [char; 5] = ['\u{E871}', '\u{E872}', '\u{E873}', '\u{E874}', '\u{E701}'];

fn row(glyph: char, title: &str, sub: Option<String>, selected: bool, control: RowControl, action: Option<CtlAction>) -> DetailRow {
    DetailRow { glyph, title: title.to_string(), sub, selected, control, action }
}

fn wifi_rows(st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    st.networks
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let sub = match (pending == Some(n.ssid.as_str()), n.connected, n.secure) {
                (true, _, _) => "Đang xử lý…",
                (_, true, true) => "Đã kết nối, có bảo mật",
                (_, true, false) => "Đã kết nối",
                (_, false, true) => "Có bảo mật",
                (_, false, false) => "Mở",
            };
            let button = if n.connected { "Ngắt kết nối" } else { "Kết nối" };
            let glyph = WIFI_BARS[usize::from(n.bars.min(4))];
            row(glyph, &n.ssid, Some(sub.into()), n.connected, RowControl::Button(button), Some(CtlAction::WifiRow(i)))
        })
        .collect()
}

fn bt_rows(st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    let mut rows: Vec<DetailRow> = st
        .bt_devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let sub = if pending == Some(d.address.as_str()) {
                "Đang xử lý…".to_string()
            } else if d.connected {
                match d.battery {
                    Some(pct) => format!("Đã kết nối · Pin {pct}%"),
                    None => "Đã kết nối".to_string(),
                }
            } else {
                "Đã ghép nối".to_string()
            };
            let glyph = if d.audio { '\u{E7F6}' } else { '\u{E702}' };
            let (control, action) = if d.audio {
                (RowControl::Button(if d.connected { "Ngắt kết nối" } else { "Kết nối" }), Some(CtlAction::BtRow(i)))
            } else {
                (RowControl::None, None)
            };
            row(glyph, &d.name, Some(sub), d.connected, control, action)
        })
        .collect();
    for b in &st.extra_batteries {
        rows.push(row(battery_glyph(b.percent, false), &b.name, Some(format!("Pin {}% (USB / HID)", b.percent)), true, RowControl::None, None));
    }
    rows
}

fn access_rows(st: &ControlsState) -> Vec<DetailRow> {
    let a = &st.access;
    [
        (AccessItem::Magnifier, '\u{E71E}', "Kính lúp", a.magnifier),
        (AccessItem::ColorFilters, '\u{E790}', "Bộ lọc màu", a.color_filters),
        (AccessItem::Narrator, '\u{ED1E}', "Trình đọc màn hình", a.narrator),
        (AccessItem::MonoAudio, '\u{E767}', "Âm thanh đơn kênh", a.mono_audio),
        (AccessItem::LiveCaptions, '\u{ED1E}', "Phụ đề trực tiếp", a.live_captions),
        (AccessItem::StickyKeys, '\u{E765}', "Phím dính", a.sticky_keys),
        (AccessItem::VoiceAccess, '\u{E720}', "Điều khiển giọng nói", a.voice_access),
    ]
    .into_iter()
    .filter_map(|(item, glyph, title, on)| {
        let on = on?;
        Some(row(glyph, title, None, false, RowControl::Switch(on), Some(CtlAction::AccessRow(item))))
    })
    .collect()
}

fn project_rows(st: &ControlsState) -> Vec<DetailRow> {
    project::ALL
        .into_iter()
        .map(|m| {
            let glyph = match m {
                ProjectMode::PcOnly => '\u{E7F8}',
                ProjectMode::Duplicate => '\u{EBC6}',
                ProjectMode::Extend => '\u{E7F4}',
                ProjectMode::SecondOnly => '\u{E7F4}',
            };
            row(glyph, project::label(m), None, st.project == Some(m), RowControl::None, Some(CtlAction::ProjectRow(m)))
        })
        .collect()
}

fn cast_rows(st: &ControlsState) -> Vec<DetailRow> {
    st.cast_targets.iter().map(|n| row('\u{EC15}', n, None, false, RowControl::None, Some(CtlAction::CastRow))).collect()
}

/// The rows of an in-island page for the current state.
pub fn detail_rows(kind: DetailKind, st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    match kind {
        DetailKind::Wifi => wifi_rows(st, pending),
        DetailKind::Bluetooth => bt_rows(st, pending),
        DetailKind::Accessibility => access_rows(st),
        DetailKind::Project => project_rows(st),
        DetailKind::Cast => cast_rows(st),
        DetailKind::Mixer => Vec::new(),
    }
}

fn detail_title(kind: DetailKind) -> &'static str {
    match kind {
        DetailKind::Wifi => "Wi-Fi",
        DetailKind::Bluetooth => "Bluetooth",
        DetailKind::Accessibility => "Trợ năng",
        DetailKind::Project => "Chiếu màn hình",
        DetailKind::Cast => "Phát màn hình",
        DetailKind::Mixer => "Âm lượng ứng dụng",
    }
}

/// (link text, Windows page) for the page's footer.
fn detail_link(kind: DetailKind) -> (&'static str, &'static str) {
    match kind {
        DetailKind::Wifi => ("Thêm cài đặt Wi-Fi", "ms-settings:network-wifi"),
        DetailKind::Bluetooth => ("Thêm cài đặt Bluetooth", "ms-settings:bluetooth"),
        DetailKind::Accessibility => ("Thêm cài đặt trợ năng", "ms-settings:easeofaccess"),
        DetailKind::Project | DetailKind::Cast => ("Thêm cài đặt hiển thị", "ms-settings:display"),
        DetailKind::Mixer => ("Mở bộ trộn Windows", "ms-settings:apps-volume"),
    }
}

/// What the page says when it has no rows.
fn detail_empty(kind: DetailKind, st: &ControlsState) -> &'static str {
    match kind {
        DetailKind::Bluetooth if !st.list_ready && st.list_slow => {
            "Windows chưa tìm thấy thiết bị Bluetooth. Nếu trang Bluetooth của Windows cũng đang dò mãi, Windows có thể tự kiểm tra lỗi."
        }
        DetailKind::Wifi if !st.list_ready => "Đang dò… Windows có thể hỏi quyền vị trí trước",
        _ if !st.list_ready => "Đang dò…",
        DetailKind::Wifi if st.wifi == Some(false) => "Wi-Fi đang tắt",
        DetailKind::Wifi => "Không thấy mạng Wi-Fi nào",
        DetailKind::Bluetooth if st.bluetooth == Some(false) => "Bluetooth đang tắt",
        DetailKind::Bluetooth => "Chưa ghép nối thiết bị nào",
        DetailKind::Cast => "Không thấy màn hình không dây",
        DetailKind::Mixer => "Chưa có ứng dụng nào đang phát âm thanh",
        DetailKind::Accessibility | DetailKind::Project => "Không khả dụng",
    }
}

/// Windows' troubleshooters, offered when Windows itself is stuck.
const TROUBLESHOOT: &str = "ms-settings:troubleshoot";

/// A button under the empty page's text: (label, Windows page).
fn detail_help(kind: DetailKind, st: &ControlsState) -> Option<(&'static str, &'static str)> {
    (kind == DetailKind::Bluetooth && !st.list_ready && st.list_slow).then_some(("Sửa lỗi", TROUBLESHOOT))
}

fn detail_kind_of(id: TileId) -> Option<DetailKind> {
    Some(match id {
        TileId::Wifi => DetailKind::Wifi,
        TileId::Bluetooth => DetailKind::Bluetooth,
        TileId::Accessibility => DetailKind::Accessibility,
        TileId::Project => DetailKind::Project,
        TileId::Cast => DetailKind::Cast,
        _ => return None,
    })
}

/// How a tile looks: on (accent), off, or not on this PC (greyed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileState {
    On,
    Off,
    Missing,
}

/// What clicking a tile does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileKind {
    /// The whole tile switches.
    Switch,
    /// Left part switches, › opens more (Wi-Fi, Bluetooth).
    Split,
    /// Opens something; `true` draws a ›.
    Open(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TileSpec {
    pub id: TileId,
    pub glyph: char,
    pub label: String,
    pub state: TileState,
    pub kind: TileKind,
}

pub const TILES_PER_PAGE: usize = 6;
/// Slider updates go out at most this often while dragging (~30 Hz).
const SEND_EVERY_MS: u64 = 33;
const GAP: f32 = 8.0;
const CARD_RADIUS: f32 = 14.0;
const TILE_RADIUS: f32 = 10.0;
const LABEL_H: f32 = 20.0;
const FOOT_H: f32 = 22.0;
/// The button under an empty page's text.
const HELP_W: f32 = 120.0;
const HELP_H: f32 = 28.0;
const DOTS_W: f32 = 14.0;
const ROW_H: f32 = 28.0;
const DETAIL_ROW_H: f32 = 42.0;
const HEAD_H: f32 = 30.0;
const WHEEL_STEP: f32 = 42.0;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const ON_ICON: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);
const GLYPH_MUTE: char = '\u{E74F}';
const GLYPH_VOLUME: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
const GLYPH_SUN: char = '\u{E706}';
const GLYPH_SPEAKERS: char = '\u{E7F5}';
const GLYPH_CHEVRON: char = '\u{E76C}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_CHECK: char = '\u{E73E}';
const GLYPH_GEAR: char = '\u{E713}';
const GLYPH_MIXER: char = '\u{E9E9}';
const GLYPH_REFRESH: char = '\u{E72C}';
const GLYPH_BATTERY_FULL: char = '\u{E83F}';
const GLYPH_BATTERY_0: u32 = 0xE850;
const GLYPH_CHARGING_0: u32 = 0xE85A;
const GLYPH_CHARGING_9: char = '\u{E83E}';
const GLYPH_CHARGING_FULL: char = '\u{EA93}';
/// A charging battery is green, as on a phone; darker on a light theme,
/// where the bright one would be faint.
const CHARGING: Rgba = Rgba(0x34, 0xC7, 0x59, 0xFF);
const CHARGING_ON_LIGHT: Rgba = Rgba(0x24, 0x8A, 0x3D, 0xFF);

/// Whether a slider value goes out now: always on release, otherwise at
/// most every `SEND_EVERY_MS`.
pub fn should_send(last: Option<u64>, now: u64, done: bool) -> bool {
    done || last.is_none_or(|t| now.saturating_sub(t) >= SEND_EVERY_MS)
}

/// A fresh state from the service, keeping the value under the pointer so a
/// slider being dragged doesn't jump back.
pub fn merged(mut incoming: ControlsState, dragging: Option<(Slider, f32)>) -> ControlsState {
    match dragging {
        Some((Slider::Volume, v)) => incoming.volume = incoming.volume.map(|(_, m)| (v, m)),
        Some((Slider::Brightness, v)) => incoming.brightness = incoming.brightness.map(|_| v),
        Some((Slider::App(pid), v)) => {
            if let Some(app) = incoming.app_volumes.iter_mut().find(|a| a.pid == pid) {
                app.volume = v;
                if v > 0.0 {
                    app.muted = false;
                }
            }
        }
        None => {}
    }
    incoming
}

fn switch(v: Option<bool>) -> TileState {
    match v {
        Some(true) => TileState::On,
        Some(false) => TileState::Off,
        None => TileState::Missing,
    }
}

/// What clicking the footer's active-network label opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetworkClick {
    WifiList,
    Settings(&'static str),
}

fn network_click(kind: NetworkKind, has_wifi: bool) -> NetworkClick {
    if kind == NetworkKind::Wifi && has_wifi {
        NetworkClick::WifiList
    } else if kind == NetworkKind::Ethernet {
        NetworkClick::Settings("ms-settings:network-ethernet")
    } else {
        NetworkClick::Settings("ms-settings:network-status")
    }
}

/// The tiles in Windows' order (Microphone last), as the state shows them.
pub fn tiles(st: &ControlsState) -> Vec<TileSpec> {
    let t = |id, glyph, label: &str, state, kind| TileSpec { id, glyph, label: label.to_string(), state, kind };
    let wifi_label = st.wifi_name.as_deref().filter(|_| st.wifi == Some(true)).unwrap_or("Wi-Fi");
    let bt_label = st.bt_label.as_deref().filter(|_| st.bluetooth == Some(true)).unwrap_or("Bluetooth");
    let mic = match st.mic_muted {
        Some(m) => switch(Some(!m)),
        None => TileState::Missing,
    };
    vec![
        t(TileId::Wifi, '\u{E701}', wifi_label, switch(st.wifi), TileKind::Split),
        t(TileId::Bluetooth, '\u{E702}', bt_label, switch(st.bluetooth), TileKind::Split),
        t(TileId::Airplane, '\u{E709}', "Máy bay", switch(st.airplane), TileKind::Switch),
        t(TileId::Accessibility, '\u{E776}', "Trợ năng", TileState::Off, TileKind::Open(true)),
        t(TileId::EnergySaver, '\u{EC0A}', "Tiết kiệm pin", switch(st.energy_saver), TileKind::Switch),
        t(TileId::LiveCaptions, '\u{ED1E}', "Phụ đề", switch(Some(st.live_captions)), TileKind::Switch),
        t(TileId::NightLight, '\u{E708}', "Ánh sáng đêm", switch(st.night_light), TileKind::Switch),
        t(TileId::Hotspot, '\u{E704}', "Phát Wi-Fi", switch(st.hotspot), TileKind::Switch),
        t(TileId::Nearby, '\u{E72D}', "Chia sẻ gần", switch(st.nearby), TileKind::Switch),
        t(TileId::Cast, '\u{EC15}', "Phát hình", TileState::Off, TileKind::Open(true)),
        t(TileId::Project, '\u{EBC6}', "Chiếu màn", TileState::Off, TileKind::Open(true)),
        t(TileId::Mic, if st.mic_muted == Some(true) { '\u{EC54}' } else { '\u{E720}' }, "Micrô", mic, TileKind::Switch),
    ]
}

/// What this PC doesn't have goes to the end; the rest keeps its order.
fn present_first(mut all: Vec<TileSpec>) -> Vec<TileSpec> {
    all.sort_by_key(|t| t.state == TileState::Missing);
    all
}

/// The service call for flipping a tile, and the new value to show.
fn flip(st: &mut ControlsState, id: TileId) -> Option<ControlAction> {
    fn toggle(v: &mut Option<bool>) -> Option<bool> {
        let on = !(*v)?;
        *v = Some(on);
        Some(on)
    }
    Some(match id {
        TileId::Wifi => ControlAction::Wifi(toggle(&mut st.wifi)?),
        TileId::Bluetooth => ControlAction::Bluetooth(toggle(&mut st.bluetooth)?),
        TileId::Airplane => ControlAction::Airplane(toggle(&mut st.airplane)?),
        TileId::NightLight => ControlAction::NightLight(toggle(&mut st.night_light)?),
        TileId::Hotspot => ControlAction::Hotspot(toggle(&mut st.hotspot)?),
        TileId::Nearby => ControlAction::Nearby(toggle(&mut st.nearby)?),
        TileId::EnergySaver => ControlAction::EnergySaver(toggle(&mut st.energy_saver)?),
        TileId::Mic => ControlAction::MicMute(toggle(&mut st.mic_muted)?),
        TileId::LiveCaptions => {
            st.live_captions = !st.live_captions;
            ControlAction::LiveCaptions(st.live_captions)
        }
        TileId::Accessibility | TileId::Cast | TileId::Project => return None,
    })
}

fn percent(v: f32) -> String {
    format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as i32)
}

pub(crate) fn volume_glyph(level: f32, muted: bool) -> char {
    if muted || level <= 0.0 {
        return GLYPH_MUTE;
    }
    GLYPH_VOLUME[((level * 3.0).ceil() as usize).min(3)]
}

pub(crate) fn battery_glyph(pct: u8, charging: bool) -> char {
    let tenth = ((f32::from(pct) / 10.0).round() as u32).min(10);
    let pick = |base: u32| char::from_u32(base + tenth).unwrap_or(GLYPH_BATTERY_FULL);
    match (charging, tenth) {
        (false, 10) => GLYPH_BATTERY_FULL,
        (false, _) => pick(GLYPH_BATTERY_0),
        (true, 10) => GLYPH_CHARGING_FULL,
        (true, 9) => GLYPH_CHARGING_9,
        (true, _) => pick(GLYPH_CHARGING_0),
    }
}

/// The battery icon's colour: green while it charges, else the text's.
pub(crate) fn battery_color(charging: bool, theme: &Theme) -> Rgba {
    let Rgba(r, g, b, _) = theme.text;
    // Dark text means a light theme.
    let on_light = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b) < 128.0;
    match (charging, on_light) {
        (false, _) => theme.text,
        (true, false) => CHARGING,
        (true, true) => CHARGING_ON_LIGHT,
    }
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn pages(n: usize) -> usize {
    n.div_ceil(TILES_PER_PAGE).max(1)
}

pub struct ControlsPanel {
    service: Option<Service>,
    state: Option<ControlsState>,
    dragging: Option<(Slider, f32)>,
    last_send: Option<u64>,
    outputs_open: bool,
    page: usize,
    detail: Option<DetailKind>,
    detail_scroll: f32,
    /// A network or device being connected (cleared by the next state).
    pending: Option<String>,
}

impl ControlsPanel {
    pub fn new() -> Self {
        ControlsPanel {
            service: None,
            state: None,
            dragging: None,
            last_send: None,
            outputs_open: false,
            page: 0,
            detail: None,
            detail_scroll: 0.0,
            pending: None,
        }
    }

    fn act(&self, a: ControlAction) {
        if let Some(s) = &self.service {
            s.act(a);
        }
    }

    fn slide(&mut self, s: Slider, f: f32, done: bool) -> bool {
        let Some(st) = &mut self.state else { return false };
        match s {
            Slider::Volume => match st.volume {
                Some((_, muted)) => st.volume = Some((f, muted && f <= 0.0)),
                None => return false,
            },
            Slider::Brightness if st.brightness.is_none() => return false,
            Slider::Brightness => st.brightness = Some(f),
            Slider::App(pid) => {
                let Some(app) = st.app_volumes.iter_mut().find(|a| a.pid == pid) else { return false };
                app.volume = f;
                if f > 0.0 {
                    app.muted = false;
                }
            }
        }
        self.dragging = (!done).then_some((s, f));
        let now = tick_ms();
        if should_send(self.last_send, now, done) {
            self.act(match s {
                Slider::Volume => ControlAction::Volume(f),
                Slider::Brightness => ControlAction::Brightness(f),
                Slider::App(pid) => ControlAction::AppVolume(pid, f),
            });
            self.last_send = if done { None } else { Some(now) };
        }
        true
    }

    fn pick_output(&mut self, i: usize) -> bool {
        self.outputs_open = false;
        let Some(st) = &mut self.state else { return true };
        let Some(id) = st.outputs.get(i).map(|o| o.id.clone()) else { return true };
        for (n, o) in st.outputs.iter_mut().enumerate() {
            o.default = n == i;
        }
        self.act(ControlAction::OutputDevice(id));
        true
    }

    fn draw_volume(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let (level, muted) = st.volume.unwrap_or((0.0, false));
        let has = st.volume.is_some();
        let btn = RectF { x: r.x + 10.0, y: r.y + 10.0, w: 28.0, h: 28.0 };
        let (bg, fg) = if muted { (fade(DANGER, 0x38), DANGER) } else { (fade(theme.text, 0x18), theme.text) };
        p.round_rect(btn, 14.0, bg);
        p.icon(volume_glyph(level, muted), btn, 13.0, fg);
        if has {
            hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::SpeakerMute), drag: false });
        }
        heading(p, r, btn, "Âm lượng", has.then(|| percent(level)).as_deref());
        let bar = RectF { x: r.x + 12.0, y: btn.y + btn.h + 5.0, w: r.w - 24.0, h: 20.0 };
        draw_slider(p, bar, level, has && !muted, Slider::Volume, has, hits);
        let chip_w = if has { r.w - 52.0 } else { r.w - 20.0 };
        let chip = RectF { x: r.x + 10.0, y: bar.y + bar.h + 5.0, w: chip_w, h: 24.0 };
        if chip.y + chip.h > r.y + r.h {
            return;
        }
        let name = st.outputs.iter().find(|o| o.default).map_or("Chưa có thiết bị phát", |o| o.name.as_str());
        p.round_rect(chip, 12.0, fade(theme.text, 0x10));
        p.icon(GLYPH_SPEAKERS, RectF { w: 26.0, ..chip }, 11.0, theme.subtext);
        let t = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
        p.text(name, RectF { x: chip.x + 26.0, w: (chip.w - 46.0).max(0.0), ..chip }, &t);
        if st.outputs.len() > 1 {
            p.icon(GLYPH_CHEVRON, RectF { x: chip.x + chip.w - 22.0, w: 20.0, ..chip }, 9.0, theme.subtext);
            hits.push(HitRegion { rect: chip, action: Action::Ctl(CtlAction::ShowOutputs), drag: false });
        }
        if has {
            let mix = RectF { x: chip.x + chip.w + 4.0, y: chip.y, w: 28.0, h: chip.h };
            p.round_rect(mix, 12.0, fade(theme.text, 0x10));
            p.icon(GLYPH_MIXER, mix, 12.0, theme.text);
            hits.push(HitRegion { rect: mix, action: Action::Ctl(CtlAction::OpenMixer), drag: false });
        }
    }

    fn draw_brightness(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let has = st.brightness.is_some();
        let level = st.brightness.unwrap_or(0.0);
        let ico = RectF { x: r.x + 10.0, y: r.y + 10.0, w: 28.0, h: 28.0 };
        p.round_rect(ico, 14.0, fade(theme.text, 0x18));
        p.icon(GLYPH_SUN, ico, 13.0, if has { theme.text } else { theme.subtext });
        heading(p, r, ico, "Độ sáng", has.then(|| percent(level)).as_deref());
        let bar = RectF { x: r.x + 12.0, y: ico.y + ico.h + 6.0, w: r.w - 24.0, h: 20.0 };
        if has {
            draw_slider(p, bar, level, true, Slider::Brightness, true, hits);
        } else {
            let t = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
            p.text("Không chỉnh được trên màn này", bar, &t);
        }
    }

    fn draw_outputs(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let head = RectF { x: r.x + 8.0, y: r.y + 6.0, w: r.w - 16.0, h: 26.0 };
        p.icon(GLYPH_BACK, RectF { w: 24.0, ..head }, 11.0, theme.text);
        let t = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text("Đầu ra âm thanh", RectF { x: head.x + 28.0, w: head.w - 28.0, ..head }, &t);
        hits.push(HitRegion { rect: head, action: Action::Ctl(CtlAction::ShowOutputs), drag: false });
        let mut y = head.y + head.h + 4.0;
        for (i, o) in st.outputs.iter().enumerate() {
            if y + ROW_H > r.y + r.h - 4.0 {
                break;
            }
            let row = RectF { x: r.x + 6.0, y, w: r.w - 12.0, h: ROW_H };
            if o.default {
                p.round_rect(row, 10.0, fade(theme.accent, 0x30));
            }
            let s = TextStyle { size: 12.0, weight: if o.default { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
            p.text(&o.name, RectF { x: row.x + 10.0, w: row.w - 40.0, ..row }, &s);
            if o.default {
                p.icon(GLYPH_CHECK, RectF { x: row.x + row.w - 28.0, w: 24.0, ..row }, 11.0, theme.accent);
            }
            hits.push(HitRegion { rect: row, action: Action::Ctl(CtlAction::PickOutput(i)), drag: false });
            y += ROW_H + 2.0;
        }
    }

    fn draw_footer(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let mut x = r.x + 4.0;
        if let Some((pct, charging)) = st.battery {
            p.icon(battery_glyph(pct, charging), RectF { x, w: 20.0, ..r }, 13.0, battery_color(charging, &theme));
            let t = TextStyle { size: 12.0, weight: 600, color: theme.text, mono: true, ..TextStyle::default() };
            p.text(&format!("{pct}%"), RectF { x: x + 22.0, w: 38.0, ..r }, &t);
            x += 62.0;
        }
        let avail = r.x + r.w - 28.0 - x;
        if let Some(e) = &st.error {
            let t = TextStyle { size: 11.0, color: DANGER, ..TextStyle::default() };
            p.text(e, RectF { x, w: avail.max(0.0), ..r }, &t);
        } else if avail > 28.0 {
            let net_rect = RectF { x, w: avail, ..r };
            let color = if st.network.is_online() { theme.text } else { theme.subtext };
            p.icon(st.network.glyph(), RectF { x, w: 18.0, ..r }, 12.0, color);
            let t = TextStyle { size: 11.5, color, ..TextStyle::default() };
            p.text(&st.network.short_label(), RectF { x: x + 20.0, w: avail - 22.0, ..r }, &t);
            hits.push(HitRegion { rect: net_rect, action: Action::Ctl(CtlAction::Network), drag: false });
        }
        let gear = RectF { x: r.x + r.w - 26.0, w: 26.0, ..r };
        p.icon(GLYPH_GEAR, gear, 13.0, theme.subtext);
        hits.push(HitRegion { rect: gear, action: Action::Ctl(CtlAction::Settings), drag: false });
    }

    fn open_detail(&mut self, kind: DetailKind) -> bool {
        self.detail = Some(kind);
        self.detail_scroll = 0.0;
        self.pending = None;
        self.act(ControlAction::Detail(Some(kind)));
        true
    }

    fn close_detail(&mut self) -> bool {
        self.detail = None;
        self.pending = None;
        self.act(ControlAction::Detail(None));
        true
    }

    /// A row click on an in-island page.
    fn row_action(&mut self, a: &CtlAction) -> bool {
        let Some(st) = &mut self.state else { return false };
        let out = match a {
            CtlAction::WifiRow(i) => st.networks.get(*i).map(|n| {
                self.pending = Some(n.ssid.clone());
                if n.connected { ControlAction::WifiDisconnect } else { ControlAction::WifiConnect(n.clone()) }
            }),
            CtlAction::BtRow(i) => st.bt_devices.get(*i).filter(|d| d.audio).map(|d| {
                self.pending = Some(d.address.clone());
                ControlAction::BtConnect(d.address.clone(), !d.connected)
            }),
            CtlAction::AccessRow(item) => {
                let a = &mut st.access;
                let slot = match item {
                    AccessItem::Magnifier => &mut a.magnifier,
                    AccessItem::ColorFilters => &mut a.color_filters,
                    AccessItem::Narrator => &mut a.narrator,
                    AccessItem::MonoAudio => &mut a.mono_audio,
                    AccessItem::LiveCaptions => &mut a.live_captions,
                    AccessItem::StickyKeys => &mut a.sticky_keys,
                    AccessItem::VoiceAccess => &mut a.voice_access,
                };
                slot.map(|on| {
                    *slot = Some(!on);
                    ControlAction::Access(*item, !on)
                })
            }
            CtlAction::ProjectRow(m) => {
                st.project = Some(*m);
                Some(ControlAction::Project(*m))
            }
            CtlAction::CastRow => Some(ControlAction::Keys(KEYS_CAST)),
            _ => None,
        };
        match out {
            Some(c) => {
                self.act(c);
                true
            }
            None => false,
        }
    }

    fn draw_detail(&mut self, p: &mut Painter, area: RectF, kind: DetailKind, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let head = RectF { h: HEAD_H, ..area };
        let back = RectF { w: 30.0, ..head };
        p.round_rect(back, 10.0, fade(theme.text, 0x10));
        p.icon(GLYPH_BACK, back, 11.0, theme.text);
        hits.push(HitRegion { rect: back, action: Action::Ctl(CtlAction::Back), drag: false });
        let t = TextStyle { size: 13.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(detail_title(kind), RectF { x: head.x + 40.0, w: 200.0, ..head }, &t);
        let radio = match kind {
            DetailKind::Wifi => Some((TileId::Wifi, st.wifi)),
            DetailKind::Bluetooth => Some((TileId::Bluetooth, st.bluetooth)),
            _ => None,
        };
        if let Some((id, Some(on))) = radio {
            let sw = RectF { x: head.x + head.w - 44.0, y: head.y + 5.0, w: 40.0, h: 20.0 };
            draw_switch(p, sw, on);
            hits.push(HitRegion { rect: sw, action: Action::Ctl(CtlAction::Toggle(id)), drag: false });
        }

        let foot = RectF { y: area.y + area.h - FOOT_H, h: FOOT_H, ..area };
        let (link, _) = detail_link(kind);
        let lt = TextStyle { size: 12.0, color: theme.text, ..TextStyle::default() };
        let lr = RectF { x: foot.x + 4.0, w: 220.0, ..foot };
        p.text(link, lr, &lt);
        hits.push(HitRegion { rect: lr, action: Action::Ctl(CtlAction::MoreSettings), drag: false });
        if let Some(e) = &st.error {
            let et = TextStyle { size: 11.0, color: DANGER, align: Align::Right, ..TextStyle::default() };
            p.text(e, RectF { x: foot.x + 200.0, w: foot.w - 236.0, ..foot }, &et);
        }
        if matches!(kind, DetailKind::Wifi | DetailKind::Bluetooth | DetailKind::Cast) {
            let rr = RectF { x: foot.x + foot.w - 26.0, w: 26.0, ..foot };
            p.icon(GLYPH_REFRESH, rr, 12.0, theme.subtext);
            hits.push(HitRegion { rect: rr, action: Action::Ctl(CtlAction::Rescan), drag: false });
        }

        let list = RectF { y: head.y + head.h + 8.0, h: foot.y - head.y - head.h - 14.0, ..area };
        if kind == DetailKind::Mixer {
            if st.app_volumes.is_empty() {
                let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ellipsis: false, ..TextStyle::default() };
                return p.text(detail_empty(kind, st), list, &et);
            }
            let total = st.app_volumes.len() as f32 * (DETAIL_ROW_H + 4.0);
            self.detail_scroll = self.detail_scroll.clamp(0.0, (total - list.h).max(0.0));
            let first_hit = hits.len();
            p.push_clip(list);
            let mut y = list.y - self.detail_scroll;
            for app in &st.app_volumes {
                let rr = RectF { x: list.x, y, w: list.w, h: DETAIL_ROW_H };
                if rr.y + rr.h >= list.y && rr.y <= list.y + list.h {
                    draw_mixer_row(p, rr, app, hits);
                }
                y += DETAIL_ROW_H + 4.0;
            }
            p.pop_clip();
            let tail: Vec<HitRegion> = hits.split_off(first_hit);
            hits.extend(tail.into_iter().filter(|h| h.rect.y + h.rect.h > list.y && h.rect.y < list.y + list.h));
            return;
        }
        let rows = detail_rows(kind, st, self.pending.as_deref());
        if rows.is_empty() {
            let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ellipsis: false, ..TextStyle::default() };
            let Some((label, _)) = detail_help(kind, st) else { return p.text(detail_empty(kind, st), list, &et) };
            let words = RectF { x: list.x + 24.0, w: list.w - 48.0, h: list.h - HELP_H - 8.0, ..list };
            p.text(detail_empty(kind, st), words, &et);
            let b = RectF { x: list.x + (list.w - HELP_W) / 2.0, y: words.y + words.h, w: HELP_W, h: HELP_H };
            p.round_rect(b, HELP_H / 2.0, fade(theme.text, 0x18));
            p.text(label, b, &TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() });
            hits.push(HitRegion { rect: b, action: Action::Ctl(CtlAction::Help), drag: false });
            return;
        }
        let total = rows.len() as f32 * (DETAIL_ROW_H + 4.0);
        self.detail_scroll = self.detail_scroll.clamp(0.0, (total - list.h).max(0.0));
        let first_hit = hits.len();
        p.push_clip(list);
        let mut y = list.y - self.detail_scroll;
        for r in &rows {
            let rr = RectF { x: list.x, y, w: list.w, h: DETAIL_ROW_H };
            if rr.y + rr.h >= list.y && rr.y <= list.y + list.h {
                draw_row(p, rr, r, hits);
            }
            y += DETAIL_ROW_H + 4.0;
        }
        p.pop_clip();
        // Rows scrolled out of view must not take clicks.
        let tail: Vec<HitRegion> = hits.split_off(first_hit);
        hits.extend(tail.into_iter().filter(|h| h.rect.y + h.rect.h > list.y && h.rect.y < list.y + list.h));
    }

    fn draw_tiles(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let all = present_first(tiles(st));
        let n_pages = pages(all.len());
        let page = self.page.min(n_pages - 1);
        let grid = RectF { w: r.w - DOTS_W, ..r };
        let w = (grid.w - 2.0 * GAP) / 3.0;
        let h = (grid.h - GAP) / 2.0;
        for (i, t) in all.iter().skip(page * TILES_PER_PAGE).take(TILES_PER_PAGE).enumerate() {
            let cell = RectF { x: grid.x + (i % 3) as f32 * (w + GAP), y: grid.y + (i / 3) as f32 * (h + GAP), w, h };
            draw_tile(p, cell, t, hits);
        }
        if n_pages > 1 {
            let theme = p.theme.clone();
            let cx = r.x + r.w - DOTS_W / 2.0 + 2.0;
            let top = r.y + r.h / 2.0 - (n_pages as f32 * 14.0) / 2.0;
            for i in 0..n_pages {
                let cy = top + i as f32 * 14.0 + 7.0;
                let c = if i == page { theme.text } else { fade(theme.subtext, 0x66) };
                p.circle(cx, cy, if i == page { 3.5 } else { 3.0 }, c);
                let hit = RectF { x: cx - 7.0, y: cy - 7.0, w: 14.0, h: 14.0 };
                hits.push(HitRegion { rect: hit, action: Action::Ctl(CtlAction::Page(i)), drag: false });
            }
        }
    }
}

/// An on/off switch like Windows' (accent pill with a dark knob when on).
fn draw_switch(p: &mut Painter, r: RectF, on: bool) {
    let theme = p.theme.clone();
    let knob_r = r.h / 2.0 - 4.0;
    if on {
        p.round_rect(r, r.h / 2.0, theme.accent);
        p.circle(r.x + r.w - r.h / 2.0, r.y + r.h / 2.0, knob_r, ON_ICON);
    } else {
        p.round_rect(r, r.h / 2.0, fade(theme.text, 0x30));
        p.circle(r.x + r.h / 2.0, r.y + r.h / 2.0, knob_r, theme.text);
    }
}

fn draw_mixer_row(p: &mut Painter, r: RectF, app: &super::audio::AppVolume, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    p.glass_card(r, 10.0);
    let btn = RectF { x: r.x + 8.0, y: r.y + (r.h - 28.0) / 2.0, w: 28.0, h: 28.0 };
    let (bg, fg) = if app.muted { (fade(DANGER, 0x38), DANGER) } else { (fade(theme.text, 0x16), theme.text) };
    p.round_rect(btn, 14.0, bg);
    p.icon(volume_glyph(app.volume, app.muted), btn, 13.0, fg);
    hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::AppMute(app.pid)), drag: false });

    let name_x = btn.x + btn.w + 10.0;
    let bar_w = 140.0;
    let pct_w = 42.0;
    let name_w = (r.w - (name_x - r.x) - bar_w - pct_w - 22.0).max(40.0);
    p.text(&app.name, RectF { x: name_x, y: r.y, w: name_w, h: r.h }, &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() });

    let bar = RectF { x: r.x + r.w - pct_w - bar_w - 16.0, y: r.y + (r.h - 18.0) / 2.0, w: bar_w, h: 18.0 };
    draw_slider(p, bar, app.volume, !app.muted, Slider::App(app.pid), true, hits);
    let pct = if app.muted { "Tắt".into() } else { percent(app.volume) };
    p.text(&pct, RectF { x: r.x + r.w - pct_w - 10.0, y: r.y, w: pct_w, h: r.h }, &TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() });
}

fn draw_row(p: &mut Painter, r: RectF, row: &DetailRow, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let bg = if row.selected { fade(theme.text, 0x18) } else { fade(theme.text, 0x0C) };
    p.round_rect(r, 10.0, bg);
    if row.selected {
        p.round_rect(RectF { x: r.x + 2.0, y: r.y + 8.0, w: 3.0, h: r.h - 16.0 }, 1.5, theme.accent);
    }
    p.icon(row.glyph, RectF { x: r.x + 8.0, w: 30.0, ..r }, 14.0, theme.text);
    let right_w = match row.control {
        RowControl::None => 0.0,
        RowControl::Switch(_) => 52.0,
        RowControl::Button(_) => 104.0,
    };
    let text_x = r.x + 44.0;
    let text_w = r.w - 44.0 - right_w - 8.0;
    let title = TextStyle { size: 12.5, weight: if row.selected { 700 } else { 600 }, color: theme.text, ..TextStyle::default() };
    match &row.sub {
        Some(sub) => {
            p.text(&row.title, RectF { x: text_x, y: r.y + 4.0, w: text_w, h: 18.0 }, &title);
            let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
            p.text(sub, RectF { x: text_x, y: r.y + 21.0, w: text_w, h: 16.0 }, &st);
        }
        None => p.text(&row.title, RectF { x: text_x, w: text_w, ..r }, &title),
    }
    if row.selected && row.control == RowControl::None {
        p.icon(GLYPH_CHECK, RectF { x: r.x + r.w - 30.0, w: 24.0, ..r }, 11.0, theme.accent);
    }
    let Some(action) = &row.action else { return };
    let hit = match row.control {
        RowControl::None => r,
        RowControl::Switch(on) => {
            let sw = RectF { x: r.x + r.w - 50.0, y: r.y + r.h / 2.0 - 10.0, w: 40.0, h: 20.0 };
            draw_switch(p, sw, on);
            r
        }
        RowControl::Button(label) => {
            let b = RectF { x: r.x + r.w - 104.0, y: r.y + r.h / 2.0 - 13.0, w: 96.0, h: 26.0 };
            p.round_rect(b, 8.0, fade(theme.text, 0x1C));
            let bt = TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            p.text(label, b, &bt);
            b
        }
    };
    hits.push(HitRegion { rect: hit, action: Action::Ctl(action.clone()), drag: false });
}

fn card(p: &mut Painter, r: RectF) {
    p.glass_card(r, CARD_RADIUS);
}

/// "Volume ............ 40%" beside a card's round icon.
fn heading(p: &mut Painter, card: RectF, icon: RectF, label: &str, value: Option<&str>) {
    let theme = p.theme.clone();
    let row = RectF { x: icon.x + icon.w + 8.0, w: card.x + card.w - icon.x - icon.w - 22.0, ..icon };
    let t = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
    p.text(label, row, &t);
    if let Some(v) = value {
        let s = TextStyle { size: 12.0, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() };
        p.text(v, row, &s);
    }
}

fn draw_slider(p: &mut Painter, bar: RectF, value: f32, live: bool, which: Slider, enabled: bool, hits: &mut Vec<HitRegion>) {
    let c = if live { p.theme.accent } else { p.theme.subtext };
    p.pill_slider(bar, value, c);
    if enabled {
        // A taller grab area than the bar; x and width must match the bar.
        let grab = RectF { y: bar.y - 4.0, h: bar.h + 8.0, ..bar };
        hits.push(HitRegion { rect: grab, action: Action::Ctl(CtlAction::Slider(which)), drag: true });
    }
}

/// A Smooth-style tile: translucent glass card with a circular icon badge
/// (accent-filled when on) and its label underneath.
fn draw_tile(p: &mut Painter, cell: RectF, t: &TileSpec, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let btn = RectF { h: cell.h - LABEL_H, ..cell };
    let rad = 12.0;
    let (card_bg, badge_bg, fg) = match t.state {
        TileState::On => (fade(theme.accent, 0x26), theme.accent, ON_ICON),
        TileState::Off => (fade(theme.text, 0x10), fade(theme.text, 0x16), theme.text),
        TileState::Missing => (fade(theme.text, 0x06), fade(theme.text, 0x0A), fade(theme.subtext, 0x70)),
    };
    p.round_rect(btn, rad, card_bg);
    let border = if t.state == TileState::On {
        fade(theme.accent, 0x55)
    } else if crate::ui::painter::is_light_theme(&theme) {
        Rgba(0x00, 0x00, 0x00, 0x14)
    } else {
        Rgba(0xFF, 0xFF, 0xFF, 0x16)
    };
    p.stroke_round_rect(btn.inset(0.5), (rad - 0.5).max(0.0), 1.0, border);

    let live = t.state != TileState::Missing;
    let badge_r = (btn.h * 0.30).clamp(11.0, 14.0);
    let draw_badge = |p: &mut Painter, area: RectF| {
        p.circle(area.x + area.w / 2.0, area.y + area.h / 2.0, badge_r, badge_bg);
        p.icon(t.glyph, area, 13.0, fg);
    };
    match t.kind {
        TileKind::Split => {
            let split_x = btn.x + (btn.w * 0.62).round();
            let left = RectF { w: split_x - btn.x, ..btn };
            let right = RectF { x: split_x, w: btn.x + btn.w - split_x, ..btn };
            draw_badge(p, left);
            p.round_rect(RectF { x: split_x, y: btn.y + 8.0, w: 1.0, h: btn.h - 16.0 }, 0.5, fade(theme.text, 0x18));
            p.icon(GLYPH_CHEVRON, right, 10.0, theme.subtext);
            if live {
                hits.push(HitRegion { rect: left, action: Action::Ctl(CtlAction::Toggle(t.id)), drag: false });
                hits.push(HitRegion { rect: right, action: Action::Ctl(CtlAction::More(t.id)), drag: false });
            }
        }
        TileKind::Open(chevron) => {
            if chevron {
                draw_badge(p, RectF { x: btn.x, w: btn.w - 14.0, ..btn });
                p.icon(GLYPH_CHEVRON, RectF { x: btn.x + btn.w - 20.0, w: 16.0, ..btn }, 10.0, theme.subtext);
            } else {
                draw_badge(p, btn);
            }
            hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::More(t.id)), drag: false });
        }
        TileKind::Switch => {
            draw_badge(p, btn);
            if live {
                hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::Toggle(t.id)), drag: false });
            }
        }
    }
    let label = TextStyle {
        size: 11.5,
        color: if live { theme.text } else { fade(theme.subtext, 0x90) },
        align: Align::Center,
        ..TextStyle::default()
    };
    p.text(&t.label, RectF { y: btn.y + btn.h + 2.0, h: LABEL_H - 2.0, ..cell }, &label);
}

impl Panel for ControlsPanel {
    fn id(&self) -> PanelId {
        PanelId::Controls
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.service.is_none() {
            self.service = Some(Service::start(ctx.tx.clone()));
        }
    }

    fn open_bluetooth(&mut self) -> bool {
        self.open_detail(DetailKind::Bluetooth)
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        // Dropping the service ends its thread.
        self.service = None;
        self.dragging = None;
        self.last_send = None;
        self.outputs_open = false;
        self.detail = None;
        self.pending = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let Some(st) = self.state.clone() else {
            let t = TextStyle { size: 12.5, color: p.theme.subtext, align: Align::Center, ..TextStyle::default() };
            return p.text("Đang tải điều khiển…", area, &t);
        };
        if let Some(kind) = self.detail {
            return self.draw_detail(p, area, kind, &st, hits);
        }
        let left_w = (area.w * 0.42).floor();
        let left = RectF { w: left_w, h: area.h - FOOT_H - GAP, ..area };
        let right = RectF { x: area.x + left_w + GAP + 4.0, w: area.w - left_w - GAP - 4.0, ..area };
        if self.outputs_open {
            self.draw_outputs(p, left, &st, hits);
        } else {
            let vol_h = (left.h * 0.6).floor();
            self.draw_volume(p, RectF { h: vol_h, ..left }, &st, hits);
            self.draw_brightness(p, RectF { y: left.y + vol_h + GAP, h: left.h - vol_h - GAP, ..left }, &st, hits);
        }
        self.draw_footer(p, RectF { y: area.y + area.h - FOOT_H, h: FOOT_H, ..RectF { w: left_w, ..area } }, &st, hits);
        self.draw_tiles(p, right, &st, hits);
    }

    fn on_action(&mut self, a: &Action, _ctx: &mut Ctx) -> bool {
        let Action::Ctl(a) = a else { return false };
        match a {
            CtlAction::Slider(_) => false,
            CtlAction::Slide(s, f, done) => self.slide(*s, *f, *done),
            CtlAction::ShowOutputs => {
                self.outputs_open = !self.outputs_open;
                true
            }
            CtlAction::OpenMixer => self.open_detail(DetailKind::Mixer),
            CtlAction::AppMute(pid) => {
                let Some(st) = &mut self.state else { return false };
                let Some(app) = st.app_volumes.iter_mut().find(|a| a.pid == *pid) else { return false };
                app.muted = !app.muted;
                let a = ControlAction::AppMute(*pid, app.muted);
                self.act(a);
                true
            }
            CtlAction::PickOutput(i) => self.pick_output(*i),
            CtlAction::SpeakerMute => {
                let Some(st) = &mut self.state else { return false };
                let Some(v) = st.volume.as_mut() else { return false };
                v.1 = !v.1;
                let a = ControlAction::SpeakerMute(v.1);
                self.act(a);
                true
            }
            CtlAction::Toggle(id) => {
                let Some(st) = &mut self.state else { return false };
                let Some(a) = flip(st, *id) else { return false };
                self.act(a);
                true
            }
            CtlAction::More(id) => {
                match detail_kind_of(*id) {
                    Some(kind) => self.open_detail(kind),
                    None => false,
                }
            }
            CtlAction::Back => self.close_detail(),
            CtlAction::Rescan => {
                self.act(ControlAction::Rescan);
                false
            }
            CtlAction::MoreSettings => {
                if let Some(kind) = self.detail {
                    self.act(ControlAction::Open(detail_link(kind).1));
                }
                false
            }
            CtlAction::Help => {
                let help = self.detail.zip(self.state.as_ref()).and_then(|(kind, st)| detail_help(kind, st));
                if let Some((_, page)) = help {
                    self.act(ControlAction::Open(page));
                }
                false
            }
            CtlAction::WifiRow(_) | CtlAction::BtRow(_) | CtlAction::AccessRow(_) | CtlAction::ProjectRow(_) | CtlAction::CastRow => {
                self.row_action(a)
            }
            CtlAction::Page(i) => {
                self.page = *i;
                true
            }
            CtlAction::Network => {
                let kind = self.state.as_ref().map(|s| s.network.kind).unwrap_or(NetworkKind::Offline);
                let has_wifi = self.state.as_ref().is_some_and(|s| s.wifi.is_some());
                match network_click(kind, has_wifi) {
                    NetworkClick::WifiList => self.open_detail(DetailKind::Wifi),
                    NetworkClick::Settings(page) => {
                        self.act(ControlAction::Open(page));
                        false
                    }
                }
            }
            CtlAction::Settings => {
                self.act(ControlAction::Open("ms-settings:"));
                false
            }
        }
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if self.detail.is_some() {
            self.detail_scroll = (self.detail_scroll - delta as f32 / 120.0 * WHEEL_STEP).max(0.0);
            return true;
        }
        let n = self.state.as_ref().map_or(1, |st| pages(tiles(st).len()));
        let page = if delta < 0 { (self.page + 1).min(n - 1) } else { self.page.saturating_sub(1) };
        let changed = page != self.page;
        self.page = page;
        changed
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Controls(s) => {
                if self.service.as_ref().is_some_and(|v| v.is_old(s)) {
                    return false;
                }
                self.pending = None;
                self.state = Some(merged(s.clone(), self.dragging));
                true
            }
            AppEvent::Volume { level, muted } => {
                let Some(st) = &mut self.state else { return false };
                if !matches!(self.dragging, Some((Slider::Volume, _))) {
                    st.volume = Some((*level, *muted));
                }
                true
            }
            AppEvent::MicMuted(m) => {
                let Some(st) = &mut self.state else { return false };
                st.mic_muted = Some(*m);
                true
            }
            AppEvent::Brightness(b) => {
                let Some(st) = &mut self.state else { return false };
                if !matches!(self.dragging, Some((Slider::Brightness, _))) {
                    st.brightness = Some(f32::from(*b) / 100.0);
                }
                true
            }
            AppEvent::NetworkChanged(net) => {
                let Some(st) = &mut self.state else { return false };
                if st.network == *net {
                    return false;
                }
                st.network = net.clone();
                if net.kind == NetworkKind::Wifi {
                    st.wifi_name = net.name.clone();
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bluetooth_list_windows_never_gives_offers_its_troubleshooter() {
        let asked = ControlsState { list_ready: false, ..state() };
        assert_eq!(detail_empty(DetailKind::Bluetooth, &asked), "Đang dò…");
        assert_eq!(detail_help(DetailKind::Bluetooth, &asked), None);
        let slow = ControlsState { list_slow: true, ..asked.clone() };
        assert!(detail_empty(DetailKind::Bluetooth, &slow).starts_with("Windows chưa tìm thấy"));
        assert_eq!(detail_help(DetailKind::Bluetooth, &slow), Some(("Sửa lỗi", "ms-settings:troubleshoot")));
        // Wi-Fi waits for the location question instead.
        assert_eq!(detail_help(DetailKind::Wifi, &slow), None);
        // A late list replaces it.
        let late = ControlsState { list_ready: true, ..slow };
        assert_eq!(detail_help(DetailKind::Bluetooth, &late), None);
    }

    fn state() -> ControlsState {
        use super::super::network::NetworkStatus;
        ControlsState {
            volume: Some((0.2, false)),
            mic_muted: Some(false),
            brightness: Some(0.5),
            wifi: Some(true),
            wifi_name: Some("Home".into()),
            network: NetworkStatus { kind: NetworkKind::Wifi, name: Some("Home".into()), bars: Some(4) },
            bluetooth: Some(false),
            ..ControlsState::default()
        }
    }

    #[test]
    fn slider_values_go_out_at_most_every_33ms_but_always_on_release() {
        assert!(should_send(None, 1000, false));
        assert!(!should_send(Some(1000), 1020, false));
        assert!(should_send(Some(1000), 1033, false));
        assert!(should_send(Some(1000), 1001, true));
    }

    #[test]
    fn incoming_state_keeps_the_value_being_dragged() {
        let got = merged(state(), Some((Slider::Volume, 0.8)));
        assert_eq!(got.volume, Some((0.8, false)));
        assert_eq!(got.brightness, Some(0.5));
        let got = merged(state(), Some((Slider::Brightness, 0.1)));
        assert_eq!(got.brightness, Some(0.1));
        assert_eq!(merged(state(), None), state());
    }

    #[test]
    fn volume_icon_follows_level_and_mute() {
        assert_eq!(volume_glyph(0.5, true), GLYPH_MUTE);
        assert_eq!(volume_glyph(0.0, false), GLYPH_MUTE);
        assert_eq!(volume_glyph(0.1, false), GLYPH_VOLUME[1]);
        assert_eq!(volume_glyph(1.0, false), GLYPH_VOLUME[3]);
    }

    #[test]
    fn tiles_follow_windows_order_on_two_pages_without_power_mode() {
        let t = tiles(&state());
        let ids: Vec<TileId> = t.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            [
                TileId::Wifi,
                TileId::Bluetooth,
                TileId::Airplane,
                TileId::Accessibility,
                TileId::EnergySaver,
                TileId::LiveCaptions,
                TileId::NightLight,
                TileId::Hotspot,
                TileId::Nearby,
                TileId::Cast,
                TileId::Project,
                TileId::Mic,
            ]
        );
        assert_eq!(pages(t.len()), 2);
    }

    #[test]
    fn wifi_tile_shows_the_network_name_only_while_on() {
        assert_eq!(tiles(&state())[0].label, "Home");
        let off = ControlsState { wifi: Some(false), ..state() };
        assert_eq!(tiles(&off)[0].label, "Wi-Fi");
        assert_eq!(tiles(&off)[0].state, TileState::Off);
    }

    #[test]
    fn missing_hardware_is_greyed_and_a_flip_does_nothing() {
        let mut st = state();
        assert_eq!(tiles(&st)[7].state, TileState::Missing);
        assert_eq!(flip(&mut st, TileId::Hotspot), None);
        assert_eq!(flip(&mut st, TileId::Bluetooth), Some(ControlAction::Bluetooth(true)));
        assert_eq!(st.bluetooth, Some(true));
        assert_eq!(flip(&mut st, TileId::Mic), Some(ControlAction::MicMute(true)));
    }

    #[test]
    fn wifi_page_puts_the_connected_network_first_with_disconnect() {
        use super::super::wifi::WifiNet;
        let st = ControlsState {
            networks: vec![
                WifiNet { ssid: "Home".into(), bars: 4, secure: true, connected: true },
                WifiNet { ssid: "Cafe".into(), bars: 2, secure: false, connected: false },
            ],
            ..state()
        };
        let rows = detail_rows(DetailKind::Wifi, &st, Some("Cafe"));
        assert_eq!(rows[0].control, RowControl::Button("Ngắt kết nối"));
        assert_eq!(rows[0].sub.as_deref(), Some("Đã kết nối, có bảo mật"));
        assert!(rows[0].selected);
        assert_eq!(rows[1].control, RowControl::Button("Kết nối"));
        assert_eq!(rows[1].sub.as_deref(), Some("Đang xử lý…"));
        assert_eq!(rows[1].action, Some(CtlAction::WifiRow(1)));
    }

    #[test]
    fn project_page_lists_four_modes_and_marks_the_current_one() {
        let st = ControlsState { project: Some(ProjectMode::Extend), ..state() };
        let rows = detail_rows(DetailKind::Project, &st, None);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().filter(|r| r.selected).map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Mở rộng"]);
    }

    #[test]
    fn accessibility_page_has_switches_and_skips_missing_items() {
        let mut st = state();
        st.access.magnifier = Some(true);
        st.access.sticky_keys = Some(false);
        let rows = detail_rows(DetailKind::Accessibility, &st, None);
        let got: Vec<(&str, RowControl)> = rows.iter().map(|r| (r.title.as_str(), r.control.clone())).collect();
        assert_eq!(got, [("Kính lúp", RowControl::Switch(true)), ("Phím dính", RowControl::Switch(false))]);
    }

    #[test]
    fn the_more_arrow_opens_a_page_for_wifi_bluetooth_accessibility_cast_and_project() {
        for id in [TileId::Wifi, TileId::Bluetooth, TileId::Accessibility, TileId::Cast, TileId::Project] {
            assert!(detail_kind_of(id).is_some(), "{id:?}");
        }
        assert_eq!(detail_kind_of(TileId::EnergySaver), None);
    }

    #[test]
    fn energy_saver_is_a_switch_that_flips_in_place_not_a_settings_link() {
        let mut st = ControlsState { energy_saver: Some(false), ..state() };
        assert_eq!(tiles(&st)[4].kind, TileKind::Switch);
        assert_eq!(flip(&mut st, TileId::EnergySaver), Some(ControlAction::EnergySaver(true)));
        assert_eq!(st.energy_saver, Some(true));
    }

    #[test]
    fn battery_icon_tracks_level_and_charging() {
        assert_eq!(battery_glyph(100, false), GLYPH_BATTERY_FULL);
        assert_eq!(battery_glyph(83, true), char::from_u32(GLYPH_CHARGING_0 + 8).unwrap());
        assert_eq!(battery_glyph(4, false), char::from_u32(GLYPH_BATTERY_0).unwrap());
    }

    #[test]
    fn a_charging_battery_is_green_on_every_theme() {
        let cfg = crate::config::Config::default();
        for (name, theme) in &cfg.themes {
            assert_eq!(battery_color(false, theme), theme.text, "{name}");
            let want = if name == "light" { CHARGING_ON_LIGHT } else { CHARGING };
            assert_eq!(battery_color(true, theme), want, "{name}");
        }
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_controls() {
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState {
            volume: Some((0.62, false)),
            brightness: Some(0.8),
            bluetooth: Some(true),
            airplane: Some(false),
            energy_saver: Some(false),
            night_light: Some(true),
            hotspot: Some(false),
            nearby: Some(false),
            battery: Some((84, false)),
            outputs: vec![crate::controls::audio::Output { id: String::new(), name: "Speakers".into(), default: true }],
            ..state()
        });
        crate::ui::painter::shot::tab(PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
    }

    /// A desktop PC on a cable: no radios, battery, microphone or brightness.
    #[test]
    fn a_pc_without_any_of_it_shows_grey_tiles_that_do_nothing() {
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { volume: Some((0.4, false)), ..ControlsState::default() });
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("controls-bare", 528, 202, |p| c.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
        let has = |a: CtlAction| hits.iter().any(|h| matches!(&h.action, Action::Ctl(b) if *b == a));
        for id in [TileId::Wifi, TileId::Bluetooth, TileId::Airplane, TileId::EnergySaver] {
            assert!(!has(CtlAction::Toggle(id)) && !has(CtlAction::More(id)), "{id:?}");
        }
        assert!(has(CtlAction::Toggle(TileId::LiveCaptions)));
        // What there is fills the first places.
        let order = present_first(tiles(c.state.as_ref().unwrap()));
        let ids: Vec<TileId> = order.iter().take(5).map(|t| t.id).collect();
        assert_eq!(ids, [TileId::Accessibility, TileId::LiveCaptions, TileId::Cast, TileId::Project, TileId::Wifi]);
    }

    #[test]
    fn footer_shows_active_network_and_opens_wifi_list_only_when_on_wifi() {
        use super::super::network::NetworkStatus;
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState {
            network: NetworkStatus { kind: NetworkKind::Ethernet, name: Some("Network".into()), bars: None },
            ..ControlsState::default()
        });
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("controls-lan", 528, 202, |p| c.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
        assert!(hits.iter().any(|h| matches!(h.action, Action::Ctl(CtlAction::Network))));

        // Clicking network while on Wi-Fi opens the in-island Wi-Fi list; LAN/Offline open Windows Settings.
        assert_eq!(network_click(NetworkKind::Wifi, true), NetworkClick::WifiList);
        assert_eq!(network_click(NetworkKind::Wifi, false), NetworkClick::Settings("ms-settings:network-status"));
        assert_eq!(network_click(NetworkKind::Ethernet, true), NetworkClick::Settings("ms-settings:network-ethernet"));
        assert_eq!(network_click(NetworkKind::Offline, false), NetworkClick::Settings("ms-settings:network-status"));
    }

    #[test]
    fn bluetooth_rows_and_tile_show_device_battery_when_known() {
        use super::super::bluetooth::BtDevice;
        use super::super::system::ExtraBattery;
        let st = ControlsState {
            bluetooth: Some(true),
            bt_label: Some("40% · HAVIT TW970".into()),
            bt_devices: vec![
                BtDevice { address: "a1:b2:c3:d4:e5:f6".into(), name: "HAVIT TW970".into(), connected: true, audio: true, battery: Some(40) },
                BtDevice { address: "11:22:33:44:55:66".into(), name: "Speaker".into(), connected: false, audio: true, battery: None },
            ],
            extra_batteries: vec![ExtraBattery { name: "HID Mouse".into(), percent: 85 }],
            ..ControlsState::default()
        };
        let bt_tile = tiles(&st).into_iter().find(|t| t.id == TileId::Bluetooth).unwrap();
        assert_eq!(bt_tile.label, "40% · HAVIT TW970");
        let rows = bt_rows(&st, None);
        assert_eq!(rows[0].sub.as_deref(), Some("Đã kết nối · Pin 40%"));
        assert_eq!(rows[1].sub.as_deref(), Some("Đã ghép nối"));
        assert_eq!(rows[2].title, "HID Mouse");
        assert_eq!(rows[2].sub.as_deref(), Some("Pin 85% (USB / HID)"));
    }

    #[test]
    fn mixer_merge_keeps_dragged_app_volume() {
        use super::super::audio::AppVolume;
        let st = ControlsState {
            app_volumes: vec![AppVolume { pid: 42, name: "Chrome".into(), volume: 0.3, muted: true }],
            ..state()
        };
        let got = merged(st, Some((Slider::App(42), 0.75)));
        assert_eq!(got.app_volumes[0].volume, 0.75);
        assert!(!got.app_volumes[0].muted);
        assert_eq!(detail_title(DetailKind::Mixer), "Âm lượng ứng dụng");
    }
}
