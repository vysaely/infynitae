//! Shared Cairo/Pango drawing primitives for Infynitae UI apps (`edge-apps`, `files`, `tasks`,
//! `shot-rs`). Every text draw clears Cairo's current path so subsequent `arc()`/`line_to()`
//! calls never connect back to text coordinates.

use crate::look::{Look, Rgba};
use cairo::Context;
use std::cell::RefCell;
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

pub const SIZE_NOTE: f64 = 11.0;
pub const SIZE_SMALL: f64 = 12.0;
pub const SIZE_BODY: f64 = 13.0;
pub const SIZE_TITLE: f64 = 15.0;
const DEFAULT_FONT: &str = "sans-serif";

type FontDescCache = (String, HashMap<(u64, bool), pango::FontDescription>);

thread_local! {
    static CURRENT_FONT: RefCell<String> = RefCell::new(DEFAULT_FONT.to_string());
    static FONT_DESCS: RefCell<FontDescCache> =
        RefCell::new((DEFAULT_FONT.to_string(), HashMap::new()));
    static MEASURE_CR: RefCell<Option<Context>> = const { RefCell::new(None) };
}

struct FontGuard(Option<String>);

impl Drop for FontGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            CURRENT_FONT.with(|f| *f.borrow_mut() = prev);
        }
    }
}

/// Runs `f` with the active typeface family set from the theme (falling back to sans-serif).
pub fn with_font<R>(family: &str, f: impl FnOnce() -> R) -> R {
    let target = {
        let trimmed = family.trim();
        if trimmed.is_empty() {
            DEFAULT_FONT
        } else {
            trimmed
        }
    };
    let prev = CURRENT_FONT.with(|cell| {
        let mut cur = cell.borrow_mut();
        if cur.as_str() == target {
            None
        } else {
            Some(std::mem::replace(&mut *cur, target.to_string()))
        }
    });
    let _guard = FontGuard(prev);
    f()
}

/// Runs `f` with a reusable 1x1 Cairo context for Pango measurement without allocating a surface.
pub fn with_measure_context<R>(f: impl FnOnce(&Context) -> R) -> Option<R> {
    MEASURE_CR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
            *slot = Context::new(&surf).ok();
        }
        slot.as_ref().map(f)
    })
}

pub fn set(cr: &Context, c: Rgba) {
    cr.set_source_rgba(c.0, c.1, c.2, c.3);
}

pub fn round_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    if r <= 0.0 {
        cr.rectangle(x, y, w, h);
        return;
    }
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}

pub fn stroke_round_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64, color: Rgba) {
    round_rect(
        cr,
        x.round() + 0.5,
        y.round() + 0.5,
        (w.round() - 1.0).max(0.0),
        (h.round() - 1.0).max(0.0),
        (r - 0.5).max(0.0),
    );
    set(cr, color);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

pub fn fill_round_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64, color: Rgba) {
    round_rect(cr, x.round(), y.round(), w.round(), h.round(), r);
    set(cr, color);
    let _ = cr.fill();
}

/// 1 px horizontal divider on the half pixel.
pub fn hline(cr: &Context, x: f64, y: f64, w: f64, color: Rgba) {
    set(cr, color);
    cr.set_line_width(1.0);
    let py = y.round() + 0.5;
    cr.move_to(x.round(), py);
    cr.line_to((x + w).round(), py);
    let _ = cr.stroke();
}

/// 1 px vertical divider on the half pixel.
pub fn vline(cr: &Context, x: f64, y: f64, h: f64, color: Rgba) {
    set(cr, color);
    cr.set_line_width(1.0);
    let px = x.round() + 0.5;
    cr.move_to(px, y.round());
    cr.line_to(px, (y + h).round());
    let _ = cr.stroke();
}

/// Thin 3 px usage bar matching the edge and task manager.
pub fn bar(cr: &Context, look: &Look, x: f64, y: f64, w: f64, part: f64, fill: Rgba) {
    round_rect(cr, x, y, w, 3.0, 1.5);
    set(cr, look.track);
    let _ = cr.fill();
    if part > 0.0 {
        round_rect(cr, x, y, (w * part.clamp(0.0, 1.0)).max(3.0), 3.0, 1.5);
        set(cr, fill);
        let _ = cr.fill();
    }
}

