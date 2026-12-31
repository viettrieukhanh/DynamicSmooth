//! The music panel: art, title, artist, seek bar and transport buttons, plus
//! the closed island's live activity (art + equaliser) while playing.

use std::sync::{Arc, Weak};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::session::MusicService;
use super::timeline::{estimate_position, steady_position};
use super::{MediaSnapshot, MusicAction, empty};
use crate::config::Rgba;
use crate::controls::audio::Audio;
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Live, Panel, PanelId};
use crate::render::image::decode_art;
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const ART: f32 = 92.0;
const ART_RADIUS: f32 = 16.0;
/// Decoded art size (px); big enough for the panel at 200 % scaling.
const ART_DECODE_PX: u32 = 192;
const GLYPH_MUSIC: char = '\u{E8D6}';

/// Time for one mini EQ beat cycle (kept smooth at ~60 fps).
const FRAME_MS: u32 = 16;
/// Redraw interval when counting elapsed time without a known duration.
const COUNT_MS: u32 = 250;
/// How long a pressed button's glow takes to fade.
const PRESS_MS: u64 = 260;
const BUTTON_R: f32 = 21.0;

const SEEK_GAP: f32 = 22.0;
/// The play buttons' centre, from the top of the controls column; the
/// volume row sits under them.
const CONTROLS_CY: f32 = 32.0;
const ON_ACCENT: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

fn v(x: f32, y: f32) -> windows::Foundation::Numerics::Vector2 {
    windows::Foundation::Numerics::Vector2 { x, y }
}

/// A filled polygon with softly rounded corners.
fn soft(p: &mut Painter, pts: &[windows::Foundation::Numerics::Vector2], c: Rgba) {
    p.fill_polygon(pts, c);
    let mut ring = pts.to_vec();
    ring.push(pts[0]);
    p.stroke(&ring, 2.5, c);
}

fn play_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    soft(p, &[v(cx - s * 0.36, cy - s * 0.5), v(cx + s * 0.5, cy), v(cx - s * 0.36, cy + s * 0.5)], c);
}

fn pause_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    let w = s * 0.3;
    for x in [cx - s * 0.12 - w, cx + s * 0.12] {
        p.round_rect(RectF { x, y: cy - s * 0.5, w, h: s }, 2.5, c);
    }
}

/// Two triangles pointing right (`dir` = 1) or left (`dir` = -1).
fn skip_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, dir: f32, c: Rgba) {
    let w = s * 0.5;
    let h = s * 0.62;
    for i in [0.0, 1.0] {
        let x0 = cx + dir * (i * w - w);
        soft(p, &[v(x0, cy - h / 2.0), v(x0 + dir * w, cy), v(x0, cy + h / 2.0)], c);
    }
}

/// How often the open panel must redraw: every frame while the wave moves
/// or a press glow fades, slower while counting without duration, else never.
fn frame_interval(moving: bool, counting: bool, press_age_ms: Option<u64>) -> Option<u32> {
    let fading = press_age_ms.is_some_and(|a| a <= PRESS_MS);
    if moving || fading {
        Some(FRAME_MS)
    } else if counting {
        Some(COUNT_MS)
    } else {
        None
    }
}

/// The pressed button's glow strength, 1 at the press down to nothing.
fn press_glow(age_ms: u64) -> Option<f32> {
    (age_ms < PRESS_MS).then(|| 1.0 - age_ms as f32 / PRESS_MS as f32)
}

