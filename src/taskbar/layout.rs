//! Pure layout of one dock: Start and the app icons, a divider, then the
//! "^" button, tray icons, battery and clock.
//!
//! A dock lays out along its length: left to right on a bottom or top
//! dock, top to bottom on a left or right one. Below, "along" sizes are
//! measured that way; every cell spans the dock's full thickness, and
//! positions are relative to the dock's own corner.

use crate::layout::RectF;

/// Space before the first cell and after the last.
pub const DOCK_PAD: f32 = 6.0;
/// Space inside each floating island, and the transparent gap between them.
pub const ISLAND_PAD: f32 = 8.0;
pub const ISLAND_GAP: f32 = 10.0;
pub const BUTTON_W: f32 = 36.0;
/// The slot holding the thin line between the apps and the rest.
pub const DIVIDER: f32 = 13.0;
pub const CHEVRON_W: f32 = 26.0;
pub const TRAY_W: f32 = 30.0;
/// Battery icon and percentage, side by side (stacked on a vertical dock).
pub const BATTERY_LEN: f32 = 62.0;
pub const BATTERY_LEN_V: f32 = 40.0;
/// Time over date on vertical dock, or inline "Mon 28  14:43" on horizontal dock.
pub const CLOCK_LEN: f32 = 96.0;
pub const CLOCK_LEN_V: f32 = 40.0;
/// The strip that shows the desktop, at the very end.
pub const DESKTOP_W: f32 = 16.0;

/// Where everything on one dock goes (DIPs, from the dock's corner).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DockParts {
    /// The dock's length.
    pub len: f32,
    /// Bounding rects of the glass islands (1 in notch/apps-only, 2 when split).
    pub islands: Vec<RectF>,
    pub start: RectF,
    /// None when it's switched off.
    pub search: Option<RectF>,
    pub tasks: Vec<RectF>,
    /// Shown when not every app fits; lists the rest.
    pub more: Option<RectF>,
    pub divider: RectF,
    /// The "^" button for tray icons kept off the dock.
    pub chevron: Option<RectF>,
    pub tray: Vec<RectF>,
    /// None on a PC without a microphone, or when it's switched off.
    pub mic: Option<RectF>,
    /// The active network status (LAN, Wi-Fi, or offline), when switched on.
    pub network: Option<RectF>,
    /// None on a PC without a battery.
    pub battery: Option<RectF>,
    /// Only when it's switched on (the notch shows the time too).
    pub clock: Option<RectF>,
    /// The "Show desktop" strip, when it's switched on.
    pub desktop: Option<RectF>,
    /// Circular AI quota ring cell (and 3rd capsule island when split).
    pub ai_ring: Option<RectF>,
}

/// What a dock holds besides Start.
#[derive(Clone, Copy, Debug, Default)]
pub struct Contents {
    pub search: bool,
    pub tasks: usize,
    pub tray: usize,
    pub chevron: bool,
    pub mic: bool,
    pub network: bool,
    pub battery: bool,
    pub clock: bool,
    pub desktop: bool,
    pub ai_ring: bool,
}

/// Lays out a dock `thick` DIPs thick that may be at most `max_len` long,
/// with Start's and the apps' buttons `button` long.
pub fn layout_dock(thick: f32, max_len: f32, vertical: bool, contents: Contents, button: f32) -> DockParts {
    layout_dock_split(thick, max_len, vertical, contents, button, false)
}