/// Clean magnifying-glass search icon centred at `(cx_pos, cy_pos)` with lens radius `r`.
pub fn search_icon(cr: &Context, cx_pos: f64, cy_pos: f64, r: f64, color: Rgba) {
    let _ = cr.save();
    set(cr, color);
    cr.set_line_width(1.6);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.new_path();
    cr.arc(cx_pos, cy_pos, r, 0.0, TAU);
    let _ = cr.stroke();
    let d = r * std::f64::consts::FRAC_1_SQRT_2;
    cr.move_to(cx_pos + d, cy_pos + d);
    cr.line_to(cx_pos + d + 4.5, cy_pos + d + 4.5);
    let _ = cr.stroke();
    let _ = cr.restore();
}

pub struct Text<'a> {
    pub size: f64,
    pub bold: bool,
    pub color: Rgba,
    pub text: &'a str,
}

fn with_font_desc<R>(size: f64, bold: bool, f: impl FnOnce(&pango::FontDescription) -> R) -> R {
    CURRENT_FONT.with(|family_cell| {
        let family = family_cell.borrow();
        FONT_DESCS.with(|cache_cell| {
            let mut cache = cache_cell.borrow_mut();
            if cache.0 != *family {
                cache.0.clone_from(&family);
                cache.1.clear();
            }
            let key = (size.to_bits(), bold);
            let fd = cache.1.entry(key).or_insert_with(|| {
                let mut fd = pango::FontDescription::from_string(&family);
                fd.set_absolute_size(size * pango::SCALE as f64);
                fd.set_weight(if bold {
                    pango::Weight::Semibold
                } else {
                    pango::Weight::Normal
                });
                fd
            });
            f(fd)
        })
    })
}

fn with_pooled_layout<R>(cr: &Context, t: &Text, f: impl FnOnce(&pango::Layout) -> R) -> R {
    thread_local! {
        static LAYOUT: RefCell<Option<pango::Layout>> = const { RefCell::new(None) };
    }
    LAYOUT.with(|cell| {
        let mut slot = cell.borrow_mut();
        let l = match slot.as_ref() {
            Some(existing) => {
                pangocairo::functions::update_layout(cr, existing);
                existing
            }
            None => slot.insert(pangocairo::functions::create_layout(cr)),
        };
        l.set_width(-1);
        l.set_height(0);
        l.set_ellipsize(pango::EllipsizeMode::None);
        with_font_desc(t.size, t.bold, |fd| l.set_font_description(Some(fd)));
        l.set_text(t.text);
        f(l)
    })
}

fn layout(cr: &Context, t: &Text) -> pango::Layout {
    let l = pangocairo::functions::create_layout(cr);
    with_font_desc(t.size, t.bold, |fd| l.set_font_description(Some(fd)));
    l.set_text(t.text);
    l
}

/// A wrapped Pango layout in the current theme font, clamped to `max_lines` with an ellipsis when given.
pub fn wrapped_layout(
    cr: &Context,
    size: f64,
    bold: bool,
    max_w: f64,
    max_lines: Option<usize>,
    text: &str,
) -> pango::Layout {
    let l = pangocairo::functions::create_layout(cr);
    with_font_desc(size, bold, |fd| l.set_font_description(Some(fd)));
    l.set_width((max_w * pango::SCALE as f64) as i32);
    l.set_wrap(pango::WrapMode::WordChar);
    if let Some(lines) = max_lines {
        l.set_ellipsize(pango::EllipsizeMode::End);
        l.set_height(-(lines as i32));
    }
    l.set_text(text);
    l
}

pub fn measure(cr: &Context, t: &Text) -> (f64, f64) {
    let (w, h) = with_pooled_layout(cr, t, |l| l.pixel_size());
    (w as f64, h as f64)
}

pub fn text(cr: &Context, x: f64, y: f64, t: &Text) -> f64 {
    with_pooled_layout(cr, t, |l| {
        set(cr, t.color);
        cr.move_to(x.round(), y.round());
        pangocairo::functions::show_layout(cr, l);
        cr.new_path();
        l.pixel_size().0 as f64
    })
}

pub fn text_max(cr: &Context, x: f64, y: f64, max_w: f64, t: &Text) -> f64 {
    with_pooled_layout(cr, t, |l| {
        if max_w > 0.0 {
            l.set_width((max_w * pango::SCALE as f64) as i32);
            l.set_ellipsize(pango::EllipsizeMode::End);
        }
        set(cr, t.color);
        cr.move_to(x.round(), y.round());
        pangocairo::functions::show_layout(cr, l);
        cr.new_path();
        l.pixel_size().0 as f64
    })
}

