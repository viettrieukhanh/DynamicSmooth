//! The Agent tab: Antigravity quota cards (prioritized by highest 5h %),
//! plain-Vietnamese session activity, and one-click hooks.json setup.

use std::collections::HashSet;

use windows::Win32::System::SystemInformation::GetTickCount64;

use super::{
    AgentSession, AgentStore, PaceStatus, QUOTA_STALE_MS, QuotaBucket, QuotaGroup, SessionStatus, clear_store,
    effective_status, estimate_pace, format_model_name, format_reset_countdown, is_hook_installed, load_store, now_unix_ms,
    set_hook_installed, spawn_quota_refresh,
};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId, StripIndicator};
use crate::popups::PopupKind;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEAD_H: f32 = 28.0;
const SEC_H: f32 = 16.0;
const QUOTA_H: f32 = 84.0;
const ROW_H: f32 = 43.0;
const ROW_GAP: f32 = 6.0;
const WHEEL_STEP: f32 = 43.0;
const GLYPH_BOT: char = '\u{E99A}';
const GLYPH_REFRESH: char = '\u{E72C}';
const GLYPH_TRASH: char = '\u{E74D}';
const CLEAR_CONFIRM_MS: u64 = 3000;
const STOP_QUOTA_COOLDOWN_MS: i64 = 20_000;
const COLOR_DONE: Rgba = Rgba(0x34, 0xC7, 0x59, 0xFF);
const COLOR_WARN: Rgba = Rgba(0xFF, 0x9F, 0x0A, 0xFF);
const COLOR_ERR: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AgentAction {
    ToggleHook,
    Clear,
    RefreshQuota,
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Formats token counts compactly (`850`, `12.4K`, `1.8M`).
pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn quota_color(pct: u8) -> Rgba {
    if pct <= 10 {
        COLOR_ERR
    } else if pct <= 25 {
        COLOR_WARN
    } else {
        COLOR_DONE
    }
}

fn status_badge(st: SessionStatus, accent: Rgba, subtext: Rgba) -> (&'static str, Rgba) {
    match st {
        SessionStatus::Working => ("Đang chạy", accent),
        SessionStatus::Done => ("Hoàn tất", COLOR_DONE),
        SessionStatus::Error => ("Gặp lỗi", COLOR_ERR),
        SessionStatus::Idle => ("Tạm nghỉ", subtext),
    }
}

fn window_label(b: &QuotaBucket) -> &str {
    if b.window == "weekly" || b.id.contains("weekly") {
        "Tuần"
    } else if b.window == "5h" || b.id.contains("5h") {
        "5h"
    } else if !b.window.is_empty() {
        &b.window
    } else {
        "Hạn"
    }
}

fn short_group_title(name: &str) -> &str {
    if name.eq_ignore_ascii_case("Gemini Models") {
        "Gemini"
    } else if name.eq_ignore_ascii_case("Claude and GPT models") {
        "Claude & GPT"
    } else if let Some(s) = name.strip_suffix(" Models").or_else(|| name.strip_suffix(" models")) {
        s
    } else {
        name
    }
}

fn is_five_hour(b: &QuotaBucket) -> bool {
    b.window == "5h" || b.id.contains("5h")
}

fn bucket_value_text(b: &QuotaBucket, now_ms: i64) -> String {
    let cd = format_reset_countdown(b.reset_unix_secs, now_ms);
    if cd.is_empty() {
        format!("{}%", b.pct)
    } else {
        format!("{}% · {cd}", b.pct)
    }
}

pub struct AgentPanel {
    store: AgentStore,
    hook_on: bool,
    seen_stop_seq: u64,
    clear_armed: Option<u64>,
    trouble: Option<String>,
    quota_loading: bool,
    quota_err: Option<String>,
    warn_pct: u8,
    warned_buckets: HashSet<(String, Option<i64>)>,
    scroll: f32,
    popups: Vec<PopupKind>,
}

impl AgentPanel {
    pub fn new() -> Self {
        let store = load_store();
        let seen_stop_seq = store.stop_seq;
        AgentPanel {
            store,
            hook_on: is_hook_installed(),
            seen_stop_seq,
            clear_armed: None,
            trouble: None,
            quota_loading: false,
            quota_err: None,
            warn_pct: crate::config::AgentCfg::default().low_quota_warn_pct,
            warned_buckets: HashSet::new(),
            scroll: 0.0,
            popups: Vec::new(),
        }
    }

    fn reload(&mut self) -> bool {
        let fresh = load_store();
        let mut stopped = false;
        if fresh.stop_seq > self.seen_stop_seq {
            self.seen_stop_seq = fresh.stop_seq;
            stopped = true;
            if let Some(n) = &fresh.last_stop {
                let title = if n.reason == "ERROR" {
                    format!("Antigravity lỗi · {}", n.workspace)
                } else {
                    format!("Antigravity xong · {}", n.workspace)
                };
                let detail = if !n.error.is_empty() {
                    n.error.clone()
                } else if n.tokens.output > 0 {
                    format!("Đã sinh {} token đầu ra", fmt_tokens(n.tokens.output))
                } else {
                    "Đã hoàn thành lượt xử lý".into()
                };
                self.popups.push(PopupKind::Note { glyph: GLYPH_BOT, title, detail, target: Some(n.workspace.clone()) });
            }
        }
        self.store = fresh;
        stopped
    }

    fn trigger_quota_refresh(&mut self, ctx: &mut Ctx) {
        self.warn_pct = ctx.cfg.agent.low_quota_warn_pct;
        if spawn_quota_refresh(ctx.tx.clone(), ctx.cfg.agent.extra_quota_files.clone()) {
            self.quota_loading = true;
        }
    }

    fn header_status(&self, now_ms: i64) -> (String, Rgba, bool) {
        if let Some(err) = &self.trouble {
            return (err.clone(), COLOR_ERR, false);
        }
        if self.quota_loading {
            return ("Đang tải…".into(), COLOR_DONE, false);
        }
        if let Some(err) = &self.quota_err {
            return (err.clone(), COLOR_WARN, false);
        }
        if let Some(q) = &self.store.quota {
            return (format!("Antigravity · {}", relative_time(now_ms, q.fetched_at_ms)), COLOR_DONE, true);
        }
        ("Antigravity".into(), COLOR_DONE, false)
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>, now_ms: i64) {
        let theme = p.theme.clone();
        let armed = self.clear_armed.is_some_and(|at| tick_ms().saturating_sub(at) <= CLEAR_CONFIRM_MS);
        let btn_h = 26.0;
        let btn_y = r.y + (r.h - btn_h) * 0.5;
        let st_btn = TextStyle { size: 11.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };

        // Right cluster: compact Clear circle (widens to confirm), Refresh circle, and concise Hook capsule.
        let clear_w = if armed { 58.0 } else { btn_h };
        let clear_r = RectF { x: r.x + r.w - clear_w, y: btn_y, w: clear_w, h: btn_h };
        p.round_rect(clear_r, btn_h * 0.5, if armed { fade(COLOR_ERR, 0x30) } else { fade(theme.text, 0x12) });
        p.stroke_round_rect_fresnel(clear_r.inset(0.5), btn_h * 0.5 - 0.5, 1.0, 0.72);
        if armed {
            p.text("Xóa?", clear_r, &TextStyle { color: COLOR_ERR, ..st_btn });
        } else {
            p.icon(GLYPH_TRASH, clear_r, 11.5, theme.subtext);
        }
        hits.push(HitRegion { rect: clear_r, action: Action::Agent(AgentAction::Clear), drag: false });

        let ref_r = RectF { x: clear_r.x - 6.0 - btn_h, y: btn_y, w: btn_h, h: btn_h };
        p.round_rect(ref_r, btn_h * 0.5, fade(theme.text, 0x12));
        p.stroke_round_rect_fresnel(ref_r.inset(0.5), btn_h * 0.5 - 0.5, 1.0, 0.72);
        p.icon(GLYPH_REFRESH, ref_r, 11.5, if self.quota_loading { theme.subtext } else { theme.text });
        hits.push(HitRegion { rect: ref_r, action: Action::Agent(AgentAction::RefreshQuota), drag: false });

        let hook_w = 60.0;
        let hook_r = RectF { x: ref_r.x - 6.0 - hook_w, y: btn_y, w: hook_w, h: btn_h };
        let hook_bg = if self.hook_on { fade(COLOR_DONE, 0x1E) } else { fade(theme.text, 0x12) };
        let hook_dot = if self.hook_on { COLOR_DONE } else { theme.subtext };
        p.round_rect(hook_r, btn_h * 0.5, hook_bg);
        p.stroke_round_rect_fresnel(hook_r.inset(0.5), btn_h * 0.5 - 0.5, 1.0, if self.hook_on { 0.9 } else { 0.72 });
        if self.hook_on {
            p.glow(hook_r.x + 12.0, hook_r.y + hook_r.h * 0.5, 6.0, fade(COLOR_DONE, 0x55));
        }
        p.circle(hook_r.x + 12.0, hook_r.y + hook_r.h * 0.5, 3.0, hook_dot);
        p.text(
            "Hook",
            RectF { x: hook_r.x + 18.0, y: hook_r.y, w: hook_r.w - 24.0, h: hook_r.h },
            &TextStyle { color: if self.hook_on { theme.text } else { theme.subtext }, ..st_btn },
        );
        hits.push(HitRegion { rect: hook_r, action: Action::Agent(AgentAction::ToggleHook), drag: false });

        // Left: Sparkle + crisp brand title + muted update age / warning.
        p.ai_sparkle(r.x + 8.0, r.y + r.h * 0.5, 6.0, theme.accent);
        let brand_st = TextStyle { size: 13.5, weight: 700, color: theme.text, ..TextStyle::default() };
        let brand_w = p.text_width("Antigravity", &brand_st).ceil() + 2.0;
        p.text("Antigravity", RectF { x: r.x + 21.0, y: r.y, w: brand_w, h: r.h }, &brand_st);
        let (age_txt, age_col, ok) = self.header_status(now_ms);
        let meta = if ok {
            age_txt.strip_prefix("Antigravity · ").unwrap_or("").to_string()
        } else if age_txt == "Antigravity" {
            String::new()
        } else {
            age_txt
        };
        if !meta.is_empty() {
            let mx = r.x + 21.0 + brand_w + 8.0;
            let mw = (hook_r.x - mx - 10.0).max(0.0);
            if mw > 24.0 {
                p.text(
                    &meta,
                    RectF { x: mx, y: r.y + 1.0, w: mw, h: r.h },
                    &TextStyle { size: 10.5, weight: 400, color: if ok { theme.subtext } else { age_col }, ..TextStyle::default() },
                );
            }
        }
    }

    fn draw_quota_card(&self, p: &mut Painter, r: RectF, g: &QuotaGroup, is_primary: bool, now_ms: i64) {
        let theme = p.theme.clone();
        p.glass_card(r, 14.0);
        if is_primary {
            p.stroke_round_rect(r.inset(0.5), 13.5, 1.0, fade(theme.accent, 0x52));
        }

        let mut buckets: Vec<&QuotaBucket> = g.buckets.iter().collect();
        buckets.sort_by_key(|b| if is_five_hour(b) { 0u8 } else { 1u8 });
        let five_h = buckets.first().copied();
        let weekly = buckets.get(1).copied();
        let hero_pct = five_h.map(|b| b.pct).unwrap_or(0);
        let hero_pace = five_h.and_then(|b| estimate_pace(b.pct, b.reset_unix_secs, b.window_secs, now_ms));
        let hero_col = match hero_pace {
            Some(PaceStatus::WillRunOut) => COLOR_ERR,
            Some(PaceStatus::Tight) if hero_pct > 10 => COLOR_WARN,
            _ => quota_color(hero_pct),
        };

        // Row 1: Group name + quiet primary dot (left) · 5h reset countdown (right).
        let pad_x = 14.0;
        let title = short_group_title(&g.name);
        let title_st = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
        let title_w = p.text_width(title, &title_st).ceil() + 2.0;
        p.text(title, RectF { x: r.x + pad_x, y: r.y + 9.0, w: title_w, h: 16.0 }, &title_st);
        if is_primary {
            p.circle(r.x + pad_x + title_w + 6.0, r.y + 17.0, 2.8, theme.accent);
        }
        if let Some(b) = five_h {
            let cd = format_reset_countdown(b.reset_unix_secs, now_ms);
            let lbl = if cd.is_empty() { "5h".to_string() } else { format!("5h · {cd}") };
            p.text(
                &lbl,
                RectF { x: r.x + r.w - pad_x - 86.0, y: r.y + 9.0, w: 86.0, h: 16.0 },
                &TextStyle { size: 10.5, weight: 500, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() },
            );
        }

        // Row 2: Big mono 5h % hero (left) + glowing 5h bar (right, no duplicate %).
        let hero_txt = format!("{hero_pct}%");
        let hero_w = 58.0;
        p.text(
            &hero_txt,
            RectF { x: r.x + pad_x, y: r.y + 27.0, w: hero_w, h: 28.0 },
            &TextStyle { size: 22.0, weight: 700, color: hero_col, mono: true, ..TextStyle::default() },
        );
        let bar1_x = r.x + pad_x + hero_w + 8.0;
        let bar1_w = (r.x + r.w - pad_x - bar1_x).max(24.0);
        let bar1_h = 6.0;
        let bar1_r = RectF { x: bar1_x, y: r.y + 39.0, w: bar1_w, h: bar1_h };
        p.round_rect(bar1_r, bar1_h * 0.5, fade(theme.text, 0x1A));
        if hero_pct > 0 {
            let fill_w = (bar1_w * (hero_pct as f32 / 100.0)).max(bar1_h).min(bar1_w);
            p.glow(bar1_x + fill_w, bar1_r.y + bar1_h * 0.5, 9.0, fade(hero_col, 0x3A));
            p.round_rect(RectF { w: fill_w, ..bar1_r }, bar1_h * 0.5, hero_col);
        }

        // Row 3: Compact secondary weekly bar + aligned mono readout.
        if let Some(b) = weekly {
            let wy = r.y + 60.0;
            let lbl_w = 32.0;
            let val_w = 88.0;
            p.text(window_label(b), RectF { x: r.x + pad_x, y: wy, w: lbl_w, h: 16.0 }, &TextStyle { size: 10.5, color: theme.subtext, ..TextStyle::default() });
            let bar_x = r.x + pad_x + lbl_w + 4.0;
            let bar_w = (r.x + r.w - pad_x - val_w - 8.0 - bar_x).max(20.0);
            let bar_h = 4.5;
            let bar_r = RectF { x: bar_x, y: wy + (16.0 - bar_h) * 0.5, w: bar_w, h: bar_h };
            let pace = estimate_pace(b.pct, b.reset_unix_secs, b.window_secs, now_ms);
            let bar_c = match pace {
                Some(PaceStatus::WillRunOut) => COLOR_ERR,
                Some(PaceStatus::Tight) if b.pct > 10 => COLOR_WARN,
                _ => quota_color(b.pct),
            };
            p.round_rect(bar_r, bar_h * 0.5, fade(theme.text, 0x16));
            if b.pct > 0 {
                let fill_w = (bar_w * (b.pct as f32 / 100.0)).max(bar_h).min(bar_w);
                p.round_rect(RectF { w: fill_w, ..bar_r }, bar_h * 0.5, bar_c);
            }
            let warn = b.pct <= 25 || matches!(pace, Some(PaceStatus::WillRunOut | PaceStatus::Tight));
            p.text(
                &bucket_value_text(b, now_ms),
                RectF { x: r.x + r.w - pad_x - val_w, y: wy, w: val_w, h: 16.0 },
                &TextStyle { size: 10.5, weight: if warn { 600 } else { 400 }, color: if warn { bar_c } else { theme.subtext }, align: Align::Right, mono: true, ..TextStyle::default() },
            );
        }
    }

    fn draw_quota_section(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>, now_ms: i64) -> f32 {
        let theme = p.theme.clone();
        if let Some(q) = &self.store.quota
            && !q.groups.is_empty()
        {
            let mut shown: Vec<&QuotaGroup> = q.groups.iter().collect();
            shown.sort_by(|a, b| super::quota_sort_key(b).cmp(&super::quota_sort_key(a)));
            shown.truncate(4);
            let gap = 10.0;
            let row_gap = 8.0;
            let rows = shown.len().div_ceil(2);
            for (row_idx, chunk) in shown.chunks(2).enumerate() {
                let cols = chunk.len();
                let card_w = (r.w - gap * (cols as f32 - 1.0)) / cols as f32;
                let y = r.y + row_idx as f32 * (QUOTA_H + row_gap);
                for (col_idx, g) in chunk.iter().enumerate() {
                    let rank = row_idx * 2 + col_idx;
                    let cr = RectF { x: r.x + col_idx as f32 * (card_w + gap), y, w: card_w, h: QUOTA_H };
                    self.draw_quota_card(p, cr, g, rank == 0, now_ms);
                }
            }
            return rows as f32 * QUOTA_H + (rows.saturating_sub(1) as f32) * row_gap;
        }

        let box_h = 54.0;
        let br = RectF { x: r.x, y: r.y, w: r.w, h: box_h };
        p.glass_card(br, 14.0);
        let msg = if self.quota_loading {
            "Đang lấy hạn mức từ Antigravity…"
        } else if let Some(err) = &self.quota_err {
            err.as_str()
        } else {
            "Bấm nút làm mới ở trên để tải hạn mức 5h & Tuần"
        };
        p.text(msg, br, &TextStyle { size: 11.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() });
        hits.push(HitRegion { rect: br, action: Action::Agent(AgentAction::RefreshQuota), drag: false });
        box_h
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, s: &AgentSession, now_ms: i64) {
        let theme = p.theme.clone();
        let st = effective_status(s, now_ms);
        let (_, dot_c) = status_badge(st, theme.accent, theme.subtext);
        p.glass_card(r, 11.0);

        let dot_x = r.x + 14.0;
        let dot_y = r.y + 14.5;
        if st == SessionStatus::Working {
            p.glow(dot_x, dot_y, 7.0, fade(dot_c, 0x52));
        }
        p.circle(dot_x, dot_y, 3.2, dot_c);

        // Right metadata: relative time on top, token output below (no clunky wide pill badge).
        let meta_w = 78.0;
        let rx = r.x + r.w - 14.0 - meta_w;
        p.text(
            &relative_time(now_ms, s.updated_at_ms),
            RectF { x: rx, y: r.y + 6.0, w: meta_w, h: 16.0 },
            &TextStyle { size: 10.5, color: theme.subtext, align: Align::Right, ..TextStyle::default() },
        );
        let tok_txt = if s.tokens.output > 0 { format!("{} out", fmt_tokens(s.tokens.output)) } else { status_badge(st, theme.accent, theme.subtext).0.to_string() };
        p.text(
            &tok_txt,
            RectF { x: rx, y: r.y + 22.0, w: meta_w, h: 15.0 },
            &TextStyle { size: 10.0, color: if s.tokens.output > 0 { theme.subtext } else { dot_c }, align: Align::Right, mono: s.tokens.output > 0, ..TextStyle::default() },
        );

        let tx = r.x + 25.0;
        let max_tw = (rx - tx - 10.0).max(0.0);
        let ws_st = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
        let ws_w = p.text_width(&s.workspace, &ws_st).ceil().min(max_tw);
        p.text(&s.workspace, RectF { x: tx, y: r.y + 6.0, w: ws_w + 2.0, h: 16.0 }, &ws_st);
        let model = format_model_name(&s.model);
        if !model.is_empty() && max_tw - ws_w > 40.0 {
            p.text(
                &format!("· {model}"),
                RectF { x: tx + ws_w + 6.0, y: r.y + 6.5, w: (max_tw - ws_w - 6.0).max(0.0), h: 15.0 },
                &TextStyle { size: 10.5, color: theme.subtext, ..TextStyle::default() },
            );
        }
        let detail = if s.turns > 0 { format!("{} · {} lượt", s.detail, s.turns) } else { s.detail.clone() };
        p.text(&detail, RectF { x: tx, y: r.y + 22.0, w: max_tw, h: 15.0 }, &TextStyle { size: 10.5, color: theme.subtext, ..TextStyle::default() });
    }
}

impl Panel for AgentPanel {
    fn id(&self) -> PanelId {
        PanelId::Agent
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.hook_on = is_hook_installed();
        self.warn_pct = ctx.cfg.agent.low_quota_warn_pct;
        self.reload();
        let now = now_unix_ms();
        let stale = self.store.quota.as_ref().is_none_or(|q| now.saturating_sub(q.fetched_at_ms) > QUOTA_STALE_MS);
        if stale {
            self.trigger_quota_refresh(ctx);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.clear_armed = None;
        self.trouble = None;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
        true
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let now_ms = now_unix_ms();
        self.draw_head(p, RectF { h: HEAD_H, ..area }, hits, now_ms);

        let q_area = RectF { y: area.y + HEAD_H + 6.0, h: QUOTA_H, ..area };
        let q_used = self.draw_quota_section(p, q_area, hits, now_ms);

        let sec_y = q_area.y + q_used + 10.0;
        p.text("Gần đây", RectF { x: area.x + 2.0, y: sec_y, w: 120.0, h: SEC_H }, &TextStyle { size: 11.0, weight: 600, color: theme.subtext, ..TextStyle::default() });
        if self.store.today.output > 0 {
            let today_txt = format!("Hôm nay · {} out", fmt_tokens(self.store.today.output));
            p.text(&today_txt, RectF { x: area.x + 120.0, y: sec_y, w: (area.w - 122.0).max(0.0), h: SEC_H }, &TextStyle { size: 10.5, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() });
        }

        let body_y = sec_y + SEC_H + 4.0;
        let body = RectF { x: area.x, y: body_y, w: area.w, h: (area.y + area.h - body_y).max(0.0) };
        if self.store.sessions.is_empty() {
            let card_h = body.h.min(44.0).max(28.0);
            let card = RectF { x: body.x, y: body.y, w: body.w, h: card_h };
            p.glass_card(card, 12.0);
            let msg = if self.hook_on {
                "Chưa có phiên nào — mở chat mới để tự động theo dõi"
            } else {
                "Bấm «Hook» ở góc trên để theo dõi tiến trình AI"
            };
            p.text(msg, card, &TextStyle { size: 11.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() });
            return;
        }
        let total_h = self.store.sessions.len() as f32 * (ROW_H + ROW_GAP) - ROW_GAP;
        self.scroll = self.scroll.clamp(0.0, (total_h - body.h).max(0.0));
        let row_w = if total_h > body.h { body.w - 6.0 } else { body.w };
        p.push_clip(body);
        let mut y = body.y - self.scroll;
        for s in &self.store.sessions {
            if y + ROW_H >= body.y && y <= body.y + body.h {
                self.draw_row(p, RectF { x: body.x, y, w: row_w, h: ROW_H }, s, now_ms);
            }
            y += ROW_H + ROW_GAP;
        }
        p.pop_clip();
        p.v_scrollbar(body, self.scroll, total_h);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Agent(a) = a else { return false };
        match a {
            AgentAction::ToggleHook => {
                match set_hook_installed(!self.hook_on) {
                    Ok(on) => {
                        self.hook_on = on;
                        self.trouble = None;
                    }
                    Err(e) => self.trouble = Some(e),
                }
                true
            }
            AgentAction::Clear => {
                let now = tick_ms();
                if self.clear_armed.is_some_and(|at| now.saturating_sub(at) <= CLEAR_CONFIRM_MS) {
                    self.clear_armed = None;
                    clear_store();
                    self.reload();
                } else {
                    self.clear_armed = Some(now);
                }
                true
            }
            AgentAction::RefreshQuota => {
                self.trigger_quota_refresh(ctx);
                true
            }
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::AgentChanged => {
                let stopped = self.reload();
                if stopped {
                    let now = now_unix_ms();
                    let stale = self.store.quota.as_ref().is_none_or(|q| now.saturating_sub(q.fetched_at_ms) > STOP_QUOTA_COOLDOWN_MS);
                    if stale {
                        self.trigger_quota_refresh(ctx);
                    }
                }
                true
            }
            AppEvent::AgentQuota(res) => {
                self.quota_loading = false;
                self.warn_pct = ctx.cfg.agent.low_quota_warn_pct;
                match res {
                    Ok(q) => {
                        if self.warn_pct > 0 {
                            for g in &q.groups {
                                for b in &g.buckets {
                                    if b.pct <= self.warn_pct && self.warned_buckets.insert((b.id.clone(), b.reset_unix_secs)) {
                                        self.popups.push(PopupKind::Note {
                                            glyph: '\u{E9D9}',
                                            title: format!("Sắp hết hạn mức · {}", short_group_title(&g.name)),
                                            detail: format!("{} còn {}%", window_label(b), b.pct),
                                            target: None,
                                        });
                                    }
                                }
                            }
                        }
                        self.store.quota = Some(q.clone());
                        self.quota_err = None;
                    }
                    Err(err) => {
                        self.quota_err = Some(err.clone());
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }

    fn strip_indicator(&self) -> Option<StripIndicator> {
        let now_ms = now_unix_ms();
        if let Some(s) = self.store.sessions.first() {
            match effective_status(s, now_ms) {
                SessionStatus::Working => return Some(StripIndicator { glyph: GLYPH_BOT, color: Rgba(0x2B, 0xE4, 0xEA, 0xFF) }),
                SessionStatus::Error => return Some(StripIndicator { glyph: GLYPH_BOT, color: COLOR_ERR }),
                SessionStatus::Idle | SessionStatus::Done => {}
            }
        }
        if self.warn_pct > 0
            && let Some(q) = &self.store.quota
        {
            let mut worst_err = false;
            let mut worst_warn = false;
            let warn_limit = self.warn_pct.min(20);
            for g in &q.groups {
                for b in &g.buckets {
                    if b.pct <= 10 {
                        worst_err = true;
                    } else if b.pct <= warn_limit {
                        worst_warn = true;
                    }
                }
            }
            if worst_err {
                return Some(StripIndicator { glyph: '\u{E9D9}', color: COLOR_ERR });
            }
            if worst_warn {
                return Some(StripIndicator { glyph: '\u{E9D9}', color: COLOR_WARN });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::parse_rfc3339_unix_secs;
    use crate::ui::painter::shot;

    #[test]
    fn token_counts_format_compactly() {
        assert_eq!(fmt_tokens(850), "850");
        assert_eq!(fmt_tokens(1_260), "1.3K");
        assert_eq!(fmt_tokens(2_400_000), "2.4M");
    }

    #[test]
    fn strip_indicator_only_shows_while_working_or_error() {
        let mut p = AgentPanel::new();
        p.store.sessions.clear();
        assert!(p.strip_indicator().is_none());
        p.store.sessions.push(AgentSession {
            id: "1".into(),
            workspace: "DynamicPC".into(),
            status: SessionStatus::Working,
            updated_at_ms: now_unix_ms(),
            ..Default::default()
        });
        assert!(p.strip_indicator().is_some());
        p.store.sessions[0].status = SessionStatus::Done;
        assert!(p.strip_indicator().is_none());
    }

    #[test]
    fn quota_bucket_labels_and_colors_match_thresholds() {
        assert_eq!(quota_color(80), COLOR_DONE);
        assert_eq!(quota_color(18), COLOR_WARN);
        assert_eq!(quota_color(8), COLOR_ERR);
        assert_eq!(short_group_title("Gemini Models"), "Gemini");
        assert_eq!(short_group_title("Claude and GPT models"), "Claude & GPT");
        let b = QuotaBucket { id: "gemini-weekly".into(), window: "weekly".into(), pct: 82, reset_unix_secs: None, window_secs: None };
        assert_eq!(window_label(&b), "Tuần");
        assert_eq!(bucket_value_text(&b, 0), "82%");
    }

    #[test]
    #[ignore = "draws preview shot"]
    fn picture_agent() {
        let mut p = AgentPanel::new();
        p.hook_on = true;
        let now_s = parse_rfc3339_unix_secs("2026-12-14T08:25:00Z").unwrap();
        p.store = AgentStore {
            day: "2026-12-14".into(),
            today: super::super::TokenTotals { input: 24_500, cache_read: 420_000, output: 6_200 },
            quota: Some(crate::agent::QuotaSnapshot {
                fetched_at_ms: now_s * 1000,
                groups: vec![
                    QuotaGroup {
                        name: "Gemini Models".into(),
                        buckets: vec![
                            QuotaBucket {
                                id: "gemini-weekly".into(),
                                window: "weekly".into(),
                                pct: 82,
                                reset_unix_secs: parse_rfc3339_unix_secs("2026-12-21T02:30:24Z"),
                                window_secs: Some(7 * 86_400),
                            },
                            QuotaBucket {
                                id: "gemini-5h".into(),
                                window: "5h".into(),
                                pct: 66,
                                reset_unix_secs: parse_rfc3339_unix_secs("2026-12-14T12:01:53Z"),
                                window_secs: Some(5 * 3600),
                            },
                        ],
                    },
                    QuotaGroup {
                        name: "Claude and GPT models".into(),
                        buckets: vec![
                            QuotaBucket {
                                id: "3p-weekly".into(),
                                window: "weekly".into(),
                                pct: 18,
                                reset_unix_secs: parse_rfc3339_unix_secs("2026-12-15T08:23:37Z"),
                                window_secs: Some(7 * 86_400),
                            },
                            QuotaBucket { id: "3p-5h".into(), window: "5h".into(), pct: 100, reset_unix_secs: None, window_secs: Some(5 * 3600) },
                        ],
                    },
                ],
            }),
            sessions: vec![AgentSession {
                id: "1".into(),
                workspace: "DATN".into(),
                model: "gemini-4-hydrogen-high".into(),
                status: SessionStatus::Working,
                detail: "Vừa sửa tệp".into(),
                turns: 3,
                tokens: super::super::TokenTotals { input: 12_000, cache_read: 210_000, output: 50_700 },
                updated_at_ms: now_unix_ms(),
                ..Default::default()
            }],
            ..Default::default()
        };
        shot::tab(PanelId::Agent, |pt, area, hits| p.draw(pt, area, hits));
    }
}
