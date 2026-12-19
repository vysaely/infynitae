//! Shared crisp Cairo controls used across Infynitae UI apps (`edge-apps`, `tasks`).

use crate::draw;
use crate::look::Rgba;
use cairo::Context;
use std::f64::consts::TAU;

pub const SWITCH_W: f64 = 30.0;
pub const SWITCH_H: f64 = 16.0;

/// Pill toggle switch at `(x, y)` using theme tokens (`track`, `accent`, `on_accent`, `text`).
#[allow(clippy::too_many_arguments)]
pub fn draw_switch(
    cr: &Context,
    x: f64,
    y: f64,
    on: bool,
    track: Rgba,
    accent: Rgba,
    on_accent: Rgba,
    text: Rgba,
) {
    let fill = if on { accent } else { track };
    draw::round_rect(cr, x, y, SWITCH_W, SWITCH_H, SWITCH_H / 2.0);
    draw::set(cr, fill);
    let _ = cr.fill();
    let kx = if on { x + SWITCH_W - 8.0 } else { x + 8.0 };
    cr.new_sub_path();
    cr.arc(kx, y + SWITCH_H / 2.0, 5.5, 0.0, TAU);
    draw::set(cr, if on { on_accent } else { text });
    let _ = cr.fill();
}

/// Horizontal slider track + filled portion + thumb at `(x, mid_y)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_slider(
    cr: &Context,
    x: f64,
    mid_y: f64,
    w: f64,
    part: f64,
    bar_h: f64,
    knob_r: f64,
    track: Rgba,
    accent: Rgba,
    knob_color: Rgba,
    halo_color: Option<Rgba>,
) {
    let part = part.clamp(0.0, 1.0);
    let r = bar_h / 2.0;
    draw::round_rect(cr, x, mid_y - r, w, bar_h, r);
    draw::set(cr, track);
    let _ = cr.fill();

    if part > 0.0 {
        draw::round_rect(cr, x, mid_y - r, (w * part).max(bar_h), bar_h, r);
        draw::set(cr, accent);
        let _ = cr.fill();
    }

    let kx = x + w * part;
    if let Some(halo) = halo_color {
        cr.new_sub_path();
        cr.arc(kx, mid_y, knob_r + 1.5, 0.0, TAU);
        draw::set(cr, halo);
        let _ = cr.fill();
    }
    cr.new_sub_path();
    cr.arc(kx, mid_y, knob_r, 0.0, TAU);
    draw::set(cr, knob_color);
    let _ = cr.fill();
}

/// Slim vertical pill scrollbar thumb drawn along the right edge of a scrollable viewport.
/// Returns `Some((thumb_y, thumb_h))` when scrollable (`max_scroll > 0.5`), or `None` if the
/// entire content fits without scrolling.
#[allow(clippy::too_many_arguments)]
pub fn draw_scrollbar(
    cr: &Context,
    right_edge_x: f64,
    track_y: f64,
    track_h: f64,
    scroll: f64,
    max_scroll: f64,
    view_h: f64,
    thumb_color: Rgba,
    active: bool,
) -> Option<(f64, f64)> {
    if max_scroll <= 0.5 || track_h <= 8.0 || view_h <= 0.0 {
        return None;
    }
    let pad = 3.0;
    let usable_h = (track_h - pad * 2.0).max(8.0);
    let total_h = view_h + max_scroll;
    let thumb_h = ((view_h / total_h) * usable_h).clamp(24.0, usable_h);
    let frac = (scroll / max_scroll).clamp(0.0, 1.0);
    let thumb_y = track_y + pad + frac * (usable_h - thumb_h);
    let width = if active { 6.0 } else { 4.0 };
    let thumb_x = right_edge_x - width - 2.0;
    let alpha = if active { 0.62 } else { 0.34 };
    draw::fill_round_rect(
        cr,
        thumb_x,
        thumb_y,
        width,
        thumb_h,
        width * 0.5,
        thumb_color.alpha(thumb_color.3 * alpha),
    );
    Some((thumb_y, thumb_h))
}