/// Text wrapped at words to `max_w`, at most `lines` lines, the last one ellipsized.
pub fn wrapped(cr: &Context, max_w: f64, lines: i32, t: &Text) -> pango::Layout {
    let l = layout(cr, t);
    l.set_width((max_w * pango::SCALE as f64) as i32);
    l.set_wrap(pango::WrapMode::WordChar);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l.set_height(-lines);
    l
}

pub fn text_right(cr: &Context, x: f64, y: f64, t: &Text) -> f64 {
    let l = layout(cr, t);
    let w = l.pixel_size().0 as f64;
    set(cr, t.color);
    cr.move_to((x - w).round(), y.round());
    pangocairo::functions::show_layout(cr, &l);
    cr.new_path();
    w
}

pub fn text_center(cr: &Context, cx: f64, y: f64, t: &Text) {
    let l = layout(cr, t);
    let w = l.pixel_size().0 as f64;
    set(cr, t.color);
    cr.move_to((cx - w * 0.5).round(), y.round());
    pangocairo::functions::show_layout(cr, &l);
    cr.new_path();
}

/// Draws multi-line wrapped text clamped to `(x, y, w, h)` in the current font.
pub fn text_wrapped_clipped(
    cr: &Context,
    bounds: (f64, f64, f64, f64),
    size: f64,
    color: Rgba,
    s: &str,
) {
    let (x, y, w, max_h) = bounds;
    let l = pangocairo::functions::create_layout(cr);
    with_font_desc(size, false, |fd| l.set_font_description(Some(fd)));
    l.set_width((w.max(1.0) * pango::SCALE as f64) as i32);
    l.set_wrap(pango::WrapMode::WordChar);
    l.set_text(s);
    let _ = cr.save();
    cr.rectangle(x.round(), y.round(), w.max(0.0), max_h.max(0.0));
    cr.clip();
    set(cr, color);
    cr.move_to(x.round(), y.round());
    pangocairo::functions::show_layout(cr, &l);
    cr.new_path();
    let _ = cr.restore();
}

/// Draws centered, wrapped text limited to `max_lines` lines with trailing ellipsis.
pub fn text_center_wrap_lines(cr: &Context, x: f64, y: f64, w: f64, max_lines: i32, t: &Text) {
    let l = pangocairo::functions::create_layout(cr);
    with_font_desc(t.size, t.bold, |fd| l.set_font_description(Some(fd)));
    l.set_width((w.max(1.0) * pango::SCALE as f64) as i32);
    l.set_wrap(pango::WrapMode::WordChar);
    l.set_alignment(pango::Alignment::Center);
    l.set_height(-max_lines.max(1));
    l.set_ellipsize(pango::EllipsizeMode::End);
    l.set_text(t.text);
    set(cr, t.color);
    cr.move_to(x.round(), y.round());
    pangocairo::functions::show_layout(cr, &l);
    cr.new_path();
}

/// Measures the x offset of byte index `byte_idx` inside a single-line string in the current font.
pub fn text_index_x(cr: &Context, size: f64, s: &str, byte_idx: usize) -> f64 {
    let clamped = byte_idx.min(s.len());
    let l = pangocairo::functions::create_layout(cr);
    with_font_desc(size, false, |fd| l.set_font_description(Some(fd)));
    l.set_text(s);
    let (strong, _) = l.cursor_pos(clamped as i32);
    strong.x() as f64 / pango::SCALE as f64
}

/// Maps a local x coordinate inside a single-line string back to the nearest UTF-8 byte boundary.
pub fn text_x_to_index(cr: &Context, size: f64, s: &str, local_x: f64) -> usize {
    if s.is_empty() || local_x <= 0.0 {
        return 0;
    }
    let l = pangocairo::functions::create_layout(cr);
    with_font_desc(size, false, |fd| l.set_font_description(Some(fd)));
    l.set_text(s);
    let (inside, index, trailing) = l.xy_to_index((local_x * pango::SCALE as f64) as i32, 0);
    if !inside && local_x > 0.0 {
        let (w, _) = l.pixel_size();
        if local_x >= w as f64 {
            return s.len();
        }
    }
    let mut idx = (index.max(0) as usize).min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    if trailing > 0 && idx < s.len() {
        for _ in 0..trailing {
            if let Some(ch) = s[idx..].chars().next() {
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    idx.min(s.len())
}