/// Same as `layout_dock`, optionally splitting Apps and System into two
/// independent floating islands separated by `ISLAND_GAP`.
pub fn layout_dock_split(thick: f32, max_len: f32, vertical: bool, contents: Contents, button: f32, split: bool) -> DockParts {
    let Contents { search, tasks, tray, chevron, mic, network, battery, clock, desktop, ai_ring } = contents;
    let cell = |at: f32, size: f32| {
        if vertical { RectF { x: 0.0, y: at, w: thick, h: size } } else { RectF { x: at, y: 0.0, w: size, h: thick } }
    };
    let (battery_len, clock_len) = if vertical { (BATTERY_LEN_V, CLOCK_LEN_V) } else { (BATTERY_LEN, CLOCK_LEN) };
    let battery_len = if battery { battery_len } else { 0.0 };
    let clock_len = if clock { clock_len } else { 0.0 };
    let has_tail = tray > 0 || chevron || mic || network || battery || clock || desktop;
    let two_islands = split && has_tail;
    let pad = if split { ISLAND_PAD } else { DOCK_PAD };

    // With nothing after it, there is nothing to divide; split mode uses a gap instead of a divider.
    let divider_len = if has_tail && !two_islands { DIVIDER } else { 0.0 };
    let between = if two_islands { ISLAND_PAD + ISLAND_GAP + ISLAND_PAD } else { divider_len };
    let desktop_len = if desktop { DESKTOP_W } else { 0.0 };
    let mic_len = if mic { TRAY_W } else { 0.0 };
    let net_len = if network { TRAY_W } else { 0.0 };
    let ai_tail = if ai_ring {
        if split { ISLAND_GAP + thick } else { thick }
    } else {
        0.0
    };
    let tail = between + if chevron { CHEVRON_W } else { 0.0 } + TRAY_W * tray as f32 + mic_len + net_len + battery_len + clock_len + desktop_len + ai_tail;
    let search_len = if search { button } else { 0.0 };
    let fixed = pad + button + search_len + tail + pad;

    // When the apps don't fit, keep a slot for "more".
    let (shown, more) = if fixed + button * tasks as f32 <= max_len {
        (tasks, false)
    } else {
        ((((max_len - fixed - button) / button).floor().max(0.0) as usize).min(tasks), true)
    };

    let mut at = pad;
    let start = { let r = cell(at, button); at += button; r };
    let search = search.then(|| { let r = cell(at, search_len); at += search_len; r });
    let task_cells = (0..shown).map(|_| { let r = cell(at, button); at += button; r }).collect();
    let more = more.then(|| { let r = cell(at, button); at += button; r });

    let (divider, islands, sys_start) = if two_islands {
        let apps_end = at + ISLAND_PAD;
        let sys_start = apps_end + ISLAND_GAP;
        at = sys_start + ISLAND_PAD;
        (RectF::default(), vec![cell(0.0, apps_end), RectF::default()], Some(sys_start))
    } else {
        let div = cell(at, divider_len);
        at += divider_len;
        (div, vec![], None)
    };

    let mut take = |size: f32| {
        let r = cell(at, size);
        at += size;
        r
    };
    let chevron = chevron.then(|| take(CHEVRON_W));
    let tray_cells = (0..tray).map(|_| take(TRAY_W)).collect();
    let mic = mic.then(|| take(mic_len));
    let network = network.then(|| take(net_len));
    let battery = battery.then(|| take(battery_len));
    let clock = clock.then(|| take(clock_len));
    let desktop = desktop.then(|| take(desktop_len));
    let (len, ai_ring, islands) = if let Some(ss) = sys_start {
        let sys_end = at + pad;
        if ai_ring {
            let ai_start = sys_end + ISLAND_GAP;
            let ai_cell = cell(ai_start, thick);
            (ai_start + thick, Some(ai_cell), vec![islands[0], cell(ss, sys_end - ss), ai_cell])
        } else {
            (sys_end, None, vec![islands[0], cell(ss, sys_end - ss)])
        }
    } else if split && ai_ring {
        let apps_end = at + pad;
        let ai_start = apps_end + ISLAND_GAP;
        let ai_cell = cell(ai_start, thick);
        (ai_start + thick, Some(ai_cell), vec![cell(0.0, apps_end), ai_cell])
    } else {
        let ai = ai_ring.then(|| take(thick));
        let len = at + pad;
        (len, ai, vec![cell(0.0, len)])
    };
    DockParts { len, islands, start, search, tasks: task_cells, more, divider, chevron, tray: tray_cells, mic, network, battery, clock, desktop, ai_ring }
}

