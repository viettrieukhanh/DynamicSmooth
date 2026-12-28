//! What the Settings window shows: pages of rows, each bound to one config
//! key. Pure data plus the small maths the window needs.

use crate::config::{Backdrop, BarApps, BarEdge, BarHide, BarMonitors, BarShape, BarSpeed, Config, Dodge, FollowMode, Idle, MotionStyle, PANELS, Shape, with_panel};
use crate::layout::OPEN_WIDTH_MIN;
use crate::panels::PanelId;
use crate::window::hotkeys::Hotkey;

/// What to say about a tab besides its name.
fn panel_words(_id: PanelId) -> &'static str {
    ""
}

const SHOT_KEYS: &[(&str, &str)] = &[("ctrl+printscreen", "Ctrl+Print Screen"), ("ctrl+shift+s", "Ctrl+Shift+S"), ("off", "Tắt")];
const CLIP_KEYS: &[(&str, &str)] = &[("ctrl+shift+v", "Ctrl+Shift+V"), ("alt+v", "Alt+V"), ("win+v", "Win+V"), ("off", "Tắt")];

/// Which of `options` is in use; none when config.toml has other keys.
fn chosen_key(options: &'static [(&'static str, &'static str)], key: Hotkey) -> &'static str {
    options.iter().find(|(v, _)| key.is(v)).map_or("", |(v, _)| v)
}

pub enum Control {
    Toggle { table: &'static str, key: &'static str, get: fn(&Config) -> bool },
    Choice { table: &'static str, key: &'static str, options: &'static [(&'static str, &'static str)], get: fn(&Config) -> &'static str },
    Slider { table: &'static str, key: &'static str, min: f32, max: f32, step: f32, unit: &'static str, get: fn(&Config) -> f32 },
    /// One tab on or off (the top-level `panels` list).
    Panel(&'static str),
    /// Theme cards with colour swatches (top-level `theme`).
    Themes,
    /// Muted apps as chips; × unmutes.
    Muted,
    /// Data folder path and buttons.
    DataFolder,
    /// Project info and link.
    About,
}

pub struct Row {
    pub label: &'static str,
    pub desc: &'static str,
    pub control: Control,
}

pub struct Page {
    pub title: &'static str,
    pub glyph: char,
    pub rows: Vec<Row>,
}

fn row(label: &'static str, desc: &'static str, control: Control) -> Row {
    Row { label, desc, control }
}

fn toggle(table: &'static str, key: &'static str, get: fn(&Config) -> bool) -> Control {
    Control::Toggle { table, key, get }
}

#[allow(clippy::too_many_arguments)]
fn slider(table: &'static str, key: &'static str, min: f32, max: f32, step: f32, unit: &'static str, get: fn(&Config) -> f32) -> Control {
    Control::Slider { table, key, min, max, step, unit, get }
}

pub fn pages() -> Vec<Page> {
    vec![
        Page {
            title: "Chung",
            glyph: '\u{E713}',
            rows: vec![
                row("Khởi động cùng Windows", "Tự mở PixelPerch khi bạn đăng nhập", toggle("general", "start_with_windows", |c| c.general.start_with_windows)),
                row(
                    "Màn hình hiển thị",
                    "Chọn màn hình hiện thanh nổi",
                    Control::Choice {
                        table: "general",
                        key: "follow",
                        options: &[("follow", "Theo chuột"), ("primary", "Màn hình chính")],
                        get: |c| match c.general.follow {
                            FollowMode::Primary => "primary",
                            _ => "follow",
                        },
                    },
                ),
                row("Ẩn khi toàn màn hình", "Nhường toàn màn hình cho game và video", toggle("island", "hide_in_fullscreen", |c| c.island.hide_in_fullscreen)),
                row(
                    "Khi có cửa sổ chạm/đè",
                    "Tự nhường chỗ để không che nút thu nhỏ, phóng to, đóng",
                    Control::Choice {
                        table: "island",
                        key: "dodge",
                        options: &[("hide", "Ẩn hẳn"), ("slim", "Đường mảnh"), ("off", "Giữ nguyên")],
                        get: |c| match c.island.dodge {
                            Dodge::Hide => "hide",
                            Dodge::Slim => "slim",
                            Dodge::Off => "off",
                        },
                    },
                ),
                row(
                    "Khi không phát nhạc",
                    "Nội dung hiển thị lúc thanh nổi thu gọn",
                    Control::Choice {
                        table: "island",
                        key: "idle",
                        options: &[("clock", "Đồng hồ"), ("line", "Đường mảnh"), ("pill", "Trống")],
                        get: |c| match c.island.idle {
                            Idle::Clock => "clock",
                            Idle::Line => "line",
                            Idle::Pill => "pill",
                        },
                    },
                ),
            ],
        },
        Page {
            title: "Giao diện",
            glyph: '\u{E790}',
            rows: vec![
                row("Chủ đề", "Màu sắc của thanh nổi", Control::Themes),
                row(
                    "Kiểu dáng",
                    "Treo sát mép trên giống tai thỏ laptop hoặc nổi tách rời",
                    Control::Choice {
                        table: "island",
                        key: "shape",
                        options: &[("hanging", "Treo mép"), ("floating", "Nổi")],
                        get: |c| if c.island.shape == Shape::Hanging { "hanging" } else { "floating" },
                    },
                ),
                row(
                    "Hiệu ứng",
                    "Độ nảy của thanh nổi và Dock",
                    Control::Choice {
                        table: "general",
                        key: "motion",
                        options: &[("springy", "Nảy"), ("calm", "Êm")],
                        get: |c| match c.general.motion {
                            MotionStyle::Calm => "calm",
                            MotionStyle::Springy => "springy",
                        },
                    },
                ),
                row("Rộng khi thu gọn", "", slider("island", "collapsed_w", 140.0, 320.0, 2.0, "", |c| c.island.collapsed_w)),
                row("Cao khi thu gọn", "", slider("island", "collapsed_h", 26.0, 44.0, 1.0, "", |c| c.island.collapsed_h)),
                row("Rộng khi mở rộng", "", slider("island", "expanded_w", OPEN_WIDTH_MIN, 800.0, 10.0, "", |c| c.island.expanded_w)),
                row("Cao khi mở rộng", "", slider("island", "expanded_h", 200.0, 400.0, 10.0, "", |c| c.island.expanded_h)),
                row("Bo góc thu gọn", "", slider("island", "radius_collapsed", 4.0, 22.0, 1.0, "", |c| c.island.radius_collapsed)),
                row("Bo góc mở rộng", "", slider("island", "radius_expanded", 12.0, 40.0, 1.0, "", |c| c.island.radius_expanded)),
                row("Khoảng cách mép trên", "Chỉ áp dụng cho kiểu nổi", slider("island", "top_offset", 0.0, 24.0, 1.0, "", |c| c.island.top_offset)),
            ],
        },
        Page {
            title: "Hành vi",
            glyph: '\u{E916}',
            rows: vec![
                row("Độ trễ mở khi rê chuột", "Thời gian giữ chuột trước khi mở rộng", slider("island", "hover_delay_ms", 0.0, 1000.0, 50.0, " ms", |c| c.island.hover_delay_ms as f32)),
                row("Độ trễ đóng khi rời chuột", "", slider("island", "collapse_delay_ms", 100.0, 1500.0, 50.0, " ms", |c| c.island.collapse_delay_ms as f32)),
                row("Thời gian hiện popup", "Thời gian hiện popup âm lượng, Caps Lock…", slider("popups", "duration_ms", 800.0, 5000.0, 100.0, " ms", |c| c.popups.duration_ms as f32)),
            ],
        },
        Page {
            title: "Popup nhanh",
            glyph: '\u{E7E7}',
            rows: vec![
                row("Âm lượng", "", toggle("popups", "volume", |c| c.popups.volume)),
                row("Tắt tiếng micrô", "", toggle("popups", "mic", |c| c.popups.mic)),
                row("Caps Lock", "", toggle("popups", "caps_lock", |c| c.popups.caps_lock)),
                row("Độ sáng", "", toggle("popups", "brightness", |c| c.popups.brightness)),
                row("Thiết bị Bluetooth", "", toggle("popups", "bluetooth", |c| c.popups.bluetooth)),
                row("Thông báo", "Thông báo mới trượt xuống từ thanh nổi", toggle("popups", "notifications", |c| c.popups.notifications)),
            ],
        },
        Page {
            title: "Thanh tác vụ",
            glyph: '\u{E75B}',
            rows: vec![
                row(
                    "Dùng Dock của PixelPerch",
                    "Ẩn thanh tác vụ Windows khi bật. Chuột phải vào Dock để hiện lại.",
                    toggle("taskbar", "enabled", |c| c.taskbar.enabled),
                ),
                row(
                    "Kiểu dáng",
                    "Gắn sát cạnh màn hình hoặc nổi tách rời",
                    Control::Choice {
                        table: "taskbar",
                        key: "shape",
                        options: &[("island", "Nổi (đảo kính)"), ("notch", "Treo mép")],
                        get: |c| match c.taskbar.shape {
                            BarShape::Notch => "notch",
                            BarShape::Island => "island",
                        },
                    },
                ),
                row(
                    "Vị trí cạnh",
                    "Dock nằm ở giữa cạnh màn hình đã chọn",
                    Control::Choice {
                        table: "taskbar",
                        key: "edge",
                        options: &[("auto", "Theo Windows"), ("bottom", "Dưới"), ("left", "Trái"), ("right", "Phải"), ("top", "Trên")],
                        get: |c| match c.taskbar.edge {
                            BarEdge::Auto => "auto",
                            BarEdge::Bottom => "bottom",
                            BarEdge::Left => "left",
                            BarEdge::Right => "right",
                            BarEdge::Top => "top",
                        },
                    },
                ),
                row(
                    "Tự động ẩn",
                    "Đẩy chuột sát cạnh màn hình để gọi lại Dock",
                    toggle("taskbar", "autohide", |c| c.taskbar.hiding() != BarHide::Off),
                ),
                row(
                    "Điều kiện ẩn Dock",
                    "Khi Tự động ẩn đang bật",
                    Control::Choice {
                        table: "taskbar",
                        key: "hide",
                        options: &[("maximized", "Khi có cửa sổ phóng to"), ("always", "Luôn ẩn")],
                        get: |c| match c.taskbar.hide {
                            BarHide::Always => "always",
                            BarHide::Maximized | BarHide::Off => "maximized",
                        },
                    },
                ),
                row(
                    "Màn hình hiển thị",
                    "",
                    Control::Choice {
                        table: "taskbar",
                        key: "monitors",
                        options: &[("all", "Mọi màn hình"), ("primary", "Màn hình chính")],
                        get: |c| match c.taskbar.monitors {
                            BarMonitors::All => "all",
                            BarMonitors::Primary => "primary",
                        },
                    },
                ),
                row(
                    "Ứng dụng trên từng màn hình",
                    "Khi dùng nhiều hơn một màn hình",
                    Control::Choice {
                        table: "taskbar",
                        key: "apps",
                        options: &[("all", "Tất cả ứng dụng"), ("screen", "Chỉ màn hình đó")],
                        get: |c| match c.taskbar.apps {
                            BarApps::All => "all",
                            BarApps::Screen => "screen",
                        },
                    },
                ),
                row("Huy hiệu chưa đọc", "Đếm số thông báo mới trên biểu tượng ứng dụng", toggle("taskbar", "badges", |c| c.taskbar.badges)),
                row("Nút tìm kiếm trên Dock", "Mở tìm kiếm của Windows", toggle("taskbar", "search", |c| c.taskbar.search)),
                row("Micrô trên Dock", "Hiện khi tắt tiếng hoặc đang dùng; bấm để mở cài đặt", toggle("taskbar", "mic", |c| c.taskbar.mic)),
                row("Mạng trên Dock", "Hiện trạng thái LAN / Wi-Fi / Offline và tên mạng khi rê chuột", toggle("taskbar", "network", |c| c.taskbar.network)),
                row("Đồng hồ trên Dock", "Thanh nổi đã hiển thị giờ khi không phát nhạc", toggle("taskbar", "clock", |c| c.taskbar.clock)),
                row("Vòng quota AI", "Hiển thị viên tròn hạn mức AI trên Dock", toggle("taskbar", "ai_ring", |c| c.taskbar.ai_ring)),
                row("Hiện màn hình nền", "Dải mảnh ở cuối Dock để thu nhỏ tất cả cửa sổ", toggle("taskbar", "desktop", |c| c.taskbar.desktop)),
                row("Phóng to biểu tượng", "Biểu tượng phóng lớn khi rê chuột qua", toggle("taskbar", "zoom", |c| c.taskbar.zoom)),
                row(
                    "Tốc độ chuyển động",
                    "Độ nhanh các hiệu ứng của Dock",
                    Control::Choice {
                        table: "taskbar",
                        key: "speed",
                        options: &[("calm", "Êm ái"), ("normal", "Bình thường"), ("quick", "Nhanh")],
                        get: |c| match c.taskbar.speed {
                            BarSpeed::Calm => "calm",
                            BarSpeed::Normal => "normal",
                            BarSpeed::Quick => "quick",
                        },
                    },
                ),
                row("Độ dày Dock", "Độ cao hoặc bề rộng của Dock", slider("taskbar", "height", 32.0, 72.0, 2.0, "", |c| c.taskbar.height_dip())),
                row("Kích thước biểu tượng", "Độ lớn biểu tượng ứng dụng", slider("taskbar", "icons", 100.0, 150.0, 10.0, "%", |c| c.taskbar.icons.clamp(100.0, 150.0))),
                row("Khoảng cách cạnh", "Khoảng trống khi chọn kiểu Dock nổi", slider("taskbar", "gap", 0.0, 24.0, 1.0, "", |c| c.taskbar.gap.clamp(0.0, 24.0))),
            ],
        },
        Page {
            title: "Thẻ",
            glyph: '\u{E8A9}',
            rows: PANELS
                .iter()
                .filter_map(|name| PanelId::from_config_name(name).map(|id| row(id.title(), panel_words(id), Control::Panel(name))))
                .chain([
                    row(
                        "Phím tắt chụp màn hình",
                        "Chọn vùng hoặc cửa sổ từ bất kỳ ứng dụng nào",
                        Control::Choice {
                            table: "screenshots",
                            key: "key",
                            options: SHOT_KEYS,
                            get: |c| chosen_key(SHOT_KEYS, c.screenshots.key),
                        },
                    ),
                    row("Chép ảnh chụp màn hình", "Sẵn sàng để dán; mỗi ảnh vẫn lưu trong thư mục dữ liệu", toggle("screenshots", "copy", |c| c.screenshots.copy)),
                    row("Xem trước tệp bằng Space", "Trong Explorer và màn hình nền; phím mũi tên chuyển tệp", toggle("preview", "enabled", |c| c.preview.enabled)),
                ])
                .collect(),
        },
        Page {
            title: "Nhạc",
            glyph: '\u{E8D6}',
            rows: vec![
                row("Nhuộm màu theo nhạc", "Đổi màu thanh nổi theo ảnh bìa khi đang phát", toggle("music", "tint", |c| c.music.tint)),
            ],
        },
        Page {
            title: "Bảng nhớ tạm",
            glyph: '\u{E77F}',
            rows: vec![
                row("Lưu lịch sử nhớ tạm", "Ghi lại những gì bạn đã sao chép", toggle("clipboard", "enabled", |c| c.clipboard.enabled)),
                row(
                    "Phím tắt mở nhanh",
                    "Mở thẳng Bảng nhớ tạm từ bất kỳ ứng dụng nào",
                    Control::Choice {
                        table: "clipboard",
                        key: "key",
                        options: CLIP_KEYS,
                        get: |c| chosen_key(CLIP_KEYS, c.clipboard.key),
                    },
                ),
                row("Bấm để dán ngay", "Bấm vào một mục để dán thẳng vào nơi đang nhập", toggle("clipboard", "paste_on_click", |c| c.clipboard.paste_on_click)),
                row("Lưu bản sao mật khẩu", "Ẩn trên màn hình và mã hóa theo tài khoản Windows", toggle("clipboard", "capture_private", |c| c.clipboard.capture_private)),
                row("Số mục lưu tối đa", "Các mục đã ghim luôn được giữ lại", slider("clipboard", "max_items", 20.0, 500.0, 10.0, "", |c| c.clipboard.max_items as f32)),
            ],
        },
        Page {
            title: "Thông báo",
            glyph: '\u{EA8F}',
            rows: vec![
                row("Hiện thông báo", "Đồng bộ thông báo Windows vào thanh nổi", toggle("notifications", "enabled", |c| c.notifications.enabled)),
                row("Ứng dụng đã tắt tiếng", "Những ứng dụng này sẽ không bật popup", Control::Muted),
            ],
        },
        Page {
            title: "Agent",
            glyph: '\u{E99A}',
            rows: vec![
                row(
                    "Cảnh báo hạn mức thấp",
                    "Hiện chấm cảnh báo trên thanh nổi khi quota còn dưới mức này (0 = tắt)",
                    slider("agent", "low_quota_warn_pct", 0.0, 50.0, 5.0, "%", |c| c.agent.low_quota_warn_pct as f32),
                ),
            ],
        },
        Page { title: "Dữ liệu & Thông tin", glyph: '\u{E946}', rows: vec![row("Thư mục dữ liệu", "Nơi lưu cấu hình và lịch sử nhớ tạm", Control::DataFolder), row("Thông tin", "", Control::About)] },
    ]
}

/// The `panels` list after switching `name` on or off; switched-on tabs go
/// back to their usual place relative to the others.
pub fn toggle_panel(current: &[String], name: &str, on: bool) -> Vec<String> {
    if on { with_panel(current, name) } else { current.iter().filter(|p| p.as_str() != name).cloned().collect() }
}

/// The slider value under `frac` (0..=1 along the track), snapped to `step`.
pub fn slider_value(frac: f32, min: f32, max: f32, step: f32) -> f32 {
    let v = min + frac.clamp(0.0, 1.0) * (max - min);
    ((v - min) / step).round() * step + min
}

/// A slider value as TOML: whole numbers without a decimal point where the
/// config field is an integer.
pub fn slider_toml(v: f32, step: f32) -> String {
    if step >= 1.0 && v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v:.1}") }
}

/// Is this theme a glass (see-through) one, for its preview card.
pub fn is_glass(b: Backdrop) -> bool {
    b == Backdrop::Glass
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::edit::{set_value, toml_string};

    #[test]
    fn every_row_writes_a_key_the_config_accepts() {
        let c = Config::default();
        for page in pages() {
            for r in page.rows {
                let (table, key, value) = match r.control {
                    Control::Toggle { table, key, get } => (table, key, get(&c).to_string()),
                    Control::Choice { table, key, get, .. } => (table, key, toml_string(get(&c))),
                    Control::Slider { table, key, step, get, .. } => (table, key, slider_toml(get(&c), step)),
                    _ => continue,
                };
                let text = set_value("", table, key, &value);
                let parsed = crate::config::parse(&text);
                assert!(parsed.is_ok(), "{table}.{key} = {value}: {:?}", parsed.err());
                assert_eq!(parsed.unwrap(), c, "{table}.{key} default must round-trip");
            }
        }
    }

    #[test]
    fn taskbar_page_edits_the_taskbar_section() {
        let page = pages().into_iter().find(|p| p.title == "Thanh tác vụ").expect("Taskbar page");
        let keys: Vec<&str> = page
            .rows
            .iter()
            .filter_map(|r| match r.control {
                Control::Toggle { table: "taskbar", key, .. }
                | Control::Choice { table: "taskbar", key, .. }
                | Control::Slider { table: "taskbar", key, .. } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(keys, ["enabled", "shape", "edge", "autohide", "hide", "monitors", "apps", "badges", "search", "mic", "network", "clock", "ai_ring", "desktop", "zoom", "speed", "height", "icons", "gap"]);
    }

    #[test]
    fn choice_options_are_valid_values() {
        for page in pages() {
            for r in page.rows {
                if let Control::Choice { table, key, options, .. } = r.control {
                    for (v, _) in options {
                        assert!(crate::config::parse(&set_value("", table, key, &toml_string(v))).is_ok(), "{table}.{key} = {v}");
                    }
                }
            }
        }
    }

    #[test]
    fn panels_switch_back_on_in_their_usual_place() {
        let cur = ["music", "clipboard"].map(String::from);
        assert_eq!(toggle_panel(&cur, "tools", true), ["music", "tools", "clipboard"]);
        assert_eq!(toggle_panel(&cur, "music", false), ["clipboard"]);
        assert_eq!(toggle_panel(&cur, "music", true), ["music", "clipboard"]);
    }

    #[test]
    fn slider_snaps_to_its_step() {
        assert_eq!(slider_value(0.0, 0.0, 1000.0, 50.0), 0.0);
        assert_eq!(slider_value(0.26, 0.0, 1000.0, 50.0), 250.0);
        assert_eq!(slider_value(2.0, 4.0, 12.0, 1.0), 12.0);
        assert_eq!(slider_toml(250.0, 50.0), "250");
    }
}