/// Optimistic local change after a button press, so the panel reacts
/// before the app reports back; the next snapshot replaces it.
fn local_update(s: &mut MediaSnapshot, a: MusicAction, now: u64) {
    match a {
        MusicAction::PlayPause => {
            s.position_ms = estimate_position(s, now);
            s.updated_at_ms = now;
            s.playing = !s.playing;
        }
        MusicAction::Seek(f) => {
            s.position_ms = (f.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64;
            s.updated_at_ms = now;
        }
        MusicAction::Next | MusicAction::Prev => {
            s.position_ms = 0;
            s.updated_at_ms = now;
        }
    }
}

/// Keeps EQ wave phase wrapped into `[0, 2π)` in `f64` so large `GetTickCount64`
/// uptimes never quantize when cast to `f32`.
fn eq_phase(now_ms: u64) -> f32 {
    ((now_ms as f64 * 0.0065) % std::f64::consts::TAU) as f32
}

/// Small animated 3-bar equaliser jumping smoothly at 60 fps while playing.
fn draw_eq(p: &mut Painter, x: f32, cy: f32, now: u64, playing: bool, c: Rgba) {
    let t = eq_phase(now);
    for i in 0..3 {
        let h = if playing {
            let s = (t + i as f32 * 1.45).sin() * 0.5 + 0.5;
            4.0 + s * 8.0
        } else {
            3.5
        };
        p.round_rect(RectF { x: x + i as f32 * 4.2, y: cy - h * 0.5, w: 2.5, h }, 1.25, c);
    }
}

/// Source badge pill, title, and artist tinted by album art colour.
fn draw_titles(p: &mut Painter, r: RectF, s: &MediaSnapshot, accent: Rgba, now: u64) {
    let theme = p.theme.clone();
    let app = app_name(&s.app_id);
    if !app.is_empty() {
        let badge_st = TextStyle { size: 10.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
        let eq_w = 14.0;
        let tw = p.text_width(&app, &badge_st).ceil() + 2.0;
        let bw = (8.0 + eq_w + 5.0 + tw + 9.0).min(r.w);
        let pill = RectF { x: r.x, y: r.y + 8.0, w: bw, h: 20.0 };
        p.round_rect(pill, 10.0, Rgba(accent.0, accent.1, accent.2, 0x20));
        p.stroke_round_rect_fresnel(pill.inset(0.5), 9.5, 1.0, 0.72);
        draw_eq(p, pill.x + 8.0, pill.y + pill.h * 0.5, now, s.playing, accent);
        p.text(&app, RectF { x: pill.x + 8.0 + eq_w + 4.0, y: pill.y, w: (pill.w - eq_w - 20.0).max(0.0), h: pill.h }, &badge_st);
    }

    let title = TextStyle { size: 18.5, weight: 700, color: theme.text, ..TextStyle::default() };
    let name = if s.title.is_empty() { "Không rõ tên bài" } else { s.title.as_str() };
    p.text(name, RectF { y: r.y + 34.0, h: 26.0, ..r }, &title);
    let artist = TextStyle { size: 13.0, weight: 500, color: accent, ..TextStyle::default() };
    let sub = if s.artist.is_empty() {
        if s.album.is_empty() { "Đang phát".into() } else { s.album.clone() }
    } else {
        s.artist.clone()
    };
    p.text(&sub, RectF { y: r.y + 61.0, h: 20.0, ..r }, &artist);
}

/// Liquid Glass transport buttons: glass Prev/Next pills + glowing accent Play/Pause.
fn draw_controls(
    p: &mut Painter,
    r: RectF,
    playing: bool,
    accent: Rgba,
    glow: Option<(MusicAction, f32)>,
    hits: &mut Vec<HitRegion>,
) {
    let theme = p.theme.clone();
    let cy = r.y + CONTROLS_CY;
    let right = r.x + r.w;
    let (prev, play, next) = (right - 118.0, right - 68.0, right - 18.0);
    let light = crate::ui::painter::is_light_theme(&theme);
    let side_bg = if light { Rgba(0xFF, 0xFF, 0xFF, 0x56) } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0x16) };

    // Soft translucent halo ring behind Play/Pause (avoids per-frame radial brush alloc).
    let hr = 25.0;
    p.round_rect(
        RectF { x: play - hr, y: cy - hr, w: hr * 2.0, h: hr * 2.0 },
        hr,
        Rgba(accent.0, accent.1, accent.2, if playing { 0x26 } else { 0x16 }),
    );

    for (x, rad) in [(prev, 17.0), (next, 17.0)] {
        let cr = RectF { x: x - rad, y: cy - rad, w: rad * 2.0, h: rad * 2.0 };
        p.round_rect(cr, rad, side_bg);
        p.stroke_round_rect_fresnel(cr.inset(0.5), rad - 0.5, 1.0, 0.85);
    }
    let pr = 21.0;
    let play_r = RectF { x: play - pr, y: cy - pr, w: pr * 2.0, h: pr * 2.0 };
    p.round_rect(play_r, pr, accent);
    p.stroke_round_rect_fresnel(play_r.inset(0.5), pr - 0.5, 1.0, 1.0);

    if let Some((a, k)) = glow {
        let x = match a {
            MusicAction::Prev => Some(prev),
            MusicAction::PlayPause => Some(play),
            MusicAction::Next => Some(next),
            MusicAction::Seek(_) => None,
        };
        if let Some(x) = x {
            let alpha = (k * 90.0) as u8;
            let grow = BUTTON_R * (0.9 + 0.3 * (1.0 - k));
            p.circle(x, cy, grow, Rgba(theme.text.0, theme.text.1, theme.text.2, alpha));
        }
    }
    skip_glyph(p, prev, cy, 15.0, -1.0, theme.text);
    if playing {
        pause_glyph(p, play, cy, 18.0, ON_ACCENT);
    } else {
        play_glyph(p, play + 1.5, cy, 18.0, ON_ACCENT);
    }
    skip_glyph(p, next, cy, 15.0, 1.0, theme.text);
    for (x, a) in [(prev, MusicAction::Prev), (play, MusicAction::PlayPause), (next, MusicAction::Next)] {
        let rect = RectF { x: x - 21.0, y: cy - 21.0, w: 42.0, h: 42.0 };
        hits.push(HitRegion { rect, action: Action::Music(a), drag: false });
    }
}