impl DockParts {
    /// The same parts with every cell moved by (`dx`, `dy`): from the dock's
    /// corner to its place in a larger window.
    pub fn moved(&self, dx: f32, dy: f32) -> DockParts {
        let m = |r: RectF| RectF { x: r.x + dx, y: r.y + dy, ..r };
        DockParts {
            len: self.len,
            islands: self.islands.iter().copied().map(m).collect(),
            start: m(self.start),
            search: self.search.map(m),
            tasks: self.tasks.iter().copied().map(m).collect(),
            more: self.more.map(m),
            divider: m(self.divider),
            chevron: self.chevron.map(m),
            tray: self.tray.iter().copied().map(m).collect(),
            mic: self.mic.map(m),
            network: self.network.map(m),
            battery: self.battery.map(m),
            clock: self.clock.map(m),
            desktop: self.desktop.map(m),
            ai_ring: self.ai_ring.map(m),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Just the battery and the clock.
    const ENDS: Contents = Contents { search: false, tasks: 0, tray: 0, chevron: false, mic: false, network: false, battery: true, clock: true, desktop: false, ai_ring: false };

    #[test]
    fn the_show_desktop_strip_ends_the_dock() {
        let all = Contents { search: false, tasks: 3, tray: 1, chevron: true, mic: true, network: false, battery: true, clock: true, desktop: false, ai_ring: false };
        let without = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        let with = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..all }, BUTTON_W);
        let d = with.desktop.expect("the strip");
        assert_eq!(with.len, without.len + DESKTOP_W);
        assert_eq!((d.x, d.w, d.h), (with.len - DOCK_PAD - DESKTOP_W, DESKTOP_W, 48.0));
        assert_eq!(without.desktop, None);
        // On its own it still has a divider before it.
        let alone = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(alone.divider.w, DIVIDER);
        // Down a side dock it ends the column.
        let v = layout_dock(48.0, 900.0, true, Contents { desktop: true, ..all }, BUTTON_W).desktop.unwrap();
        assert_eq!((v.w, v.h), (48.0, DESKTOP_W));
    }

    #[test]
    fn dock_is_as_long_as_its_contents() {
        let all = Contents { search: false, tasks: 3, tray: 1, chevron: true, mic: true, network: false, battery: true, clock: true, desktop: false, ai_ring: false };
        let p = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        assert_eq!(p.len, 413.0);
        assert_eq!((p.start.x, p.tasks[2].x, p.divider.x, p.clock.map(|c| c.x)), (6.0, 114.0, 150.0, Some(311.0)));
        // The microphone sits between the tray icons and the battery.
        assert_eq!(p.mic.map(|m| (m.x, m.w)), Some((219.0, TRAY_W)));
        // Network sits between the microphone and the battery.
        let with_net = layout_dock(48.0, 1536.0, false, Contents { network: true, ..all }, BUTTON_W);
        assert_eq!(with_net.len, 413.0 + TRAY_W);
        assert_eq!(with_net.network.map(|n| (n.x, n.w)), Some((249.0, TRAY_W)));
        assert_eq!(with_net.battery.map(|b| b.x), Some(249.0 + TRAY_W));
        // Without the clock it ends after the battery.
        let p = layout_dock(48.0, 1536.0, false, Contents { clock: false, ..all }, BUTTON_W);
        assert_eq!((p.len, p.clock), (317.0, None));
        let p = layout_dock(48.0, 1536.0, false, Contents { mic: false, ..all }, BUTTON_W);
        assert_eq!((p.len, p.mic), (383.0, None));
    }

    #[test]
    fn search_comes_right_after_start_and_the_apps_make_room() {
        let p = layout_dock(48.0, 1536.0, false, Contents { search: true, tasks: 2, ..ENDS }, BUTTON_W);
        let without = layout_dock(48.0, 1536.0, false, Contents { tasks: 2, ..ENDS }, BUTTON_W);
        assert_eq!((p.search.map(|s| s.x), p.tasks[0].x, p.len), (Some(42.0), 78.0, without.len + BUTTON_W));
        assert_eq!(p.moved(10.0, 0.0).search.map(|s| s.x), Some(52.0));
        // A full dock still ends at the side.
        let p = layout_dock(48.0, 600.0, false, Contents { search: true, tasks: 30, ..ENDS }, BUTTON_W);
        assert!(p.len <= 600.0 && p.more.is_some());
    }

