//! Cairo/Pango renderer and hit layout for `infynitae-calc`.
//! All colours come strictly from `infynitae_ui::look::Look` (zero hardcoded colour literals).

use crate::engine::{self, LineEval};
use crate::state::{Hit, State};
use cairo::Context;
use infynitae_ui::controls;
use infynitae_ui::draw::{self, Text};
use infynitae_ui::look::Look;

pub const MIN_W: u32 = 420;
pub const MIN_H: u32 = 300;
pub const SIDEBAR_W: f64 = 176.0;
pub const TOP_H: f64 = 38.0;
pub const FOOTER_H: f64 = 28.0;
pub const ROW_H: f64 = 28.0;
pub const TEXT_SIZE: f64 = 13.5;
pub const EDITOR_PAD_X: f64 = 14.0;
pub const EDITOR_PAD_Y: f64 = 10.0;
pub const ANSWER_COL_MIN_W: f64 = 124.0;
pub const ANSWER_COL_MAX_W: f64 = 190.0;

#[derive(Clone, Copy, Debug)]
pub struct BoxHit {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub hit: Hit,
}

#[derive(Default)]
pub struct Layout {
    pub hits: Vec<BoxHit>,
    /// Editor text area `(x, y, w, h)` in logical coordinates.
    pub editor_rect: (f64, f64, f64, f64),
    pub max_scroll: f64,
    /// Sidebar list area `(x, y, w, h)` when open.
    pub sidebar_rect: Option<(f64, f64, f64, f64)>,
    pub sidebar_max_scroll: f64,
}

impl Layout {
    pub fn at(&self, x: f64, y: f64) -> Option<Hit> {
        for b in self.hits.iter().rev() {
            if x >= b.x && x <= b.x + b.w && y >= b.y && y <= b.y + b.h {
                return Some(b.hit);
            }
        }
        None
    }

    fn push(&mut self, x: f64, y: f64, w: f64, h: f64, hit: Hit) {
        self.hits.push(BoxHit { x, y, w, h, hit });
    }
}

pub fn render(
    cr: &Context,
    look: &Look,
    state: &State,
    w: f64,
    h: f64,
    hover: Option<Hit>,
    focused: bool,
) -> Layout {
    let mut layout = Layout::default();

    draw::with_font(&look.font, || {
        // Window background
        draw::set(cr, look.window_bg());
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.fill();

        let side_w = if state.sidebar_open && w >= 500.0 {
            SIDEBAR_W
        } else {
            0.0
        };

        // ---- Left sidebar (saved note pages) ----
        if side_w > 0.0 {
            draw_sidebar(cr, look, state, side_w, h - FOOTER_H, hover, &mut layout);
            draw::vline(cr, side_w, 0.0, h - FOOTER_H, look.edge);
        }

        // ---- Top bar (sidebar toggle + active page title) ----
        let main_x = side_w;
        let main_w = (w - side_w).max(1.0);
        draw_topbar(
            cr,
            look,
            state,
            main_x,
            main_w,
            side_w > 0.0,
            hover,
            &mut layout,
        );
        draw::hline(cr, main_x, TOP_H, main_w, look.edge);

        // ---- Main scratchpad + live answer column ----
        let body_y = TOP_H + 1.0;
        let body_h = (h - body_y - FOOTER_H).max(1.0);
        draw_editor(
            cr,
            look,
            state,
            main_x,
            body_y,
            main_w,
            body_h,
            hover,
            focused,
            &mut layout,
        );

        // ---- Footer status bar ----
        let foot_y = h - FOOTER_H;
        draw::hline(cr, 0.0, foot_y, w, look.edge);
        draw_footer(cr, look, state, 0.0, foot_y, w, FOOTER_H);
    });

    layout
}

