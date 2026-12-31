//! The row of panel tabs at the top of the expanded island.

use crate::config::Rgba;
use crate::layout::RectF;
use crate::panels::PanelId;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

pub const TAB_ROW_HEIGHT: f32 = 40.0;
const TAB_SIZE: f32 = 32.0;
const TAB_GAP: f32 = 4.0;

/// Kept free on both sides of the tabs.
const SIDE: f32 = 44.0;

/// Where `tabs` tabs go: the first one's left edge, and how far it is from
/// one to the next. Many move closer together.
fn row(full: RectF, tabs: usize) -> (f32, f32) {
    let n = tabs.max(1) as f32;
    let step = ((full.w - 2.0 * SIDE) / n).min(TAB_SIZE + TAB_GAP);
    (full.x + (full.w - n * step) / 2.0, step)
}

/// Draws tab icons inside a floating Liquid Glass capsule bar at the top of
/// the expanded island, returning the remaining panel area below.
pub fn draw_tabs(
    p: &mut Painter,
    full: RectF,
    order: &[PanelId],
    active: PanelId,
    hover: Option<(f32, f32)>,
    hits: &mut Vec<HitRegion>,
) -> RectF {
    let (mut x, step) = row(full, order.len());
    let tray_h = TAB_SIZE + 4.0;
    let tray_y = full.y + (TAB_ROW_HEIGHT - tray_h) / 2.0 + 4.0;
    let theme = p.theme.clone();
    let light = crate::ui::painter::is_light_theme(&theme);
    let tray = RectF { x: x - 4.0, y: tray_y, w: order.len() as f32 * step + 8.0, h: tray_h };
    let tray_bg = if light { Rgba(0xFF, 0xFF, 0xFF, 0x3E) } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0x0A) };
    p.round_rect(tray, tray_h * 0.5, tray_bg);
    p.stroke_round_rect_fresnel(tray.inset(0.5), tray_h * 0.5 - 0.5, 1.0, 0.72);

    let pill_bg = if light { Rgba(0xFF, 0xFF, 0xFF, 0x8C) } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0x22) };
    let hover_bg = Rgba(theme.text.0, theme.text.1, theme.text.2, 0x10);
    let mut hovered_tab: Option<PanelId> = None;
    let pill_h = tray_h - 6.0;
    let pill_y = tray_y + 3.0;
    for &id in order {
        let r = RectF { x, y: tray_y, w: step, h: tray_h };
        let selected = id == active;
        let is_hover = hover.is_some_and(|(hx, hy)| r.contains(hx, hy));
        if is_hover {
            hovered_tab = Some(id);
        }
        let pill = RectF { x: r.x + 2.0, y: pill_y, w: (step - 4.0).max(12.0), h: pill_h };
        if selected {
            p.round_rect(pill, pill_h * 0.5, pill_bg);
            p.stroke_round_rect_fresnel(pill.inset(0.5), pill_h * 0.5 - 0.5, 1.0, 0.95);
        } else if is_hover {
            p.round_rect(pill, pill_h * 0.5, hover_bg);
        }
        let color = if selected || is_hover { theme.text } else { theme.subtext };
        if id == PanelId::Agent {
            let cx = r.x + r.w / 2.0;
            let cy = tray_y + tray_h / 2.0;
            p.ai_sparkle(cx, cy, 6.4, if selected { theme.accent } else { color });
        } else {
            p.icon(id.glyph(), r, 14.5, color);
        }
        hits.push(HitRegion { rect: r, action: Action::SelectTab(id), drag: false });
        x += step;
    }
    if let Some(id) = hovered_tab {
        let title = id.title();
        let st = TextStyle { size: 10.5, weight: 600, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        let w = (p.text_width(title, &st) + 4.0).min((full.x + full.w - 16.0 - (tray.x + tray.w) - 6.0).max(0.0));
        if w >= 24.0 {
            p.text(title, RectF { x: full.x + full.w - 16.0 - w, y: tray_y, w, h: tray_h }, &st);
        }
    }
    RectF { x: full.x + 16.0, y: full.y + TAB_ROW_HEIGHT + 8.0, w: full.w - 32.0, h: full.h - TAB_ROW_HEIGHT - 20.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_tabs_move_together_and_few_dont_spread() {
        let full = RectF { x: 10.0, y: 0.0, w: 520.0, h: 260.0 };
        let (x, step) = row(full, 14);
        assert!(step > 28.0 && step < TAB_SIZE && x >= 10.0 + SIDE);
        assert_eq!(row(full, 4).1, TAB_SIZE + TAB_GAP);
    }
}