/// Clean Liquid Glass progress bar (iOS 26 / Apple Music style): rounded
/// track, glowing accent fill, and crisp circular white thumb.
fn draw_seek(p: &mut Painter, r: RectF, frac: f32, playing: bool, accent: Rgba) {
    let theme = p.theme.clone();
    let h = 5.0;
    let y = r.y - h * 0.5;
    let track = RectF { x: r.x, y, w: r.w, h };
    p.round_rect(track, h * 0.5, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x22));
    let frac = frac.clamp(0.0, 1.0);
    let fill_w = (r.w * frac).min(r.w);
    if fill_w > 1.0 {
        let filled = RectF { x: r.x, y, w: fill_w.max(h), h };
        if playing {
            p.round_rect(
                RectF { x: filled.x, y: y - 1.5, w: filled.w, h: h + 3.0 },
                (h + 3.0) * 0.5,
                Rgba(accent.0, accent.1, accent.2, 0x2A),
            );
        }
        p.round_rect(filled, h * 0.5, accent);
    }
    let tx = r.x + fill_w;
    let thumb_r = 5.5;
    p.circle(tx, r.y, thumb_r, theme.text);
}

type TrackKey = (String, String);

/// Elapsed time to show: uses the dragged position while scrubbing,
/// keeps advancing from `pos_ms` when `duration_ms` is unknown, and clamps
/// to `duration_ms` otherwise.
fn shown_ms(drag: Option<f32>, duration_ms: u64, pos_ms: u64) -> u64 {
    match (drag, duration_ms) {
        (Some(f), d) => (f.clamp(0.0, 1.0) as f64 * d as f64) as u64,
        (None, 0) => pos_ms,
        (None, d) => pos_ms.min(d),
    }
}

/// What is left, counted in whole seconds: it changes together with the time
/// that has passed, not a moment later.
fn left_ms(duration: u64, shown: u64) -> u64 {
    (duration / 1000).saturating_sub(shown / 1000) * 1000
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A short name for the app behind a media session (its AppUserModelID).
pub fn app_name(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    let known = [
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("opera", "Opera"),
        ("brave", "Brave"),
        ("vivaldi", "Vivaldi"),
        ("308046b0af4a39cb", "Firefox"),
        ("firefox", "Firefox"),
        ("zunemusic", "Media Player"),
        ("applemusic", "Apple Music"),
        ("youtube", "YouTube"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| lower.contains(k)) {
        return (*name).to_string();
    }
    let last = app_id.rsplit(['!', '\\', '/']).next().unwrap_or(app_id);
    let stem = last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last);
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c.flat_map(|ch| ch.to_lowercase())).collect(),
        None => String::new(),
    }
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

pub struct MusicPanel {
    svc: MusicService,
    snap: Option<MediaSnapshot>,
    /// Weak pointer to the decoded source bytes so we avoid re-decoding
    /// without pinning up to 4 MB of raw art bytes in RAM.
    art_src: Option<Weak<Vec<u8>>>,
    art: Option<ID2D1Bitmap1>,
    art_accent: Option<Rgba>,
    /// Seek fraction while the user drags the bar.
    drag: Option<f32>,
    /// The last button pressed and when, for its fading glow.
    pressed: Option<(MusicAction, u64)>,
    /// The position last shown, for the track it belongs to.
    shown_pos: Option<(TrackKey, u64)>,
    /// Speaker volume for the volume row, and the device it was read from.
    audio: Option<Audio>,
    volume: Option<(f32, bool)>,
    /// For while nothing plays.
    last: Option<empty::Last>,
    places: Vec<empty::Place>,
    brands: Brands,
}

