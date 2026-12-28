//! The Agent tab: Antigravity quota cards (5h & Weekly via `agy usage`),
//! live session activity in plain Vietnamese, and one-click hooks.json setup.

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

const HEAD_H: f32 = 26.0;
const QUOTA_H: f32 = 62.0;
const ROW_H: f32 = 46.0;
const ROW_GAP: f32 = 6.0;
const GLYPH_BOT: char = '\u{E99A}';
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
    if name.eq_ignore_ascii_case("Claude and GPT models") {
        "Claude & GPT"
    } else {
        name
    }
}

fn bucket_value_text(b: &QuotaBucket, now_ms: i64) -> String {
    let cd = format_reset_countdown(b.reset_unix_secs, now_ms);
    let pace_tag = match estimate_pace(b.pct, b.reset_unix_secs, b.window_secs, now_ms) {
        Some(PaceStatus::WillRunOut) => " !",
        Some(PaceStatus::Tight) => " ·",
        _ => "",
    };
    if cd.is_empty() {
        format!("{}%{pace_tag}", b.pct)
    } else {
        format!("{}% · {cd}{pace_tag}", b.pct)
    }
}

fn session_meta_text(s: &AgentSession, now_ms: i64) -> String {
    let rel = relative_time(now_ms, s.updated_at_ms);
    if s.tokens.output > 0 {
        format!("{rel} · {} out", fmt_tokens(s.tokens.output))
    } else {
        rel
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
            return ("Đang cập nhật quota…".into(), COLOR_DONE, false);
        }
        if let Some(err) = &self.quota_err {
            return (err.clone(), COLOR_WARN, false);
        }
        if let Some(q) = &self.store.quota {
            return (format!("Quota · {}", relative_time(now_ms, q.fetched_at_ms)), COLOR_DONE, true);
        }
        ("Antigravity Monitor".into(), COLOR_DONE, false)
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>, now_ms: i64) {
        let theme = p.theme.clone();
        let clear_label = if self.clear_armed.is_some_and(|at| tick_ms().saturating_sub(at) <= CLEAR_CONFIRM_MS) {
            "Xóa?"
        } else {
            "Xóa"
        };
        let hook_label = if self.hook_on { "Đã gắn Hook" } else { "Gắn Hook" };
        let refresh_label = if self.quota_loading { "Đang tải" } else { "Làm mới" };

        let st_btn = TextStyle { size: 11.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
        let clear_w = (p.text_width(clear_label, &st_btn) + 16.0).max(42.0);
        let hook_w = (p.text_width(hook_label, &st_btn) + 18.0).max(80.0);
        let ref_w = (p.text_width(refresh_label, &st_btn) + 16.0).max(58.0);

        let clear_r = RectF { x: r.x + r.w - clear_w, y: r.y + 1.0, w: clear_w, h: 24.0 };
        p.round_rect(clear_r, 12.0, fade(theme.text, 0x18));
        p.text(clear_label, clear_r, &st_btn);
        hits.push(HitRegion { rect: clear_r, action: Action::Agent(AgentAction::Clear), drag: false });

        let hook_r = RectF { x: clear_r.x - 5.0 - hook_w, y: r.y + 1.0, w: hook_w, h: 24.0 };
        let hook_bg = if self.hook_on { fade(theme.accent, 0x30) } else { fade(theme.text, 0x18) };
        p.round_rect(hook_r, 12.0, hook_bg);
        p.text(hook_label, hook_r, &TextStyle { color: if self.hook_on { theme.accent } else { theme.text }, ..st_btn });
        hits.push(HitRegion { rect: hook_r, action: Action::Agent(AgentAction::ToggleHook), drag: false });

        let ref_r = RectF { x: hook_r.x - 5.0 - ref_w, y: r.y + 1.0, w: ref_w, h: 24.0 };
        p.round_rect(ref_r, 12.0, fade(theme.text, 0x14));
        p.text(refresh_label, ref_r, &TextStyle { color: if self.quota_loading { theme.subtext } else { theme.text }, ..st_btn });
        hits.push(HitRegion { rect: ref_r, action: Action::Agent(AgentAction::RefreshQuota), drag: false });

        let (sum, hint_c, use_subtext) = self.header_status(now_ms);
        let c = if use_subtext { theme.subtext } else { hint_c };
        p.text(
            &sum,
            RectF { x: r.x, y: r.y, w: (ref_r.x - r.x - 8.0).max(0.0), h: r.h },
            &TextStyle { size: 11.5, weight: 600, color: c, ..TextStyle::default() },
        );
    }

    fn draw_quota_card(&self, p: &mut Painter, r: RectF, g: &QuotaGroup, now_ms: i64) {
        let theme = p.theme.clone();
        p.glass_card(r, 12.0);
        p.text(
            short_group_title(&g.name),
            RectF { x: r.x + 10.0, y: r.y + 4.0, w: r.w - 20.0, h: 17.0 },
            &TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() },
        );
        let mut y = r.y + 24.0;
        for b in g.buckets.iter().take(2) {
            let lbl_w = 30.0;
            let val_w = 82.0;
            p.text(
                window_label(b),
                RectF { x: r.x + 10.0, y, w: lbl_w, h: 16.0 },
                &TextStyle { size: 10.5, color: theme.subtext, ..TextStyle::default() },
            );
            let bar_x = r.x + 10.0 + lbl_w + 4.0;
            let bar_w = (r.w - 20.0 - lbl_w - val_w - 10.0).max(20.0);
            let bar_r = RectF { x: bar_x, y: y + 5.0, w: bar_w, h: 6.0 };
            p.round_rect(bar_r, 3.0, fade(theme.text, 0x1E));
            let pace = estimate_pace(b.pct, b.reset_unix_secs, b.window_secs, now_ms);
            let bar_c = match pace {
                Some(PaceStatus::WillRunOut) => COLOR_ERR,
                Some(PaceStatus::Tight) if b.pct > 10 => COLOR_WARN,
                _ => quota_color(b.pct),
            };
            if b.pct > 0 {
                let fill_w = (bar_w * (b.pct as f32 / 100.0)).max(6.0).min(bar_w);
                p.round_rect(RectF { w: fill_w, ..bar_r }, 3.0, bar_c);
            }
            let val = bucket_value_text(b, now_ms);
            let val_c = if b.pct <= 25 || matches!(pace, Some(PaceStatus::WillRunOut | PaceStatus::Tight)) { bar_c } else { theme.text };
            p.text(
                &val,
                RectF { x: r.x + r.w - 10.0 - val_w, y, w: val_w, h: 16.0 },
                &TextStyle { size: 10.5, weight: 600, color: val_c, align: Align::Right, mono: true, ..TextStyle::default() },
            );
            y += 18.0;
        }
    }

    fn draw_quota_section(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>, now_ms: i64) -> f32 {
        let theme = p.theme.clone();
        if let Some(q) = &self.store.quota
            && !q.groups.is_empty()
        {
            let shown: Vec<&QuotaGroup> = q.groups.iter().take(4).collect();
            let gap = 8.0;
            let row_gap = 6.0;
            let rows = shown.len().div_ceil(2);
            for (row_idx, chunk) in shown.chunks(2).enumerate() {
                let cols = chunk.len();
                let card_w = (r.w - gap * (cols as f32 - 1.0)) / cols as f32;
                let y = r.y + row_idx as f32 * (QUOTA_H + row_gap);
                for (col_idx, g) in chunk.iter().enumerate() {
                    let cr = RectF { x: r.x + col_idx as f32 * (card_w + gap), y, w: card_w, h: QUOTA_H };
                    self.draw_quota_card(p, cr, g, now_ms);
                }
            }
            return rows as f32 * QUOTA_H + (rows.saturating_sub(1) as f32) * row_gap;
        }

        let box_h = 38.0;
        let br = RectF { h: box_h, ..r };
        p.round_rect(br, 12.0, fade(theme.text, 0x0E));
        let msg = if self.quota_loading {
            "Đang lấy % quota Gemini & Claude từ Antigravity…"
        } else if let Some(err) = &self.quota_err {
            err.as_str()
        } else {
            "Bấm «Làm mới» để xem % quota 5h & Tuần"
        };
        p.text(
            msg,
            br,
            &TextStyle { size: 11.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() },
        );
        hits.push(HitRegion { rect: br, action: Action::Agent(AgentAction::RefreshQuota), drag: false });
        box_h
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, s: &AgentSession, now_ms: i64) {
        let theme = p.theme.clone();
        let st = effective_status(s, now_ms);
        let (st_label, dot_c) = status_badge(st, theme.accent, theme.subtext);
        p.glass_card(r, 12.0);
        p.circle(r.x + 15.0, r.y + r.h / 2.0, 4.5, dot_c);

        let right_w = 128.0;
        let tx = r.x + 28.0;
        let tw = (r.x + r.w - right_w - tx - 8.0).max(0.0);
        let model = format_model_name(&s.model);
        let title = if model.is_empty() { s.workspace.clone() } else { format!("{} · {}", s.workspace, model) };
        p.text(&title, RectF { x: tx, y: r.y + 6.0, w: tw, h: 18.0 }, &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() });
        let detail = if s.turns > 0 { format!("{} · {} lượt", s.detail, s.turns) } else { s.detail.clone() };
        p.text(&detail, RectF { x: tx, y: r.y + 24.0, w: tw, h: 16.0 }, &TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() });

        let rx = r.x + r.w - right_w - 10.0;
        p.text(st_label, RectF { x: rx, y: r.y + 6.0, w: right_w, h: 18.0 }, &TextStyle { size: 11.5, weight: 600, color: dot_c, align: Align::Right, ..TextStyle::default() });
        p.text(
            &session_meta_text(s, now_ms),
            RectF { x: rx, y: r.y + 24.0, w: right_w, h: 16.0 },
            &TextStyle { size: 10.5, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() },
        );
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

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let now_ms = now_unix_ms();
        self.draw_head(p, RectF { h: HEAD_H, ..area }, hits, now_ms);

        let q_area = RectF { y: area.y + HEAD_H + 6.0, h: QUOTA_H, ..area };
        let q_used = self.draw_quota_section(p, q_area, hits, now_ms);

        let body_y = q_area.y + q_used + 8.0;
        let body = RectF { y: body_y, h: (area.y + area.h - body_y).max(0.0), ..area };
        if self.store.sessions.is_empty() {
            let msg = if self.hook_on {
                "Đã gắn Hook — mở chat Antigravity mới để xem tiến trình xử lý"
            } else {
                "Bấm «Gắn Hook» để theo dõi trạng thái xử lý từng bước của Antigravity"
            };
            p.text(msg, body, &TextStyle { size: 11.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() });
            return;
        }
        let mut y = body.y;
        for s in &self.store.sessions {
            if y + ROW_H > body.y + body.h + 1.0 {
                break;
            }
            self.draw_row(p, RectF { x: body.x, y, w: body.w, h: ROW_H }, s, now_ms);
            y += ROW_H + ROW_GAP;
        }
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
            for g in &q.groups {
                for b in &g.buckets {
                    let pace = estimate_pace(b.pct, b.reset_unix_secs, b.window_secs, now_ms);
                    if b.pct <= 10 || pace == Some(PaceStatus::WillRunOut) {
                        worst_err = true;
                    } else if b.pct <= self.warn_pct {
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
