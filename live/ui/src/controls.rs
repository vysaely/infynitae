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