impl MusicPanel {
    pub fn new(tx: EventSender) -> Self {
        MusicPanel {
            svc: MusicService::start(tx),
            snap: None,
            art_src: None,
            art: None,
            art_accent: None,
            drag: None,
            pressed: None,
            shown_pos: None,
            audio: None,
            volume: None,
            last: None,
            places: Vec::new(),
            brands: Brands::default(),
        }
    }

    /// Re-reads the default speaker (it may have changed) and its volume.
    fn refresh_volume(&mut self) {
        self.audio = Audio::new().ok();
        self.volume = self.audio.as_ref().and_then(Audio::volume);
    }

    /// The volume row under the play buttons: mute icon, bar, and % readout.
    fn draw_volume(&self, p: &mut Painter, r: RectF, accent: Rgba, hits: &mut Vec<HitRegion>) {
        let Some((level, muted)) = self.volume else { return };
        let theme = p.theme.clone();
        let y = r.y + r.h - 14.0;
        let icon = RectF { x: r.x + 2.0, y: y - 10.0, w: 20.0, h: 20.0 };
        p.icon(crate::controls::panel::volume_glyph(level, muted), icon, 12.0, theme.subtext);
        hits.push(HitRegion { rect: icon, action: Action::ToggleMute, drag: false });
        let pct_w = 34.0;
        let pct_txt = if muted { "Tắt".into() } else { format!("{}%", (level * 100.0).round() as u32) };
        p.text(
            &pct_txt,
            RectF { x: r.x + r.w - pct_w, y: y - 9.0, w: pct_w, h: 18.0 },
            &TextStyle { size: 10.5, weight: 500, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() },
        );
        let x = icon.x + icon.w + 6.0;
        let bar = RectF { x, y: y - 6.0, w: (r.x + r.w - pct_w - 6.0 - x).max(20.0), h: 12.0 };
        p.slider(bar, level, if muted { theme.subtext } else { accent });
        // A taller grab area than the bar; x and width must match the bar.
        hits.push(HitRegion { rect: RectF { y: bar.y - 5.0, h: bar.h + 10.0, ..bar }, action: Action::VolumeBar, drag: true });
    }

    fn accent(&self, theme_accent: Rgba) -> Rgba {
        self.art_accent.unwrap_or(theme_accent)
    }

    fn update_art(&mut self, ctx: &Ctx) {
        let src = self.snap.as_ref().and_then(|s| s.art.clone());
        let same = match (&src, &self.art_src) {
            (Some(a), Some(w)) => w.strong_count() > 0 && std::ptr::eq(Arc::as_ptr(a), w.as_ptr()),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.art = None;
        self.art_accent = None;
        if let Some(bytes) = &src {
            match decode_art(ctx.dev, bytes, ART_DECODE_PX) {
                Ok(a) => {
                    self.art = Some(a.bitmap);
                    self.art_accent = a.accent;
                }
                Err(e) => log::debug(&format!("album art decode failed: {e}")),
            }
        }
        self.art_src = src.as_ref().map(Arc::downgrade);
    }

    /// Optimistic local update so buttons feel instant; the next snapshot
    /// from the session replaces it.
    fn apply_local(&mut self, a: MusicAction) {
        let now = now_ms();
        if !matches!(a, MusicAction::Seek(_)) {
            self.pressed = Some((a, now));
        }
        if let Some(s) = &mut self.snap {
            local_update(s, a, now);
        }
        // A seek or track change is a real jump: don't hold the old time.
        self.shown_pos = None;
    }

    /// Album art (or a placeholder) framed with a crisp Liquid Glass Fresnel rim.
    fn draw_art(&self, p: &mut Painter, art: RectF, _accent: Rgba) {
        let theme = p.theme.clone();
        match &self.art {
            Some(bmp) => p.image(bmp, art, ART_RADIUS),
            _ => {
                p.round_rect(art, ART_RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14));
                p.icon(GLYPH_MUSIC, art, 30.0, theme.subtext);
            }
        }
        p.stroke_round_rect_fresnel(art.inset(0.5), ART_RADIUS - 0.5, 1.0, 1.15);
    }
}