fn draw_sidebar(
    cr: &Context,
    look: &Look,
    state: &State,
    w: f64,
    h: f64,
    hover: Option<Hit>,
    layout: &mut Layout,
) {
    draw::set(cr, look.box_fill());
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();

    // Header: "Notes" + "+ New" button
    let hdr = Text {
        text: "Notes",
        size: draw::SIZE_BODY,
        bold: true,
        color: look.text,
    };
    let (_, hh) = draw::measure(cr, &hdr);
    draw::text(cr, 12.0, (TOP_H - hh) / 2.0, &hdr);

    let btn_w = 50.0;
    let btn_h = 24.0;
    let btn_x = w - btn_w - 8.0;
    let btn_y = (TOP_H - btn_h) / 2.0;
    let new_hot = hover == Some(Hit::NewPage);
    draw::fill_round_rect(
        cr,
        btn_x,
        btn_y,
        btn_w,
        btn_h,
        6.0,
        if new_hot {
            look.chosen_fill()
        } else {
            look.hover_fill()
        },
    );
    let new_t = Text {
        text: "+ New",
        size: draw::SIZE_NOTE,
        bold: true,
        color: if new_hot { look.accent_text } else { look.text },
    };
    let (_, nh) = draw::measure(cr, &new_t);
    draw::text_center(cr, btn_x + btn_w / 2.0, btn_y + (btn_h - nh) / 2.0, &new_t);
    layout.push(btn_x, btn_y, btn_w, btn_h, Hit::NewPage);

    draw::hline(cr, 0.0, TOP_H, w, look.edge);

    // Page list (scrollable when there are many pages)
    let list_y = TOP_H + 1.0;
    let list_h = (h - list_y).max(1.0);
    let row_h = 30.0;
    let stride = row_h + 2.0;
    let content_h = 12.0 + state.nb.pages.len() as f64 * stride;
    let side_max = (content_h - list_h).max(0.0);
    let side_scroll = state.sidebar_scroll.clamp(0.0, side_max);
    layout.sidebar_rect = Some((0.0, list_y, w, list_h));
    layout.sidebar_max_scroll = side_max;

    let _ = cr.save();
    cr.rectangle(0.0, list_y, w, list_h);
    cr.clip();

    for (idx, page) in state.nb.pages.iter().enumerate() {
        let y = list_y + 5.0 + idx as f64 * stride - side_scroll;
        if y + row_h <= list_y || y >= h {
            continue;
        }
        let active = idx == state.nb.active;
        let row_hot = hover == Some(Hit::Page(idx)) || hover == Some(Hit::DeletePage(idx));
        let rx = 6.0;
        let rw = w - 12.0;
        if active {
            draw::fill_round_rect(cr, rx, y, rw, row_h, 6.0, look.chosen_fill());
        } else if row_hot {
            draw::fill_round_rect(cr, rx, y, rw, row_h, 6.0, look.hover_fill());
        }

        let hy0 = y.max(list_y);
        let hy1 = (y + row_h).min(h);
        if hy1 > hy0 {
            layout.push(rx, hy0, rw, hy1 - hy0, Hit::Page(idx));
        }

        let is_renaming = state.renaming.as_ref().is_some_and(|(ri, _)| *ri == idx);
        if is_renaming {
            if let Some((_, ref draft)) = state.renaming {
                draw::stroke_round_rect(
                    cr,
                    rx + 1.0,
                    y + 1.0,
                    rw - 2.0,
                    row_h - 2.0,
                    5.0,
                    look.accent,
                );
                let rt = Text {
                    text: draft,
                    size: draw::SIZE_SMALL,
                    bold: false,
                    color: look.text,
                };
                let (tw, th) = draw::measure(cr, &rt);
                let ty = y + (row_h - th) / 2.0;
                draw::text_max(cr, rx + 8.0, ty, rw - 16.0, &rt);
                // Rename caret
                let cx = (rx + 8.0 + tw).min(rx + rw - 8.0);
                draw::set(cr, look.accent);
                cr.rectangle(cx, y + 6.0, 1.5, row_h - 12.0);
                let _ = cr.fill();
                if hy1 > hy0 {
                    layout.push(rx, hy0, rw, hy1 - hy0, Hit::RenameField);
                }
            }
        } else {
            let show_del = row_hot || (active && state.nb.pages.len() > 1);
            let del_w = if show_del { 22.0 } else { 0.0 };
            let tt = Text {
                text: &page.title,
                size: draw::SIZE_SMALL,
                bold: active,
                color: if active { look.accent_text } else { look.text },
            };
            let (_, th) = draw::measure(cr, &tt);
            draw::text_max(
                cr,
                rx + 10.0,
                y + (row_h - th) / 2.0,
                (rw - 16.0 - del_w).max(16.0),
                &tt,
            );

            if show_del {
                let dx = rx + rw - del_w;
                let del_hot = hover == Some(Hit::DeletePage(idx));
                if del_hot {
                    draw::fill_round_rect(
                        cr,
                        dx,
                        y + 4.0,
                        20.0,
                        row_h - 8.0,
                        4.0,
                        look.alert.alpha(0.22),
                    );
                }
                let dt = Text {
                    text: "×",
                    size: draw::SIZE_BODY,
                    bold: false,
                    color: if del_hot { look.alert } else { look.muted },
                };
                let (_, dh) = draw::measure(cr, &dt);
                draw::text_center(cr, dx + 10.0, y + (row_h - dh) / 2.0, &dt);
                if hy1 > hy0 {
                    layout.push(dx, hy0, del_w, hy1 - hy0, Hit::DeletePage(idx));
                }
            }
        }
    }
    let _ = cr.restore();
    controls::draw_scrollbar(
        cr,
        w,
        list_y,
        list_h,
        side_scroll,
        side_max,
        list_h,
        look.muted,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_topbar(
    cr: &Context,
    look: &Look,
    state: &State,
    x: f64,
    w: f64,
    sidebar_visible: bool,
    hover: Option<Hit>,
    layout: &mut Layout,
) {
    // Sidebar toggle button
    let bx = x + 10.0;
    let by = (TOP_H - 24.0) / 2.0;
    let bw = 26.0;
    let bh = 24.0;
    let hot = hover == Some(Hit::ToggleSidebar);
    if hot {
        draw::fill_round_rect(cr, bx, by, bw, bh, 6.0, look.hover_fill());
    }
    let ic = Text {
        text: if sidebar_visible { "«" } else { "»" },
        size: draw::SIZE_BODY,
        bold: true,
        color: if hot { look.text } else { look.muted },
    };
    let (_, ih) = draw::measure(cr, &ic);
    draw::text_center(cr, bx + bw / 2.0, by + (bh - ih) / 2.0, &ic);
    layout.push(bx, by, bw, bh, Hit::ToggleSidebar);

    // Active page title (or inline rename box when sidebar is hidden/narrow)
    let title_x = bx + bw + 8.0;
    let title_max_w = (w - 130.0).max(40.0);
    if !sidebar_visible {
        if let Some((_, ref draft)) = state.renaming {
            let rx = title_x;
            let ry = (TOP_H - 26.0) / 2.0;
            let rw = title_max_w;
            let rh = 26.0;
            draw::stroke_round_rect(cr, rx, ry, rw, rh, 5.0, look.accent);
            let rt = Text {
                text: draft,
                size: draw::SIZE_SMALL,
                bold: false,
                color: look.text,
            };
            let (tw, th) = draw::measure(cr, &rt);
            draw::text_max(
                cr,
                rx + 8.0,
                ry + (rh - th) / 2.0,
                (rw - 16.0).max(16.0),
                &rt,
            );
            let cx = (rx + 8.0 + tw).min(rx + rw - 8.0);
            draw::set(cr, look.accent);
            cr.rectangle(cx, ry + 5.0, 1.5, rh - 10.0);
            let _ = cr.fill();
            layout.push(rx, ry, rw, rh, Hit::RenameField);
        } else {
            let title = &state.active_page().title;
            let tt = Text {
                text: title,
                size: draw::SIZE_BODY,
                bold: true,
                color: look.text,
            };
            let (_, th) = draw::measure(cr, &tt);
            draw::text_max(cr, title_x, (TOP_H - th) / 2.0, title_max_w, &tt);
        }
    } else {
        let title = &state.active_page().title;
        let tt = Text {
            text: title,
            size: draw::SIZE_BODY,
            bold: true,
            color: look.text,
        };
        let (_, th) = draw::measure(cr, &tt);
        draw::text_max(cr, title_x, (TOP_H - th) / 2.0, title_max_w, &tt);
    }

    // DEG indicator pill on top-right
    let pill_w = 42.0;
    let pill_h = 20.0;
    let px = x + w - pill_w - 12.0;
    let py = (TOP_H - pill_h) / 2.0;
    draw::fill_round_rect(cr, px, py, pill_w, pill_h, 5.0, look.hover_fill());
    let deg = Text {
        text: "DEG",
        size: draw::SIZE_NOTE,
        bold: true,
        color: look.muted,
    };
    let (_, dh) = draw::measure(cr, &deg);
    draw::text_center(cr, px + pill_w / 2.0, py + (pill_h - dh) / 2.0, &deg);
}

#[allow(clippy::too_many_arguments)]
fn draw_editor(
    cr: &Context,
    look: &Look,
    state: &State,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    hover: Option<Hit>,
    focused: bool,
    layout: &mut Layout,
) {
    let ans_w = (w * 0.30).clamp(ANSWER_COL_MIN_W, ANSWER_COL_MAX_W);
    let text_w = (w - ans_w).max(80.0);
    let div_x = x + text_w;

    layout.editor_rect = (x, y, text_w, h);
    layout.push(x, y, text_w, h, Hit::Editor);

    let line_count = state.line_count();
    let content_h = EDITOR_PAD_Y * 2.0 + line_count as f64 * ROW_H;
    let max_scroll = (content_h - h).max(0.0);
    layout.max_scroll = max_scroll;
    let scroll = state.scroll.clamp(0.0, max_scroll);

    // Subtle answer gutter background + divider
    draw::set(cr, look.box_fill());
    cr.rectangle(div_x, y, ans_w, h);
    let _ = cr.fill();
    draw::vline(cr, div_x, y, h, look.edge);

    let _ = cr.save();
    cr.rectangle(x, y, w, h);
    cr.clip();

    // Empty page placeholder hint
    if state.text().is_empty() {
        let hints = [
            "Type calculations or notes — answers update live on the right",
            "Examples:  loot = 250k   ·   each = loot / 4   ·   sum",
            "Arma mortar:  hypot(dx, dy)   ·   bearing(dx, dy)   ·   deg2mil(az)",
        ];
        for (i, line) in hints.iter().enumerate() {
            let ty = y + EDITOR_PAD_Y + i as f64 * ROW_H + 5.0;
            let ht = Text {
                text: line,
                size: draw::SIZE_SMALL,
                bold: false,
                color: look.muted.alpha(0.65),
            };
            draw::text_max(cr, x + EDITOR_PAD_X, ty, text_w - EDITOR_PAD_X * 2.0, &ht);
        }
    }

    let (cur_line, cur_col) = state.line_col(state.cursor);
    let sel = state.selection_range();
    let mut line_start = 0usize;

    for (idx, raw_line) in state.text().split('\n').enumerate() {
        let line_len = raw_line.len();
        let line_end = line_start + line_len;
        let ry = y + EDITOR_PAD_Y + idx as f64 * ROW_H - scroll;

        if ry + ROW_H >= y && ry <= y + h {
            // Active line subtle tint
            if idx == cur_line && state.renaming.is_none() {
                draw::set(cr, look.hover_fill());
                cr.rectangle(x, ry, w, ROW_H);
                let _ = cr.fill();
            }

            // Selection highlight on this line
            if let Some((sa, sb)) = sel {
                if sb > line_start && sa < line_end + 1 {
                    let s0 = sa.saturating_sub(line_start).min(line_len);
                    let s1 = sb.saturating_sub(line_start).min(line_len);
                    let sx0 = x + EDITOR_PAD_X + draw::text_index_x(cr, TEXT_SIZE, raw_line, s0);
                    let mut sx1 =
                        x + EDITOR_PAD_X + draw::text_index_x(cr, TEXT_SIZE, raw_line, s1);
                    if sb > line_end {
                        sx1 += 6.0;
                    }
                    if sx1 > sx0 {
                        draw::fill_round_rect(
                            cr,
                            sx0,
                            ry + 3.0,
                            (sx1 - sx0).min(div_x - sx0 - 4.0).max(0.0),
                            ROW_H - 6.0,
                            3.0,
                            look.accent.alpha(0.28),
                        );
                    }
                }
            }

            let eval = state.eval.lines.get(idx);
            let (text_color, text_bold) = match eval {
                Some(LineEval::Note { heading: true }) => (look.text, true),
                Some(LineEval::Note { heading: false }) => (look.muted, false),
                _ => (look.text, false),
            };
            let lt = Text {
                text: raw_line,
                size: TEXT_SIZE,
                bold: text_bold,
                color: text_color,
            };
            let (_, th) = draw::measure(cr, &lt);
            let ty = ry + (ROW_H - th) / 2.0;
            draw::text_max(
                cr,
                x + EDITOR_PAD_X,
                ty,
                (text_w - EDITOR_PAD_X * 2.0).max(10.0),
                &lt,
            );

            // Caret on active line
            if focused && idx == cur_line && state.renaming.is_none() {
                let cx = x + EDITOR_PAD_X + draw::text_index_x(cr, TEXT_SIZE, raw_line, cur_col);
                if cx < div_x - 2.0 {
                    draw::set(cr, look.accent);
                    cr.rectangle(cx, ry + 5.0, 1.8, ROW_H - 10.0);
                    let _ = cr.fill();
                }
            }

            // Right-aligned live result or error (clipped strictly inside the answer column)
            match eval {
                Some(LineEval::Value { formatted, .. }) => {
                    let ans_hot = hover == Some(Hit::Answer(idx));
                    if ans_hot {
                        draw::fill_round_rect(
                            cr,
                            div_x + 6.0,
                            ry + 2.0,
                            ans_w - 14.0,
                            ROW_H - 4.0,
                            5.0,
                            look.accent.alpha(0.18),
                        );
                    }
                    let at = Text {
                        text: formatted,
                        size: TEXT_SIZE,
                        bold: true,
                        color: if ans_hot { look.text } else { look.accent_text },
                    };
                    let (_, ah) = draw::measure(cr, &at);
                    let _ = cr.save();
                    cr.rectangle(div_x + 6.0, y, (ans_w - 12.0).max(0.0), h);
                    cr.clip();
                    draw::text_right(cr, x + w - 14.0, ry + (ROW_H - ah) / 2.0, &at);
                    let _ = cr.restore();
                    let hy0 = ry.max(y);
                    let hy1 = (ry + ROW_H).min(y + h);
                    if hy1 > hy0 {
                        layout.push(div_x + 2.0, hy0, ans_w - 4.0, hy1 - hy0, Hit::Answer(idx));
                    }
                }
                Some(LineEval::Error(err)) => {
                    let et = Text {
                        text: err,
                        size: draw::SIZE_NOTE,
                        bold: false,
                        color: look.alert.alpha(0.85),
                    };
                    let (_, eh) = draw::measure(cr, &et);
                    let _ = cr.save();
                    cr.rectangle(div_x + 6.0, y, (ans_w - 12.0).max(0.0), h);
                    cr.clip();
                    draw::text_right(cr, x + w - 14.0, ry + (ROW_H - eh) / 2.0, &et);
                    let _ = cr.restore();
                }
                _ => {}
            }
        }

        line_start = line_end + 1;
    }

    let _ = cr.restore();

    controls::draw_scrollbar(cr, x + w, y, h, scroll, max_scroll, h, look.muted, false);
}

fn draw_footer(cr: &Context, look: &Look, state: &State, x: f64, y: f64, w: f64, h: f64) {
    draw::set(cr, look.card);
    cr.rectangle(x, y, w, h);
    let _ = cr.fill();

    let left_msg = if let Some((ref toast, _)) = state.toast {
        toast.as_str()
    } else if state.renaming.is_some() {
        "Enter to save name  ·  Esc to cancel"
    } else {
        "Click any answer to copy  ·  Ctrl+N new  ·  F2 rename  ·  Ctrl+B notes"
    };
    let lt = Text {
        text: left_msg,
        size: draw::SIZE_NOTE,
        bold: state.toast.is_some(),
        color: if state.toast.is_some() {
            look.accent_text
        } else {
            look.muted
        },
    };
    let (_, lh) = draw::measure(cr, &lt);
    draw::text_max(cr, x + 12.0, y + (h - lh) / 2.0, (w - 180.0).max(40.0), &lt);

    if let Some(sum) = state.eval.active_block_sum {
        let label = format!(
            "sum ({}) = {}",
            state.eval.active_block_count,
            engine::format_display(sum)
        );
        let rt = Text {
            text: &label,
            size: draw::SIZE_NOTE,
            bold: true,
            color: look.accent_text,
        };
        let (_, rh) = draw::measure(cr, &rt);
        draw::text_right(cr, x + w - 12.0, y + (h - rh) / 2.0, &rt);
    }
}

/// Maps a logical `(x, y)` click inside `layout.editor_rect` to a UTF-8 byte offset in `state.text()`.
pub fn hit_test_editor(look: &Look, state: &State, layout: &Layout, x: f64, y: f64) -> usize {
    let (ex, ey, _, _) = layout.editor_rect;
    let scroll = state.scroll.clamp(0.0, layout.max_scroll);
    let rel_y = (y - ey + scroll - EDITOR_PAD_Y).max(0.0);
    let line_idx = (rel_y / ROW_H).floor() as usize;
    let line_idx = line_idx.min(state.line_count().saturating_sub(1));
    let (ls, le) = state.line_byte_range(line_idx);
    let line_str = &state.text()[ls..le];
    let local_x = (x - ex - EDITOR_PAD_X).max(0.0);
    let col = draw::with_font(&look.font, || {
        draw::with_measure_context(|cr| draw::text_x_to_index(cr, TEXT_SIZE, line_str, local_x))
    })
    .unwrap_or(line_str.len());
    ls + col.min(line_str.len())
}