    #[test]
    fn with_only_apps_there_is_no_divider() {
        let p = layout_dock(48.0, 1536.0, false, Contents { tasks: 1, ..Contents::default() }, BUTTON_W);
        assert_eq!((p.divider.w, p.len), (0.0, 84.0));
    }

    #[test]
    fn crowded_dock_stops_at_the_side_and_shows_more() {
        let p = layout_dock(48.0, 600.0, false, Contents { tasks: 30, ..ENDS }, BUTTON_W);
        assert!(p.len <= 600.0 && p.more.is_some() && p.tasks.len() < 30);
    }

    #[test]
    fn vertical_dock_runs_top_to_bottom() {
        let p = layout_dock(48.0, 864.0, true, Contents { tasks: 2, ..ENDS }, BUTTON_W);
        assert_eq!(p.start, RectF { x: 0.0, y: 6.0, w: 48.0, h: 36.0 });
        assert_eq!((p.battery.map(|b| b.h), p.clock.map(|c| c.h), p.len), (Some(40.0), Some(40.0), 213.0));
    }

    #[test]
    fn no_battery_means_no_battery_cell() {
        assert!(layout_dock(48.0, 1536.0, false, Contents::default(), BUTTON_W).battery.is_none());
    }

    #[test]
    fn moved_parts_keep_their_sizes() {
        let p = layout_dock(48.0, 1536.0, false, Contents { tasks: 1, ..ENDS }, BUTTON_W);
        let m = p.moved(10.0, 2.0);
        assert_eq!(m.start, RectF { x: 16.0, y: 2.0, w: 36.0, h: 48.0 });
        assert_eq!((m.tasks[0].x, m.len), (52.0, p.len));
        assert_eq!((m.battery.map(|b| b.x), m.clock.map(|c| c.x)), (p.battery.map(|b| b.x + 10.0), p.clock.map(|c| c.x + 10.0)));
    }

    #[test]
    fn zero_tasks_still_place_the_start_button() {
        assert_eq!(layout_dock(48.0, 1536.0, false, ENDS, BUTTON_W).start.w, 36.0);
    }

    #[test]
    fn split_dock_separates_apps_and_system_into_two_islands() {
        let all = Contents { search: true, tasks: 3, tray: 1, chevron: true, mic: true, network: true, battery: true, clock: true, desktop: false, ai_ring: false };
        let p = layout_dock_split(48.0, 1536.0, false, all, BUTTON_W, true);
        assert_eq!(p.islands.len(), 2);
        assert_eq!(p.divider.w, 0.0);
        assert!((p.islands[1].x - (p.islands[0].x + p.islands[0].w) - ISLAND_GAP).abs() < 1e-4);
        assert!(p.tasks.iter().all(|t| t.x + t.w <= p.islands[0].x + p.islands[0].w));
        assert!(p.clock.unwrap().x >= p.islands[1].x);

        let apps_only = layout_dock_split(48.0, 1536.0, false, Contents { tasks: 2, ..Contents::default() }, BUTTON_W, true);
        assert_eq!(apps_only.islands.len(), 1);
    }

    #[test]
    fn split_dock_adds_circular_ai_ring_island() {
        let c = Contents { search: false, tasks: 2, tray: 0, chevron: false, mic: false, network: true, battery: false, clock: true, desktop: false, ai_ring: true };
        let p = layout_dock_split(58.0, 1536.0, false, c, BUTTON_W, true);
        assert_eq!(p.islands.len(), 3);
        let ring_isle = p.islands[2];
        assert_eq!((ring_isle.w, ring_isle.h), (58.0, 58.0));
        assert_eq!(p.ai_ring, Some(ring_isle));
    }
}