impl Panel for MusicPanel {
    fn id(&self) -> PanelId {
        PanelId::Music
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.snap.is_none() {
            self.places = empty::places(ctx.dev);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.drag = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(s) = self.snap.clone() else { return empty::draw(p, area, self.last.as_ref(), &self.places, &mut self.brands, hits) };
        let accent = self.accent(theme.accent);
        let now = now_ms();
        let key = (s.title.clone(), s.artist.clone());
        let last = self.shown_pos.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| *p);
        let pos = steady_position(last, estimate_position(&s, now), s.playing);
        self.shown_pos = Some((key, pos));

        // Single clipped ambient art glow keeps 60 fps CPU usage low while staying rich.
        p.glass_card(area, 18.0);
        p.push_clip(area);
        p.glow(area.x + 68.0, area.y + area.h * 0.44, 175.0, Rgba(accent.0, accent.1, accent.2, if s.playing { 0x32 } else { 0x1A }));
        p.pop_clip();

        let inner = area.inset(14.0);
        let block = ART + SEEK_GAP + 24.0;
        let top = (inner.y + (inner.h - block) / 2.0).max(inner.y).round();
        let art = RectF { x: inner.x, y: top, w: ART, h: ART };
        self.draw_art(p, art, accent);
        let controls_w = 148.0;
        let tx = art.x + ART + 16.0;
        let text = RectF { x: tx, y: art.y, w: (inner.x + inner.w - controls_w - tx - 8.0).max(0.0), h: ART };
        draw_titles(p, text, &s, accent, now);
        let ctl = RectF { x: inner.x + inner.w - controls_w, y: art.y, w: controls_w, h: ART };
        let glow = self.pressed.and_then(|(a, at)| press_glow(now.saturating_sub(at)).map(|k| (a, k)));
        draw_controls(p, ctl, s.playing, accent, glow, hits);
        self.draw_volume(p, ctl, accent, hits);

        let duration = s.duration_ms;
        let frac = match (self.drag, duration) {
            (Some(f), _) => f,
            (None, 0) => 0.0,
            (None, d) => pos as f32 / d as f32,
        };
        let seek_y = art.y + ART + SEEK_GAP;
        draw_seek(p, RectF { x: inner.x, y: seek_y, w: inner.w, h: 0.0 }, frac, s.playing && duration > 0, accent);
        if duration > 0 {
            hits.push(HitRegion {
                rect: RectF { x: inner.x, y: seek_y - 12.0, w: inner.w, h: 24.0 },
                action: Action::Music(MusicAction::Seek(0.0)),
                drag: true,
            });
        }
        let shown = shown_ms(self.drag, duration, pos);
        let times = RectF { x: inner.x, y: seek_y + 9.0, w: inner.w, h: 16.0 };
        let mono = TextStyle { size: 11.5, weight: 600, color: theme.subtext, mono: true, ..TextStyle::default() };
        p.text(&fmt_time(shown), times, &mono);
        if duration > 0 {
            let rem = format!("-{}", fmt_time(left_ms(duration, shown)));
            p.text(&rem, times, &TextStyle { align: Align::Right, ..mono });
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Listen(i) => {
                if let Some(place) = self.places.get(*i) {
                    crate::controls::system::open(place.target);
                    ctx.tx.send(AppEvent::CloseIsland);
                }
                false
            }
            Action::Music(m) => {
                self.drag = None;
                self.svc.act(*m);
                self.apply_local(*m);
                true
            }
            Action::SeekPreview(f) => {
                self.drag = Some(f.clamp(0.0, 1.0));
                true
            }
            Action::SetVolume(f) => {
                let f = f.clamp(0.0, 1.0);
                if let Some(a) = &self.audio
                    && let Err(e) = a.set_volume(f)
                {
                    log::debug(&format!("music volume: {e}"));
                }
                if let Some(v) = &mut self.volume {
                    v.0 = f;
                }
                true
            }
            Action::ToggleMute => {
                if let (Some(a), Some(v)) = (&self.audio, &mut self.volume) {
                    let m = !v.1;
                    match a.set_speaker_mute(m) {
                        Ok(()) => v.1 = m,
                        Err(e) => log::debug(&format!("music mute: {e}")),
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Media(snap) => {
                let before = std::mem::replace(&mut self.snap, snap.clone());
                if let (Some(s), None) = (before, snap) {
                    self.last = Some(empty::Last { title: s.title, artist: s.artist, art: self.art.clone() });
                    self.places = empty::places(ctx.dev);
                }
                self.update_art(ctx);
                self.refresh_volume();
                true
            }
            AppEvent::Volume { level, muted } => {
                self.volume = Some((*level, *muted));
                self.snap.is_some()
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        let moving = self.snap.as_ref().is_some_and(|s| s.playing);
        let counting = false;
        let age = self.pressed.map(|(_, at)| now_ms().saturating_sub(at));
        frame_interval(moving, counting, age)
    }

    fn live(&self) -> Option<Live> {
        let s = self.snap.as_ref()?;
        if !s.playing {
            return None;
        }
        Some(Live {
            art: self.art.clone(),
            color: self.art_accent.unwrap_or(Rgba(0xFF, 0xFF, 0xFF, 0xFF)),
            playing: true,
            title: s.title.clone(),
            artist: s.artist.clone(),
        })
    }

    fn active_audio_app(&self) -> Option<String> {
        self.snap.as_ref().map(|s| s.app_id.clone()).filter(|s| !s.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn redraws_fast_only_while_playing_or_a_press_fades() {
        assert_eq!(frame_interval(true, false, None), Some(FRAME_MS));
        assert_eq!(frame_interval(false, true, None), Some(COUNT_MS));
        assert_eq!(frame_interval(false, false, None), None);
        assert_eq!(frame_interval(false, false, Some(50)), Some(FRAME_MS));
        assert_eq!(frame_interval(false, true, Some(50)), Some(FRAME_MS));
        assert_eq!(frame_interval(false, false, Some(PRESS_MS + 1)), None);
    }

    #[test]
    fn eq_phase_stays_smooth_at_high_uptime() {
        let thirty_days_ms = 30u64 * 24 * 3600 * 1000;
        let p0 = eq_phase(thirty_days_ms);
        let p1 = eq_phase(thirty_days_ms + 16);
        let p2 = eq_phase(thirty_days_ms + 32);
        assert!(p0 != p1 && p1 != p2, "16ms ticks must advance phase even after 30 days uptime");
        assert!((0.0..std::f32::consts::TAU).contains(&p0));
    }

    #[test]
    fn press_glow_fades_out() {
        assert_eq!(press_glow(0), Some(1.0));
        let mid = press_glow(PRESS_MS / 2).unwrap();
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(press_glow(PRESS_MS), None);
    }

    #[test]
    fn skipping_restarts_the_bar_at_once() {
        for a in [MusicAction::Next, MusicAction::Prev] {
            let mut s = MediaSnapshot {
                playing: true,
                position_ms: 90_000,
                duration_ms: 200_000,
                updated_at_ms: 1_000,
                rate: 1.0,
                ..Default::default()
            };
            local_update(&mut s, a, 5_000);
            assert_eq!(estimate_position(&s, 5_000), 0);
        }
    }

    #[test]
    fn time_formats_as_minutes_and_hours() {
        // Both change at the same moment.
        assert_eq!((left_ms(10_700, 2_999), left_ms(10_700, 3_000), left_ms(0, 5)), (8_000, 7_000, 0));
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(187_400), "3:07");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
        assert_eq!(shown_ms(None, 0, 42_000), 42_000);
        assert_eq!(shown_ms(None, 200_000, 210_000), 200_000);
        assert_eq!(shown_ms(Some(0.5), 200_000, 0), 100_000);
    }

    #[test]
    fn app_names_are_friendly() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("Chrome"), "Chrome");
        assert_eq!(app_name("Opera.exe"), "Opera");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("vlc.exe"), "Vlc");
    }

    fn playing() -> MusicPanel {
        let (tx, _rx) = EventSender::new(Default::default());
        let mut m = MusicPanel::new(tx);
        m.snap = Some(MediaSnapshot {
            app_id: String::new(),
            title: "Evening over the hills".into(),
            artist: "The Paper Lanterns".into(),
            album: "Slow Roads".into(),
            playing: true,
            position_ms: 83_000,
            duration_ms: 214_000,
            updated_at_ms: now_ms(),
            rate: 1.0,
            art: None,
        });
        m.art_accent = Some(Rgba(0xFF, 0xA8, 0x8C, 0xFF));
        m.volume = Some((0.62, false));
        m
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_music() {
        let mut m = playing();
        shot::tab(PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    /// The wave once round, a picture every 40 ms. It goes by the clock, so
    /// each waits a whole round and those 40 ms.
    #[test]
    #[ignore = "for scripts/film.py; takes a minute"]
    fn film_music() {
        // As in the app: the music service needs COM on the thread that drops it.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut m = playing();
        let start = std::time::Instant::now();
        for i in 0..30 {
            let at = std::time::Duration::from_millis(i * 40);
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            shot::tab_as(&format!("film-music-{i:03}"), PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 0));
                m.snap.as_mut().unwrap().updated_at_ms = now_ms();
                m.draw(p, area, hits);
            });
        }
    }
}
