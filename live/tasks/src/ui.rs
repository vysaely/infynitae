//! Draws the window (docs/design/EDGE_DESIGN.md, "One style for every module"): the search and
//! the pages on the left, then the page's cards, or the search's results. Returns where each
//! control is, for the pointer.

use crate::about;
use crate::apps::{Group, Kind};
use crate::draw::{self, Text, SIZE_BODY, SIZE_NOTE, SIZE_SMALL, SIZE_TITLE};
use crate::history::{self, History, Use};
use crate::lists::{Service, Source, StartItem, Verb};
use crate::look::{Look, Rgba};
use crate::procs::{user_name, Details, Proc};
use crate::screens::Field;
use crate::settings::{self as edits, Edit};
use crate::state::{lower, Act, Answer, Column, ContextMenu, Detail, Hit, Line, Row, State, TABS};
use crate::system::{Lines, Series, SystemReader, LINE};
use cairo::Context;
use infynitae_settings::config::is_on;
use infynitae_settings::pages::{self, keys, Page};
use infynitae_settings::search::Group as Heading;
use infynitae_settings::After;

pub const MIN_W: u32 = 960;
pub const MIN_H: u32 = 620;

const PAD: f64 = 12.0;
const NAV_W: f64 = 196.0;
const ASIDE_W: f64 = 280.0;
const INSET_X: f64 = 18.0;
const INSET_Y: f64 = 16.0;
/// the list tabs' memory or time column, and the bar in it
const MEASURE_W: f64 = 220.0;
const MEASURE_BAR_W: f64 = MEASURE_W - 80.0;
pub const ROW_H: f64 = 42.0;
const BIG: f64 = 22.0;
/// a sidebar entry, a choice under an open pick, a heading over Settings rows
const LINE_H: f64 = 32.0;
/// a row of the Details table
const TABLE_ROW_H: f64 = 26.0;
/// a Settings row and a search result (the edge's row height)
const SETTING_H: f64 = 40.0;
const SWITCH_W: f64 = 30.0;
const SWITCH_H: f64 = 16.0;
/// a slider's track, left of its value
const SLIDER_W: f64 = 180.0;
const VALUE_W: f64 = 70.0;

/// What is drawn besides the window's own state.
pub struct Facts<'a> {
    pub procs: &'a [Proc],
    pub system: &'a SystemReader,
    pub lines: &'a Lines,
    /// free and total bytes of each named drive
    pub spaces: &'a [Option<(u64, u64)>],
    /// bytes of memory of each service in the list
    pub service_mem: &'a [Option<u64>],
    /// when the selected app started, in words
    pub started: Option<&'a str>,
    /// the chosen process's details
    pub details: Option<&'a Details>,
    /// the passwd file's text, for the Details table's users; empty while the table is hidden
    pub passwd: &'a str,
}

#[derive(Default)]
pub struct Hits {
    rects: Vec<(f64, f64, f64, f64, Hit)>,
    /// how many rows of the tab's list fit
    pub page: usize,
}

impl Hits {
    fn add(&mut self, x: f64, y: f64, w: f64, h: f64, hit: Hit) {
        self.rects.push((x, y, w, h, hit));
    }

    /// The control at a point: the one drawn last where two overlap.
    pub fn at(&self, px: f64, py: f64) -> Option<Hit> {
        self.rects
            .iter()
            .rev()
            .find(|(x, y, w, h, _)| px >= *x && px < x + w && py >= *y && py < y + h)
            .map(|r| r.4)
    }

    /// The underlying control at a point, skipping any open context menu overlay.
    pub fn at_ignoring_menu(&self, px: f64, py: f64) -> Option<Hit> {
        self.rects
            .iter()
            .rev()
            .find(|(x, y, w, h, h_kind)| {
                px >= *x
                    && px < x + w
                    && py >= *y
                    && py < y + h
                    && !matches!(
                        h_kind,
                        Hit::MenuBackdrop | Hit::MenuBg | Hit::MenuItem(_, _)
                    )
            })
            .map(|r| r.4)
    }

    /// How far along the control at a point the point is, 0 to 1: where a slider was clicked.
    pub fn along(&self, px: f64, py: f64) -> f64 {
        self.rects
            .iter()
            .rev()
            .find(|(x, y, w, h, _)| px >= *x && px < x + w && py >= *y && py < y + h)
            .map_or(0.0, |(x, _, w, _, _)| ((px - x) / w).clamp(0.0, 1.0))
    }

    /// The bounding box of the first control matching `hit`.
    pub fn rect_of(&self, hit: Hit) -> Option<(f64, f64, f64, f64)> {
        self.rects
            .iter()
            .find(|r| r.4 == hit)
            .map(|&(x, y, w, h, _)| (x, y, w, h))
    }

    /// Just under a control's left end: where the Menu key opens its menu.
    pub fn under(&self, hit: Hit) -> Option<(f64, f64)> {
        self.rects
            .iter()
            .find(|r| r.4 == hit)
            .map(|(x, y, _, h, _)| (x + 24.0, y + h))
    }

    #[cfg(test)]
    pub fn center_of(&self, hit: Hit) -> Option<(f64, f64)> {
        self.rects
            .iter()
            .find(|r| r.4 == hit)
            .map(|(x, y, w, h, _)| (x + w / 2.0, y + h / 2.0))
    }
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

struct Word<'a> {
    text: &'a str,
    color: Rgba,
    bold: bool,
}

fn quiet(text: &str, color: Rgba) -> Word<'_> {
    Word {
        text,
        color,
        bold: false,
    }
}

fn strong(text: &str, color: Rgba) -> Word<'_> {
    Word {
        text,
        color,
        bold: true,
    }
}

struct Paint<'a> {
    cr: &'a Context,
    look: &'a Look,
    hover: Option<(f64, f64)>,
    hits: Hits,
}

/// A size in bytes as "6.1 GB", "300 MB" or "12 kB".
pub fn bytes(n: u64) -> String {
    const K: f64 = 1024.0;
    let v = n as f64;
    if v >= K * K * K * 1000.0 {
        format!("{:.1} TB", v / (K * K * K * K))
    } else if v >= K * K * K {
        format!("{:.1} GB", v / (K * K * K))
    } else if v >= K * K {
        format!("{:.0} MB", v / (K * K))
    } else {
        format!("{:.0} kB", v / K)
    }
}

fn percent(v: Option<f32>) -> String {
    v.map_or_else(|| "—".to_string(), |v| format!("{v:.1}%"))
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Paint<'_> {
    fn text(&self, x: f64, y: f64, max: f64, size: f64, color: Rgba, s: &str) -> f64 {
        let t = Text {
            size,
            bold: false,
            color,
            text: s,
        };
        draw::text_max(self.cr, x, y, max, &t)
    }

    fn bold(&self, x: f64, y: f64, max: f64, size: f64, color: Rgba, s: &str) -> f64 {
        let t = Text {
            size,
            bold: true,
            color,
            text: s,
        };
        draw::text_max(self.cr, x, y, max, &t)
    }

    fn right(&self, x: f64, y: f64, size: f64, color: Rgba, s: &str) -> f64 {
        let t = Text {
            size,
            bold: false,
            color,
            text: s,
        };
        draw::text_right(self.cr, x, y, &t)
    }

    fn hovered(&self, x: f64, y: f64, w: f64, h: f64) -> bool {
        self.hover
            .is_some_and(|(px, py)| px >= x && px < x + w && py >= y && py < y + h)
    }

    fn card(&self, x: f64, y: f64, w: f64, h: f64) {
        let l = self.look;
        draw::fill_round_rect(self.cr, x, y, w, h, l.corners, l.box_fill());
        draw::stroke_round_rect(self.cr, x, y, w, h, l.corners, l.edge);
    }

    /// A card's 15 px title with its one quiet hint on the right.
    fn title(&self, x: f64, y: f64, w: f64, title: &str, hint: &str) {
        let used = self.bold(
            x + INSET_X,
            y + INSET_Y,
            w * 0.6,
            SIZE_TITLE,
            self.look.text,
            title,
        );
        let max = w - 2.0 * INSET_X - used - 12.0;
        let t = Text {
            size: SIZE_SMALL,
            bold: false,
            color: self.look.muted,
            text: hint,
        };
        let hint_w = draw::measure(self.cr, &t).0.min(max);
        self.text(
            x + w - INSET_X - hint_w,
            y + INSET_Y + 3.0,
            max,
            SIZE_SMALL,
            self.look.muted,
            hint,
        );
    }

    /// A word that does something, its left edge at `x`, or its right edge for [`Side::Right`].
    fn button(&mut self, x: f64, y: f64, side: Side, word: Word, hit: Hit) -> f64 {
        let t = Text {
            size: SIZE_BODY,
            bold: word.bold,
            color: word.color,
            text: word.text,
        };
        let w = draw::measure(self.cr, &t).0;
        let left = match side {
            Side::Left => x,
            Side::Right => x - w,
        };
        let (bx, by, bw, bh) = (left - 6.0, y - 5.0, w + 12.0, 28.0);
        if self.hovered(bx, by, bw, bh) {
            draw::fill_round_rect(
                self.cr,
                bx,
                by,
                bw,
                bh,
                self.look.small_radius,
                self.look.hover_fill(),
            );
        }
        draw::text(self.cr, left, y, &t);
        self.hits.add(bx, by, bw, bh, hit);
        w
    }

    /// Like [`Self::button`], left-aligned and ellipsized to fit within `max_w`.
    fn button_max(&mut self, x: f64, y: f64, max_w: f64, word: Word, hit: Hit) -> f64 {
        let t = Text {
            size: SIZE_BODY,
            bold: word.bold,
            color: word.color,
            text: word.text,
        };
        let natural = draw::measure(self.cr, &t).0;
        let w = natural.min(max_w.max(0.0));
        let (bx, by, bw, bh) = (x - 6.0, y - 5.0, w + 12.0, 28.0);
        if self.hovered(bx, by, bw, bh) {
            draw::fill_round_rect(
                self.cr,
                bx,
                by,
                bw,
                bh,
                self.look.small_radius,
                self.look.hover_fill(),
            );
        }
        draw::text_max(self.cr, x, y, w, &t);
        self.hits.add(bx, by, bw, bh, hit);
        w
    }

    /// Draws an actively edited text field clipped inside `rect`, scrolling the text leftward so
    /// the trailing caret always stays visible when the string exceeds `max_w`.
    fn text_input_tail(
        &self,
        rect: (f64, f64, f64, f64),
        text_y: f64,
        size: f64,
        color: Rgba,
        s: &str,
    ) -> f64 {
        let (x, clip_y, max_w, clip_h) = rect;
        let t = Text {
            size,
            bold: false,
            color,
            text: s,
        };
        let full_w = draw::measure(self.cr, &t).0;
        let _ = self.cr.save();
        self.cr.rectangle(x, clip_y, max_w.max(0.0), clip_h);
        self.cr.clip();
        let draw_x = if full_w > max_w {
            x - (full_w - max_w)
        } else {
            x
        };
        draw::text(self.cr, draw_x, text_y, &t);
        let _ = self.cr.restore();
        full_w.min(max_w)
    }

    /// A bordered pill action button (`primary` fills with chosen_fill; otherwise subtle edge).
    fn pill_button(
        &mut self,
        x: f64,
        y: f64,
        side: Side,
        word: Word,
        hit: Hit,
        primary: bool,
    ) -> f64 {
        let t = Text {
            size: SIZE_BODY,
            bold: word.bold,
            color: word.color,
            text: word.text,
        };
        let w = draw::measure(self.cr, &t).0;
        let left = match side {
            Side::Left => x,
            Side::Right => x - w,
        };
        let (bx, by, bw, bh) = (left - 10.0, y - 5.0, w + 20.0, 28.0);
        let hovered = self.hovered(bx, by, bw, bh);
        let fill = if hovered {
            self.look.hover_fill()
        } else if primary {
            self.look.chosen_fill()
        } else {
            self.look.box_fill()
        };
        draw::fill_round_rect(self.cr, bx, by, bw, bh, self.look.small_radius, fill);
        let edge = if primary {
            let a = self.look.accent;
            Rgba(a.0, a.1, a.2, 0.45)
        } else {
            self.look.edge
        };
        draw::stroke_round_rect(self.cr, bx, by, bw, bh, self.look.small_radius, edge);
        draw::text(self.cr, left, y, &t);
        self.hits.add(bx, by, bw, bh, hit);
        w + 20.0
    }

    /// Small downward sort indicator drawn in Cairo (no unicode glyph reliance).
    fn sort_chevron(&self, x: f64, y: f64, color: Rgba) {
        self.cr.new_path();
        self.cr.move_to(x, y);
        self.cr.line_to(x + 6.0, y);
        self.cr.line_to(x + 3.0, y + 4.0);
        self.cr.close_path();
        draw::set(self.cr, color);
        let _ = self.cr.fill();
    }

    /// The last minute of a line, newest at the right, `top` at the card's top.
    fn chart(&self, x: f64, y: f64, w: f64, h: f64, series: &Series, top: f32) {
        let tr = self.look.track;
        let well = Rgba(tr.0, tr.1, tr.2, (tr.3 * 0.35).min(0.25));
        draw::fill_round_rect(self.cr, x, y, w, h, self.look.small_radius, well);
        let mid_line = Rgba(tr.0, tr.1, tr.2, (tr.3 * 0.65).min(0.45));
        draw::hline(self.cr, x + 2.0, y + h * 0.5, (w - 4.0).max(0.0), mid_line);
        draw::hline(self.cr, x, y + h, w, tr);

        let n = series.values().count();
        let step = w / (LINE - 1) as f64;
        let mut segments: Vec<Vec<(f64, f64)>> = Vec::new();
        let mut cur: Vec<(f64, f64)> = Vec::new();
        for (i, v) in series.values().enumerate() {
            let Some(v) = v else {
                if !cur.is_empty() {
                    segments.push(std::mem::take(&mut cur));
                }
                continue;
            };
            let px = x + w - (n - 1 - i) as f64 * step;
            let py = y + h - 2.0 - f64::from(v / top.max(f32::EPSILON)).clamp(0.0, 1.0) * (h - 4.0);
            cur.push((px, py));
        }
        if !cur.is_empty() {
            segments.push(cur);
        }

        let acc = self.look.accent;
        let grad = cairo::LinearGradient::new(x, y, x, y + h);
        grad.add_color_stop_rgba(0.0, acc.0, acc.1, acc.2, 0.24);
        grad.add_color_stop_rgba(1.0, acc.0, acc.1, acc.2, 0.02);

        for seg in &segments {
            if seg.len() >= 2 {
                self.cr.new_path();
                self.cr.move_to(seg[0].0, y + h);
                for &(px, py) in seg {
                    self.cr.line_to(px, py);
                }
                self.cr.line_to(seg[seg.len() - 1].0, y + h);
                self.cr.close_path();
                let _ = self.cr.set_source(&grad);
                let _ = self.cr.fill();
            }
            self.cr.new_path();
            for (idx, &(px, py)) in seg.iter().enumerate() {
                if idx == 0 {
                    self.cr.move_to(px, py);
                } else {
                    self.cr.line_to(px, py);
                }
            }
            draw::set(self.cr, acc);
            self.cr.set_line_width(2.0);
            self.cr.set_line_join(cairo::LineJoin::Round);
            self.cr.set_line_cap(cairo::LineCap::Round);
            let _ = self.cr.stroke();
        }
        if let Some(&(lx, ly)) = segments.last().and_then(|s| s.last()) {
            self.cr.new_path();
            self.cr.arc(lx, ly, 3.0, 0.0, std::f64::consts::TAU);
            draw::set(self.cr, acc);
            let _ = self.cr.fill();
        }
    }
}

fn tab_hint(state: &State, facts: &Facts, tab: Page) -> (String, bool) {
    match tab {
        Page::Processes => (facts.procs.len().to_string(), false),
        Page::Performance => (
            facts
                .system
                .now
                .cpu
                .map_or_else(String::new, |c| format!("{c}%")),
            false,
        ),
        Page::Startup => (
            state
                .startup
                .as_ref()
                .and_then(|s| s.login)
                .map_or_else(String::new, |s| format!("{s:.1} s")),
            false,
        ),
        Page::Services => {
            let failed = state
                .services
                .as_ref()
                .map_or(0, |v| v.iter().filter(|s| s.failed()).count());
            if failed > 0 {
                (format!("{failed} failed"), true)
            } else {
                (String::new(), false)
            }
        }
        _ => (String::new(), false),
    }
}

/// All that a one-second read can change on a list tab: the left column's hints, how long
/// History has counted, and each service's memory as written and as a bar. While it stays the
/// same the window is not drawn again. None on the tabs whose figures move with every read.
pub fn read_view(state: &State, facts: &Facts, now: u64) -> Option<String> {
    if matches!(state.tab, Page::Processes | Page::Performance) || !state.search.is_empty() {
        return None;
    }
    let hints = TABS.map(|t| tab_hint(state, facts, t));
    let counted = (state.tab == Page::History).then(|| history_hint(state.history.as_ref(), now));
    let largest = facts
        .service_mem
        .iter()
        .flatten()
        .copied()
        .max()
        .unwrap_or(0);
    let memory: Vec<_> = facts
        .service_mem
        .iter()
        .map(|m| {
            m.map(|m| {
                let part = m as f64 / largest.max(1) as f64;
                (bytes(m), (part * MEASURE_BAR_W).round() as u32)
            })
        })
        .collect();
    Some(format!("{hints:?}{counted:?}{memory:?}"))
}

/// The search box, then the Tasks and the Settings pages under their headings.
fn nav(p: &mut Paint, state: &State, facts: &Facts, height: f64) {
    let look = p.look;
    let (sy, sh) = (PAD, 30.0);
    let edge = if state.search.is_empty() {
        look.edge
    } else {
        look.accent
    };
    draw::fill_round_rect(p.cr, PAD, sy, NAV_W, sh, look.corners, look.box_fill());
    draw::stroke_round_rect(p.cr, PAD, sy, NAV_W, sh, look.corners, edge);
    draw::search_icon(p.cr, PAD + 17.0, sy + 14.0, 4.5, look.muted);
    if state.search.is_empty() {
        p.text(
            PAD + 34.0,
            sy + 6.0,
            NAV_W - 44.0,
            SIZE_BODY,
            look.muted,
            "Search",
        );
    } else {
        p.text_input_tail(
            (PAD + 34.0, sy, NAV_W - 44.0, sh),
            sy + 6.0,
            SIZE_BODY,
            look.text,
            &state.search,
        );
    }
    p.hits.add(PAD, sy, NAV_W, sh, Hit::Search);
    let mut y = sy + sh + 10.0;
    let pages = state.mode_pages();
    let avail = (height - PAD - y).max(0.0);
    let row_h = (avail / pages.len().max(1) as f64).clamp(28.0, LINE_H + 2.0);
    let text_dy = ((row_h - 17.0) * 0.5).max(4.0);
    for tab in pages {
        let on = state.tab == tab && state.search.is_empty();
        if on || p.hovered(PAD, y, NAV_W, row_h) {
            let fill = if on {
                look.chosen_fill()
            } else {
                look.hover_fill()
            };
            draw::fill_round_rect(p.cr, PAD, y, NAV_W, row_h, look.small_radius, fill);
        }
        if on {
            draw::fill_round_rect(p.cr, PAD, y + 6.0, 3.0, row_h - 12.0, 1.5, look.accent);
        }
        let color = if on { look.accent_text } else { look.text };
        let (hint, alert) = tab_hint(state, facts, tab);
        let hint_color = if alert { look.alert } else { look.muted };
        let hint_w = if hint.is_empty() {
            0.0
        } else {
            p.right(
                PAD + NAV_W - 12.0,
                y + text_dy + 1.0,
                SIZE_SMALL,
                hint_color,
                &hint,
            ) + 8.0
        };
        let tx = PAD + 14.0;
        let tw = (NAV_W - 26.0 - hint_w).max(40.0);
        p.text(tx, y + text_dy, tw, SIZE_BODY, color, tab.title());
        p.hits.add(PAD, y, NAV_W, row_h, Hit::Tab(tab));
        y += row_h;
    }
}

/// The line under a group's name.
fn group_note(g: &Group, procs: &[Proc]) -> String {
    if g.procs.iter().all(|&i| procs[i].state == 'T') {
        "Stopped".to_string()
    } else {
        count(g.procs.len(), "process", "processes")
    }
}

fn process_list(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64, h: f64) {
    let look = p.look;
    let y = PAD;
    p.card(x, y, w, h);
    let used = p.bold(
        x + INSET_X,
        y + INSET_Y,
        200.0,
        SIZE_TITLE,
        look.text,
        "Processes",
    );
    let sorted = if state.table_on {
        let t = state.table_sort.title();
        // "PID" and "CPU" stay as they are written
        let t = if t.chars().all(|c| c.is_ascii_uppercase()) {
            t.to_string()
        } else {
            t.to_lowercase()
        };
        format!("sorted by {t}")
    } else {
        match state.sort {
            Column::Name => "sorted by name",
            Column::Cpu => "sorted by CPU",
            Column::Memory => "sorted by memory",
            Column::Gpu => "sorted by GPU",
        }
        .to_string()
    };
    p.text(
        x + INSET_X + used + 12.0,
        y + INSET_Y + 3.0,
        160.0,
        SIZE_SMALL,
        look.muted,
        &sorted,
    );
    let right = x + w - INSET_X;
    let on = if state.table_on {
        look.accent_text
    } else {
        look.muted
    };
    let used = p.button(
        right,
        y + INSET_Y + 2.0,
        Side::Right,
        quiet("Details", on),
        Hit::Table,
    );
    if state.table_on {
        let choosing = if state.choosing_columns {
            look.accent_text
        } else {
            look.muted
        };
        p.button(
            right - used - 24.0,
            y + INSET_Y + 2.0,
            Side::Right,
            quiet("Columns", choosing),
            Hit::Columns,
        );
        process_table(p, state, facts, x, w, h);
        return;
    }

    let has_gpu = facts.system.now.gpu.is_some();
    let narrow = w < 560.0;
    let (cw, gap) = if narrow { (84.0, 14.0) } else { (110.0, 20.0) };
    let gpu_w = if has_gpu { 60.0 } else { 0.0 };
    let gpu_x = right - gpu_w;
    let mem_x = gpu_x - if has_gpu { gap } else { 0.0 } - cw;
    let cpu_x = mem_x - gap - cw;
    let name_x = x + INSET_X;
    let head_y = y + 54.0;
    let mut headers = vec![
        (Column::Name, name_x, 80.0, "Name"),
        (Column::Cpu, cpu_x, cw, "CPU"),
        (Column::Memory, mem_x, cw, "Memory"),
    ];
    if has_gpu {
        headers.push((Column::Gpu, gpu_x, gpu_w, "GPU"));
    }
    for (column, hx, hw, word) in headers {
        let active = state.sort == column;
        let color = if active {
            look.accent_text
        } else if p.hovered(hx, head_y - 4.0, hw, 22.0) {
            look.text
        } else {
            look.muted
        };
        let used_w = if active {
            p.bold(hx, head_y, hw - 10.0, SIZE_SMALL, color, word)
        } else {
            p.text(hx, head_y, hw, SIZE_SMALL, color, word)
        };
        if active {
            p.sort_chevron(hx + used_w + 5.0, head_y + 5.0, look.accent);
        }
        p.hits.add(hx, head_y - 4.0, hw, 22.0, Hit::Sort(column));
    }
    draw::hline(
        p.cr,
        x + INSET_X,
        head_y + 18.0,
        w - 2.0 * INSET_X,
        look.edge,
    );

    let top = head_y + 22.0;
    p.hits.page = (((y + h - 8.0 - top) / ROW_H).floor().max(1.0)) as usize;
    if state.rows.is_empty() {
        let none = "No processes could be read";
        p.text(name_x, top + 12.0, w, SIZE_BODY, look.muted, none);
    }
    let total_mem = facts.system.now.mem.2.saturating_mul(1024);
    for (n, (r, row)) in state
        .rows
        .iter()
        .enumerate()
        .skip(state.scroll)
        .take(p.hits.page)
        .enumerate()
    {
        let ry = top + n as f64 * ROW_H;
        let i = match row {
            Row::Head(kind) => {
                let word = match kind {
                    Kind::App => "Apps",
                    Kind::Background => "Background",
                };
                let used_w = p.bold(name_x, ry + 18.0, w, SIZE_SMALL, look.muted, word);
                let line_x = name_x + used_w + 10.0;
                if right > line_x + 12.0 {
                    draw::hline(p.cr, line_x, ry + 25.0, right - line_x, look.edge);
                }
                continue;
            }
            Row::Group(i) => *i,
            Row::Proc(i) => {
                let pr = &facts.procs[*i];
                let on = state.chosen == Some((pr.pid, pr.start));
                // set in under its app
                let (bx, bw) = (x + 28.0, w - 36.0);
                row_light(p, bx, ry, bw, ROW_H - 2.0, on);
                p.hits.add(bx, ry, bw, ROW_H, Hit::Row(r));
                let px = name_x + 20.0;
                let name_w = cpu_x - px - gap;
                let color = if on { look.accent_text } else { look.text };
                p.text(px, ry + 4.0, name_w, SIZE_BODY, color, &pr.name);
                let pid = format!("PID {}", pr.pid);
                p.text(px, ry + 22.0, name_w, SIZE_NOTE, look.muted, &pid);
                p.text(cpu_x, ry + 12.0, cw, SIZE_BODY, look.text, &percent(pr.cpu));
                p.text(mem_x, ry + 12.0, cw, SIZE_BODY, look.text, &bytes(pr.mem));
                if has_gpu {
                    let (s, c) = match pr.gpu.filter(|v| *v >= 0.5) {
                        Some(v) => (format!("{v:.0}%"), look.text),
                        None => ("—".to_string(), look.muted),
                    };
                    p.text(gpu_x, ry + 12.0, gpu_w, SIZE_BODY, c, &s);
                }
                continue;
            }
        };
        let g = &state.groups[i];
        let on = state.selected.as_ref() == Some(&g.key);
        let (bx, bw) = (x + 8.0, w - 16.0);
        if on || p.hovered(bx, ry, bw, ROW_H - 2.0) {
            let fill = if on {
                look.chosen_fill()
            } else {
                look.hover_fill()
            };
            draw::fill_round_rect(p.cr, bx, ry, bw, ROW_H - 2.0, look.corners, fill);
        }
        p.hits.add(bx, ry, bw, ROW_H, Hit::Row(r));
        let name_color = if on { look.accent_text } else { look.text };
        let lower_name = g.name.to_ascii_lowercase();
        let proc_name = g
            .procs
            .first()
            .and_then(|&pi| facts.procs.get(pi))
            .map(|pr| pr.name.to_ascii_lowercase());
        let drew_icon = if g.kind == Kind::App {
            let mut cands: Vec<&str> = Vec::with_capacity(4);
            cands.push(lower_name.as_str());
            if let Some(ref pn) = proc_name {
                cands.push(pn.as_str());
            }
            cands.push("application-x-executable");
            infynitae_ui::icons::draw_themed_icon(
                p.cr,
                &cands,
                name_x,
                ry + (ROW_H - 20.0) * 0.5,
                20.0,
                2.0,
                1.0,
            )
        } else {
            let bg_cands: &[&str] = if lower_name == "kernel" {
                &["computer", "cpu", "system-run"]
            } else {
                &[
                    "utilities-terminal",
                    "system-run",
                    "application-x-executable",
                ]
            };
            infynitae_ui::icons::draw_themed_icon(
                p.cr,
                bg_cands,
                name_x,
                ry + (ROW_H - 18.0) * 0.5,
                18.0,
                2.0,
                0.78,
            )
        };
        let tx = if drew_icon { name_x + 28.0 } else { name_x };
        let name_w = (cpu_x - tx - gap).max(20.0);
        p.text(tx, ry + 4.0, name_w, SIZE_BODY, name_color, &g.name);
        p.text(
            tx,
            ry + 22.0,
            name_w,
            SIZE_NOTE,
            look.muted,
            &group_note(g, facts.procs),
        );
        let fill = if on { look.accent } else { look.muted };
        p.text(cpu_x, ry + 8.0, cw, SIZE_BODY, look.text, &percent(g.cpu));
        draw::bar(
            p.cr,
            look,
            cpu_x,
            ry + 29.0,
            cw,
            f64::from(g.cpu.unwrap_or(0.0)) / 100.0,
            fill,
        );
        p.text(mem_x, ry + 8.0, cw, SIZE_BODY, look.text, &bytes(g.mem));
        if total_mem > 0 {
            draw::bar(
                p.cr,
                look,
                mem_x,
                ry + 29.0,
                cw,
                g.mem as f64 / total_mem as f64,
                fill,
            );
        }
        if has_gpu {
            let used = g.gpu.filter(|v| *v >= 0.5);
            let (s, c) = match used {
                Some(v) => (format!("{v:.0}%"), look.text),
                None => ("—".to_string(), look.muted),
            };
            p.text(gpu_x, ry + 12.0, gpu_w, SIZE_BODY, c, &s);
        }
    }
    if state.rows.len() > p.hits.page && p.hits.page > 0 {
        let view_h = p.hits.page as f64 * ROW_H;
        let max_scroll = (state.rows.len() - p.hits.page) as f64 * ROW_H;
        let _ = infynitae_ui::controls::draw_scrollbar(
            p.cr,
            x + w,
            top,
            view_h,
            state.scroll as f64 * ROW_H,
            max_scroll,
            view_h,
            look.muted,
            false,
        );
    }
}

fn detail_width(d: Detail) -> f64 {
    match d {
        Detail::Name => 0.0,
        Detail::Pid | Detail::Parent | Detail::Cpu => 64.0,
        Detail::Gpu => 56.0,
        Detail::Memory => 84.0,
        Detail::User | Detail::Vram => 96.0,
        Detail::State => 120.0,
    }
}

fn detail_value(d: Detail, pr: &Proc, passwd: &str) -> String {
    match d {
        Detail::Name => pr.name.to_string(),
        Detail::Pid => pr.pid.to_string(),
        Detail::Parent => pr.ppid.to_string(),
        Detail::User => user_name(passwd, pr.uid).unwrap_or_else(|| pr.uid.to_string()),
        Detail::State => state_words(pr.state).to_string(),
        Detail::Cpu => percent(pr.cpu),
        Detail::Memory => bytes(pr.mem),
        Detail::Gpu => percent(pr.gpu),
        Detail::Vram => pr.vram.map_or_else(|| "—".to_string(), bytes),
    }
}

/// The Details table under the Processes title: every process on its own row, with the
/// columns chosen, and the chooser's words above them while it is open.
fn process_table(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64, h: f64) {
    let look = p.look;
    let y = PAD;
    let name_x = x + INSET_X;
    let right = x + w - INSET_X;
    let has_gpu = facts.system.now.gpu.is_some();
    let offered = |d: &Detail| has_gpu || !matches!(d, Detail::Gpu | Detail::Vram);
    let mut head_y = y + 54.0;
    if state.choosing_columns {
        let mut cx = name_x;
        for d in Detail::CHOICES.into_iter().filter(offered) {
            let color = if state.columns.contains(&d) {
                look.accent_text
            } else {
                look.muted
            };
            let btn_w = draw::measure(
                p.cr,
                &Text {
                    size: SIZE_BODY,
                    bold: false,
                    color,
                    text: d.title(),
                },
            )
            .0;
            if cx > name_x && cx + btn_w > right {
                cx = name_x;
                head_y += 28.0;
            }
            cx += p.button(
                cx,
                head_y,
                Side::Left,
                quiet(d.title(), color),
                Hit::Column(d),
            ) + 18.0;
        }
        head_y += 34.0;
    }
    const MIN_NAME_W: f64 = 120.0;
    let gap = 14.0;
    let avail = (right - name_x - MIN_NAME_W).max(0.0);
    let mut used = 0.0;
    let mut shown: Vec<Detail> = Vec::new();
    for &d in state.columns.iter().filter(|d| offered(d)) {
        let need = detail_width(d) + gap;
        if used + need <= avail {
            shown.push(d);
            used += need;
        }
    }
    let mut cx = right - used + gap;
    let mut columns = vec![(Detail::Name, name_x, (cx - gap - name_x).max(MIN_NAME_W))];
    for &d in &shown {
        columns.push((d, cx, detail_width(d)));
        cx += detail_width(d) + gap;
    }
    for &(d, hx, hw) in &columns {
        let active = state.table_sort == d;
        let color = if active {
            look.accent_text
        } else if p.hovered(hx, head_y - 4.0, hw, 22.0) {
            look.text
        } else {
            look.muted
        };
        let used_w = if active {
            p.bold(
                hx,
                head_y,
                (hw - 10.0).max(8.0),
                SIZE_SMALL,
                color,
                d.title(),
            )
        } else {
            p.text(hx, head_y, hw, SIZE_SMALL, color, d.title())
        };
        if active {
            p.sort_chevron(hx + used_w + 5.0, head_y + 5.0, look.accent);
        }
        p.hits.add(hx, head_y - 4.0, hw, 22.0, Hit::SortTable(d));
    }
    draw::hline(
        p.cr,
        x + INSET_X,
        head_y + 18.0,
        w - 2.0 * INSET_X,
        look.edge,
    );
    let top = head_y + 22.0;
    p.hits.page = (((y + h - 8.0 - top) / TABLE_ROW_H).floor().max(1.0)) as usize;
    if state.table.is_empty() {
        let none = "No processes could be read";
        p.text(name_x, top + 8.0, w, SIZE_BODY, look.muted, none);
    }
    for (n, (r, &i)) in state
        .table
        .iter()
        .enumerate()
        .skip(state.scroll)
        .take(p.hits.page)
        .enumerate()
    {
        let ry = top + n as f64 * TABLE_ROW_H;
        let pr = &facts.procs[i];
        let on = state.chosen == Some((pr.pid, pr.start));
        let (bx, bw) = (x + 8.0, w - 16.0);
        row_light(p, bx, ry, bw, TABLE_ROW_H - 2.0, on);
        p.hits.add(bx, ry, bw, TABLE_ROW_H, Hit::TableRow(r));
        for &(d, cx, cw) in &columns {
            let color = if on && d == Detail::Name {
                look.accent_text
            } else {
                look.text
            };
            let v = detail_value(d, pr, facts.passwd);
            p.text(cx, ry + 4.0, cw, SIZE_SMALL, color, &v);
        }
    }
    if state.table.len() > p.hits.page && p.hits.page > 0 {
        let view_h = p.hits.page as f64 * TABLE_ROW_H;
        let max_scroll = (state.table.len() - p.hits.page) as f64 * TABLE_ROW_H;
        let _ = infynitae_ui::controls::draw_scrollbar(
            p.cr,
            x + w,
            top,
            view_h,
            state.scroll as f64 * TABLE_ROW_H,
            max_scroll,
            view_h,
            look.muted,
            false,
        );
    }
}

/// An app's processes by name, the one that holds the most first.
pub fn children(g: &Group, procs: &[Proc]) -> Vec<(String, u64)> {
    let mut by_name: Vec<(&str, usize, u64)> = Vec::new();
    for &i in &g.procs {
        let pr = &procs[i];
        match by_name.iter_mut().find(|e| e.0 == &*pr.name) {
            Some(e) => {
                e.1 += 1;
                e.2 += pr.mem;
            }
            None => by_name.push((&pr.name, 1, pr.mem)),
        }
    }
    by_name.sort_by_key(|e| std::cmp::Reverse(e.2));
    by_name
        .into_iter()
        .map(|(name, n, mem)| {
            let label = if n > 1 {
                format!("{name} × {n}")
            } else {
                name.to_string()
            };
            (label, mem)
        })
        .collect()
}

fn aside(p: &mut Paint, state: &State, facts: &Facts, x: f64, h: f64) {
    let look = p.look;
    let y = PAD;
    p.card(x, y, ASIDE_W, h);
    let Some(g) = state.selected_group() else {
        p.text(
            x + INSET_X,
            y + INSET_Y,
            ASIDE_W - 2.0 * INSET_X,
            SIZE_BODY,
            look.muted,
            "No app selected",
        );
        return;
    };
    let (ix, iw) = (x + INSET_X, ASIDE_W - 2.0 * INSET_X);
    let right = ix + iw;
    let stopped = g.procs.iter().all(|&i| facts.procs[i].state == 'T');
    p.title(
        x,
        y,
        ASIDE_W,
        &g.name,
        if stopped { "Stopped" } else { "Running" },
    );
    let bottom = if state.confirm.is_some() {
        y + h - 104.0
    } else {
        y + h - 70.0
    };
    let chosen = facts
        .details
        .filter(|d| state.chosen == Some((d.pid, d.start)));
    let child = chosen.and_then(|d| facts.procs.iter().find(|pr| pr.pid == d.pid));
    if let (Some(d), Some(pr)) = (chosen, child) {
        process_details(p, facts, pr, d, state.uid, (ix, y + 54.0, iw), bottom);
    } else {
        let mut cy = y + 54.0;
        p.text(ix, cy, iw, SIZE_SMALL, look.muted, "CPU, last minute");
        p.right(right, cy, SIZE_SMALL, look.muted, &percent(g.cpu));
        if let Some(line) = state.lines.get(&g.key) {
            // scaled to the app's own busiest second, 10% at least so idle noise stays low
            p.chart(ix, cy + 20.0, iw, 56.0, line, line.max().max(10.0));
        }
        cy += 90.0;
        let mut rows: Vec<(&str, String)> = vec![("Memory", bytes(g.mem))];
        if facts.system.now.gpu.is_some() {
            let mut gpu = percent(g.gpu);
            if let Some(v) = g.vram.filter(|v| *v > 0) {
                gpu = format!("{gpu}, {}", bytes(v));
            }
            rows.push(("GPU", gpu));
        }
        if let Some(d) = g.disk {
            rows.push(("Disk", format!("{}/s", bytes(d))));
        }
        if let Some(s) = facts.started {
            rows.push(("Started", s.to_string()));
        }
        for (k, v) in rows {
            p.text(ix, cy, iw, SIZE_BODY, look.muted, k);
            p.right(right, cy, SIZE_BODY, look.text, &v);
            cy += 24.0;
        }
        cy += 8.0;
        draw::hline(p.cr, ix, cy, iw, look.edge);
        cy += 10.0;
        p.bold(ix, cy, iw, SIZE_SMALL, look.muted, "Processes");
        p.right(right, cy, SIZE_SMALL, look.muted, "Enter lists them");
        cy += 22.0;
        let kids = children(g, facts.procs);
        let fit = ((bottom - cy) / 19.0).floor().max(0.0) as usize;
        let shown = if kids.len() > fit {
            fit.saturating_sub(1)
        } else {
            kids.len()
        };
        for (name, mem) in kids.iter().take(shown) {
            p.text(ix, cy, iw - 70.0, SIZE_SMALL, look.text, name);
            p.right(right, cy, SIZE_SMALL, look.muted, &bytes(*mem));
            cy += 19.0;
        }
        if shown < kids.len() && fit > 0 {
            let more = format!("{} more", kids.len() - shown);
            p.text(ix, cy, iw, SIZE_SMALL, look.muted, &more);
        }
    }

    let by = y + h - 56.0;
    let divider_y = if state.confirm.is_some() {
        by - 40.0
    } else {
        by - 14.0
    };
    draw::hline(p.cr, ix, divider_y, iw, look.edge);
    if state.confirm.is_some() {
        let ask = format!("Kill {}? Unsaved work is lost.", g.name);
        p.text(ix, by - 32.0, iw, SIZE_SMALL, look.alert, &ask);
        let cancel = quiet("Cancel", look.muted);
        p.pill_button(ix + 10.0, by + 4.0, Side::Left, cancel, Hit::Cancel, false);
        let kill = strong("Kill", look.alert);
        p.pill_button(
            right - 10.0,
            by + 4.0,
            Side::Right,
            kill,
            Hit::ConfirmKill,
            true,
        );
        return;
    }
    if g.own {
        let folder = quiet("Folder", look.text);
        let w = p.pill_button(ix + 10.0, by, Side::Left, folder, Hit::OpenFolder, false);
        if State::may_end(g) {
            let kill = quiet("Kill", look.alert);
            p.pill_button(ix + w + 18.0, by, Side::Left, kill, Hit::Kill, false);
            let end = strong("End task", look.accent_text);
            p.pill_button(right - 10.0, by, Side::Right, end, Hit::End, true);
        }
    }
    let note = if State::may_end(g) {
        "Delete ends, Shift+Delete kills"
    } else if g.session {
        "The session itself: not ended from here"
    } else {
        "Belongs to the system or another user"
    };
    p.text(ix, by + 28.0, iw, SIZE_NOTE, look.muted, note);
}

/// A process state letter of `/proc/<pid>/stat` in words.
fn state_words(state: char) -> &'static str {
    match state {
        'R' => "Running",
        'S' => "Sleeping",
        'D' => "Waiting for the disk",
        'T' | 't' => "Stopped",
        'Z' => "Ended, not yet collected",
        'I' => "Idle",
        _ => "Other",
    }
}

/// The chosen process's lines in the right card, from `top` down to `bottom`: a line that does
/// not fit is left out.
fn process_details(
    p: &mut Paint,
    facts: &Facts,
    pr: &Proc,
    d: &Details,
    uid: u32,
    (ix, top, iw): (f64, f64, f64),
    bottom: f64,
) {
    let look = p.look;
    let right = ix + iw;
    let parent = facts.procs.iter().find(|q| q.pid == pr.ppid);
    let mut pairs: Vec<(&str, String)> = vec![
        ("PID", pr.pid.to_string()),
        (
            "Parent",
            parent.map_or(pr.ppid.to_string(), |q| format!("{} ({})", q.name, q.pid)),
        ),
        ("User", d.user.clone().unwrap_or_else(|| pr.uid.to_string())),
        ("State", state_words(pr.state).to_string()),
    ];
    if let Some(s) = facts.started {
        pairs.push(("Started", s.to_string()));
    }
    if let Some(n) = d.threads {
        pairs.push(("Threads", n.to_string()));
    }
    if let Some(n) = d.nice {
        let words = match n {
            0 => "Normal".to_string(),
            n if n > 0 => format!("Lower ({n})"),
            n => format!("Higher ({n})"),
        };
        pairs.push(("Priority", words));
    }
    pairs.push(("CPU", percent(pr.cpu)));
    if let Some((own, files, shared)) = d.memory {
        pairs.push(("Own memory", bytes(own)));
        pairs.push(("Mapped files", bytes(files)));
        pairs.push(("Shared memory", bytes(shared)));
    }
    if let Some(swap) = d.swap {
        pairs.push(("Swap", bytes(swap)));
    }
    if facts.system.now.gpu.is_some() {
        let mut gpu = percent(pr.gpu);
        if let Some(v) = pr.vram.filter(|v| *v > 0) {
            gpu = format!("{gpu}, {}", bytes(v));
        }
        pairs.push(("GPU", gpu));
    }
    if let Some(rate) = pr.disk {
        pairs.push(("Disk", format!("{}/s", bytes(rate))));
    }
    if let Some((read, written)) = pr.io {
        pairs.push(("Disk read", bytes(read)));
        pairs.push(("Disk written", bytes(written)));
    }
    if let Some((files, sockets)) = d.files {
        pairs.push(("Open files", files.to_string()));
        // network and local (unix) sockets alike: /proc/<pid>/fd does not tell them apart
        pairs.push(("Sockets", sockets.to_string()));
    }
    let long: Vec<(&str, &str)> = [
        ("Program", d.exe.as_deref()),
        ("Folder", d.cwd.as_deref()),
        ("Unit", d.unit.as_deref()),
        ("Flatpak", d.flatpak.as_deref()),
    ]
    .into_iter()
    .filter_map(|(k, v)| Some((k, v?)))
    .collect();

    let mut cy = top;
    let title = format!("Process {}", pr.name);
    p.text(ix, cy, iw, SIZE_SMALL, look.muted, &title);
    cy += 22.0;
    for (k, v) in pairs {
        if cy + 19.0 > bottom {
            return;
        }
        let link = k == "Parent" && parent.is_some();
        let color = if link { look.accent_text } else { look.text };
        p.text(ix, cy, iw, SIZE_SMALL, look.muted, k);
        p.right(right, cy, SIZE_SMALL, color, &v);
        if link {
            p.hits.add(ix, cy - 2.0, iw, 19.0, Hit::Parent);
        }
        cy += 19.0;
    }
    if let Some(n) = d.nice.filter(|&n| pr.uid == uid && lower(n).is_some()) {
        if cy + 34.0 > bottom {
            return;
        }
        cy += 8.0;
        p.button(
            ix,
            cy,
            Side::Left,
            quiet("Lower priority", look.muted),
            Hit::Lower(n),
        );
        cy += 26.0;
    }
    for (k, v) in long {
        if cy + 38.0 > bottom {
            return;
        }
        let link = k == "Unit" && v.ends_with(".service");
        let color = if link { look.accent_text } else { look.text };
        p.text(ix, cy, iw, SIZE_SMALL, look.muted, k);
        p.text(ix, cy + 17.0, iw, SIZE_SMALL, color, v);
        if link {
            p.hits.add(ix, cy + 15.0, iw, 19.0, Hit::Unit);
        }
        cy += 40.0;
    }
    // last, so the whole line can wrap into the room left
    if d.command.is_empty() || cy + 38.0 > bottom {
        return;
    }
    p.text(ix, cy, iw, SIZE_SMALL, look.muted, "Command line");
    p.button(
        right,
        cy,
        Side::Right,
        quiet("Copy", look.muted),
        Hit::CopyCommand,
    );
    draw::text_wrapped_clipped(
        p.cr,
        (ix, cy + 24.0, iw, bottom - cy - 24.0),
        SIZE_SMALL,
        look.text,
        &d.command,
    );
}

struct Stat {
    name: String,
    value: String,
    /// the bar's fill, 0 to 1; none for a value with nothing to compare it with
    part: Option<f64>,
}

fn stat(name: impl Into<String>, value: String, part: Option<f64>) -> Stat {
    Stat {
        name: name.into(),
        value,
        part,
    }
}

struct Device<'a> {
    name: &'static str,
    hint: String,
    series: &'a Series,
    top: f32,
    stats: Vec<Stat>,
    foot: String,
}

fn busiest(state: &State, of: impl Fn(&Group) -> f64) -> Option<&Group> {
    state
        .groups
        .iter()
        .filter(|g| of(g) > 0.0)
        .max_by(|a, b| of(a).total_cmp(&of(b)))
}

fn devices<'a>(state: &State, f: &Facts<'a>) -> Vec<Device<'a>> {
    let sys = f.system;
    let now = &sys.now;
    let mut out = Vec::new();

    let mut stats = Vec::new();
    if let Some(c) = now.cpu {
        stats.push(stat("Use", format!("{c}%"), Some(f64::from(c) / 100.0)));
    }
    if let Some((khz, max)) = now.cpu_khz {
        stats.push(stat(
            "Speed",
            format!("{:.1} GHz", khz as f64 / 1e6),
            (max > 0).then(|| khz as f64 / max as f64),
        ));
    }
    if let Some(t) = now.cpu_temp {
        stats.push(stat("Temp", format!("{t} °C"), Some(f64::from(t) / 100.0)));
    }
    let threads = count(sys.threads, "thread", "threads");
    out.push(Device {
        name: "CPU",
        hint: sys
            .cpu_name
            .as_ref()
            .map_or(threads.clone(), |n| format!("{n}, {threads}")),
        series: &f.lines.cpu,
        top: 100.0,
        stats,
        foot: busiest(state, |g| f64::from(g.cpu.unwrap_or(0.0))).map_or_else(String::new, |g| {
            format!("Busiest: {}, {}", g.name, percent(g.cpu))
        }),
    });

    let (used, cache, total) = now.mem;
    if total > 0 {
        let of = |kb: u64| Some(kb as f64 / total as f64);
        let mut stats = vec![
            stat("In use", bytes(used * 1024), of(used)),
            stat("Cache", bytes(cache * 1024), of(cache)),
        ];
        if now.swap.1 > 0 {
            stats.push(stat(
                "Swap",
                bytes(now.swap.0 * 1024),
                Some(now.swap.0 as f64 / now.swap.1 as f64),
            ));
        }
        out.push(Device {
            name: "Memory",
            hint: bytes(total * 1024),
            series: &f.lines.mem,
            top: 100.0,
            stats,
            foot: busiest(state, |g| g.mem as f64).map_or_else(String::new, |g| {
                format!("Largest: {}, {}", g.name, bytes(g.mem))
            }),
        });
    }

    if let Some(g) = now.gpu {
        let mut stats = Vec::new();
        if let Some(b) = g.busy_pct {
            stats.push(stat("Use", format!("{b}%"), Some(f64::from(b) / 100.0)));
        }
        if let Some(v) = g.vram_used {
            let part = g.vram_total.filter(|t| *t > 0).map(|t| v as f64 / t as f64);
            let label = match g.vram_total.filter(|t| *t > 0) {
                Some(t) => format!("{} / {}", bytes(v), bytes(t)),
                None => bytes(v),
            };
            stats.push(stat("VRAM", label, part));
        }
        if let Some(t) = g.temp_c {
            stats.push(stat("Temp", format!("{t} °C"), Some(f64::from(t) / 100.0)));
        }
        if let Some(w) = g.power_w {
            stats.push(stat("Power", format!("{w} W"), None));
        }
        out.push(Device {
            name: "GPU",
            hint: sys.gpu_name.clone().unwrap_or_default(),
            series: &f.lines.gpu,
            top: 100.0,
            stats,
            foot: busiest(state, |g| f64::from(g.gpu.unwrap_or(0.0)))
                .map_or_else(String::new, |g| {
                    format!("Most: {}, {}", g.name, percent(g.gpu))
                }),
        });
    }

    // rates have no ceiling: their bars and line are against the busiest second of the minute
    let top = f.lines.io.max().max(1024.0 * 1024.0);
    let rate = |name: &str, v: u64| {
        stat(
            name,
            format!("{}/s", bytes(v)),
            Some(v as f64 / f64::from(top)),
        )
    };
    let mut stats = Vec::new();
    let drive = sys
        .drives
        .iter()
        .zip(&now.drive_rates)
        .filter_map(|(d, r)| Some((d, r.filter(|r| *r > 0)?)))
        .max_by_key(|(_, r)| *r);
    match drive {
        Some((d, r)) => stats.push(rate(&format!("Drive {}", d.numeral), r)),
        None => stats.extend(now.disk.map(|r| rate("Drives", r))),
    }
    if sys.has_network() {
        if let Some((down, up)) = now.net {
            stats.push(rate("Down", down));
            stats.push(rate("Up", up));
        }
    }
    let free: Vec<String> = sys
        .drives
        .iter()
        .zip(f.spaces)
        .filter_map(|(d, s)| Some(format!("Drive {} {}", d.numeral, bytes((*s)?.0))))
        .collect();
    out.push(Device {
        name: if sys.has_network() {
            "Drives and network"
        } else {
            "Drives"
        },
        hint: drive.map_or_else(String::new, |(d, _)| format!("Drive {} busiest", d.numeral)),
        series: &f.lines.io,
        top,
        stats,
        foot: if free.is_empty() {
            String::new()
        } else {
            format!("Free: {}", free.join(", "))
        },
    });
    out
}

fn performance(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64) {
    let look = p.look;
    let cw = (w - PAD) / 2.0;
    let ch = 264.0;
    let cores = &facts.system.now.cpu_cores;
    for (n, d) in devices(state, facts).iter().enumerate() {
        let cx = x + (n % 2) as f64 * (cw + PAD);
        let cy = PAD + (n / 2) as f64 * (ch + PAD);
        p.card(cx, cy, cw, ch);
        p.title(cx, cy, cw, d.name, &d.hint);
        let (ix, iw) = (cx + INSET_X, cw - 2.0 * INSET_X);
        let show_cores = d.name == "CPU" && !cores.is_empty();
        let chart_h = if show_cores { 72.0 } else { 90.0 };
        p.chart(ix, cy + 46.0, iw, chart_h, d.series, d.top);
        if show_cores {
            // Compact per-core utilization strip directly under the CPU graph.
            let gap = 3.0;
            let bar_w =
                ((iw - gap * (cores.len().saturating_sub(1) as f64)) / cores.len() as f64).max(2.0);
            let strip_y = cy + 124.0;
            let strip_h = 18.0;
            for (i, &pct) in cores.iter().enumerate() {
                let bx = ix + i as f64 * (bar_w + gap);
                draw::fill_round_rect(p.cr, bx, strip_y, bar_w, strip_h, 2.0, look.track);
                let fill_h = (strip_h * (f64::from(pct) / 100.0)).clamp(0.0, strip_h);
                if fill_h > 0.5 {
                    draw::fill_round_rect(
                        p.cr,
                        bx,
                        strip_y + (strip_h - fill_h),
                        bar_w,
                        fill_h,
                        2.0,
                        look.accent,
                    );
                }
            }
        }
        let cols = d.stats.len().max(1) as f64;
        let sw = (iw - 12.0 * (cols - 1.0)) / cols;
        let val_size = if d.stats.len() >= 4 { 17.0 } else { BIG };
        for (i, s) in d.stats.iter().enumerate() {
            let sx = ix + i as f64 * (sw + 12.0);
            p.text(sx, cy + 150.0, sw, SIZE_NOTE, look.muted, &s.name);
            p.bold(sx, cy + 166.0, sw, val_size, look.text, &s.value);
            if let Some(part) = s.part {
                draw::bar(p.cr, look, sx, cy + 202.0, sw, part, look.accent);
            }
        }
        draw::text_wrapped_clipped(
            p.cr,
            (ix, cy + 218.0, iw, 36.0),
            SIZE_SMALL,
            look.muted,
            &d.foot,
        );
    }
}

/// One row of the Startup or Services list.
struct Entry {
    name: String,
    note: String,
    alert: bool,
    /// the bar and the value beside it
    measure: Option<(f64, String)>,
    actions: Vec<(&'static str, Hit)>,
}

fn startup_entry(i: usize, s: &StartItem, longest: f32) -> Entry {
    let kind = match &s.source {
        Source::Autostart { .. } => "App",
        Source::Script(_) => "Your Infynitae script",
        Source::Unit(_) => "Service",
    };
    Entry {
        name: s.name.clone(),
        note: if s.on {
            kind.to_string()
        } else {
            format!("{kind}, off")
        },
        alert: false,
        measure: s.delay.map(|d| {
            (
                f64::from(d / longest.max(f32::EPSILON)),
                format!("{d:.2} s"),
            )
        }),
        actions: vec![(if s.on { "Turn off" } else { "Turn on" }, Hit::Toggle(i))],
    }
}

fn service_entry(i: usize, s: &Service, mem: Option<u64>, largest: u64) -> Entry {
    let mut note = if s.failed() {
        "Failed".to_string()
    } else if s.running() {
        if s.sub == "exited" {
            "Done".to_string()
        } else {
            "Running".to_string()
        }
    } else {
        "Stopped".to_string()
    };
    if s.system {
        note.push_str(", system");
    }
    let mut actions = vec![("Log", Hit::Log(i))];
    if s.running() {
        actions.push(("Restart", Hit::Service(i, Verb::Restart)));
        actions.push(("Stop", Hit::Service(i, Verb::Stop)));
    } else if s.failed() {
        actions.push(("Restart", Hit::Service(i, Verb::Restart)));
    } else {
        actions.push(("Start", Hit::Service(i, Verb::Start)));
    }
    Entry {
        name: s.name.clone(),
        note,
        alert: s.failed(),
        measure: mem.map(|m| (m as f64 / largest.max(1) as f64, bytes(m))),
        actions,
    }
}

/// A length of time as "96 h", "40 min" or "12 s".
fn duration(s: u64) -> String {
    if s >= 3600 {
        format!("{} h", s / 3600)
    } else if s >= 60 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

/// The History card's hint: how long has been counted, when that is less than the 30 days.
fn history_hint(h: Option<&History>, now: u64) -> String {
    match h.and_then(|h| h.since) {
        Some(since) if now.saturating_sub(since) < (history::DAYS - 1) * 24 * 60 => format!(
            "CPU time per app, counted for {}",
            match now.saturating_sub(since) / 60 {
                0 => "less than an hour".to_string(),
                h @ 1..24 => count(h as usize, "hour", "hours"),
                h => count(h as usize / 24, "day", "days"),
            }
        ),
        _ => "CPU time per app".to_string(),
    }
}

fn history_entry(u: &Use, most_cpu: u64) -> Entry {
    Entry {
        name: u.name.clone(),
        note: if u.gpu_s > 0 {
            format!("GPU {}", duration(u.gpu_s))
        } else {
            String::new()
        },
        alert: false,
        measure: Some((u.cpu_s as f64 / most_cpu.max(1) as f64, duration(u.cpu_s))),
        actions: Vec::new(),
    }
}

fn entry_list(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64, h: f64) {
    let look = p.look;
    let y = PAD;
    p.card(x, y, w, h);
    let (title, hint, loaded, none) = match state.tab {
        Page::Services => (
            "Services",
            "what runs without a window".to_string(),
            state.services.is_some(),
            "No services",
        ),
        Page::History => (
            "Last 30 days",
            history_hint(state.history.as_ref(), history::minute_now()),
            state.history.is_some(),
            "Nothing recorded yet",
        ),
        _ => {
            let hint = state
                .startup
                .as_ref()
                .and_then(|s| s.login)
                .map_or_else(String::new, |s| format!("user services took {s:.1} s"));
            (
                "Starts with you",
                hint,
                state.startup.is_some(),
                "Nothing starts at login",
            )
        }
    };
    if state.tab == Page::History {
        p.bold(
            x + INSET_X,
            y + INSET_Y,
            w * 0.45,
            SIZE_TITLE,
            look.text,
            title,
        );
        let mut bx = x + w - INSET_X;
        bx -= p.button(
            bx,
            y + INSET_Y + 1.0,
            Side::Right,
            quiet("Clear", look.muted),
            Hit::Run(Act::ClearHistory),
        ) + 18.0;
        bx -= p.button(
            bx,
            y + INSET_Y + 1.0,
            Side::Right,
            quiet("Export CSV", look.accent_text),
            Hit::Run(Act::ExportHistory),
        ) + 18.0;
        p.right(bx, y + INSET_Y + 3.0, SIZE_SMALL, look.muted, &hint);
    } else {
        p.title(x, y, w, title, &hint);
    }
    let top = y + 50.0;
    p.hits.page = (((y + h - 8.0 - top) / ROW_H).floor().max(1.0)) as usize;
    let len = state.list_len();
    if len == 0 {
        let none = match loaded {
            false if state.message.is_some() => "The list could not be read",
            false => "Reading",
            true => none,
        };
        p.text(x + INSET_X, top + 12.0, w, SIZE_BODY, look.muted, none);
    }
    let longest = state.startup.as_ref().map_or(0.0, |s| {
        s.items.iter().filter_map(|i| i.delay).fold(0.0, f32::max)
    });
    let largest = facts
        .service_mem
        .iter()
        .flatten()
        .copied()
        .max()
        .unwrap_or(0);
    let most_cpu = state
        .history
        .as_ref()
        .and_then(|h| h.apps.first())
        .map_or(0, |u| u.cpu_s);
    for (n, i) in (state.scroll..len).take(p.hits.page).enumerate() {
        let e = match state.tab {
            Page::Services => {
                let Some(list) = &state.services else { break };
                let mem = facts.service_mem.get(i).copied().flatten();
                service_entry(i, &list[i], mem, largest)
            }
            Page::History => {
                let Some(h) = &state.history else { break };
                history_entry(&h.apps[i], most_cpu)
            }
            _ => {
                let Some(s) = &state.startup else { break };
                startup_entry(i, &s.items[i], longest)
            }
        };
        let ry = top + n as f64 * ROW_H;
        if p.hovered(x + 8.0, ry, w - 16.0, ROW_H - 2.0) || state.list_sel == Some(i) {
            draw::fill_round_rect(
                p.cr,
                x + 8.0,
                ry,
                w - 16.0,
                ROW_H - 2.0,
                look.corners,
                look.hover_fill(),
            );
        }
        let actions_w = 190.0;
        let right = x + w - INSET_X;
        let mx = right - actions_w - MEASURE_W;
        let name_w = mx - x - INSET_X - 20.0;
        // a name alone sits level with its value
        let name_y = if e.note.is_empty() { 12.0 } else { 4.0 };
        p.text(
            x + INSET_X,
            ry + name_y,
            name_w,
            SIZE_BODY,
            look.text,
            &e.name,
        );
        let note_color = if e.alert { look.alert } else { look.muted };
        p.text(
            x + INSET_X,
            ry + 22.0,
            name_w,
            SIZE_NOTE,
            note_color,
            &e.note,
        );
        if let Some((part, value)) = &e.measure {
            draw::bar(p.cr, look, mx, ry + 19.0, MEASURE_BAR_W, *part, look.muted);
            p.right(
                mx + MEASURE_W - 10.0,
                ry + 12.0,
                SIZE_BODY,
                look.text,
                value,
            );
        }
        let mut bx = right;
        for (word, hit) in e.actions.iter().rev() {
            let color = if e.alert && *word == "Restart" {
                look.accent_text
            } else {
                look.muted
            };
            bx -= p.button(bx, ry + 12.0, Side::Right, quiet(word, color), *hit) + 18.0;
        }
    }
}

/// A row's name with its note under it, or alone level with the control.
fn name_and_note(p: &Paint, x: f64, y: f64, w: f64, name: &str, note: &str, color: Rgba) {
    let name_y = if note.is_empty() { 12.0 } else { 4.0 };
    p.text(x, y + name_y, w, SIZE_BODY, color, name);
    p.text(x, y + 22.0, w, SIZE_NOTE, p.look.muted, note);
}

/// A row's light: the chosen tint when `on`, the hover light under the pointer.
fn row_light(p: &Paint, x: f64, y: f64, w: f64, h: f64, on: bool) {
    let look = p.look;
    if on {
        draw::fill_round_rect(p.cr, x, y, w, h, look.small_radius, look.chosen_fill());
    } else if p.hovered(x, y, w, h) {
        draw::fill_round_rect(p.cr, x, y, w, h, look.small_radius, look.hover_fill());
    }
}

fn switch(p: &Paint, right: f64, y: f64, on: bool) {
    let look = p.look;
    let (x, y) = (right - SWITCH_W, y + (SETTING_H - SWITCH_H) / 2.0);
    infynitae_ui::controls::draw_switch(
        p.cr,
        x,
        y,
        on,
        look.track,
        look.accent,
        look.on_accent,
        look.text,
    );
}

/// Parses a `#rrggbb` hex colour string into an opaque [`Rgba`].
fn parse_hex_color(s: &str) -> Option<Rgba> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Rgba::rgb8(r, g, b))
}

/// A value in a tinted box, its right edge at `right`, with an optional colour swatch.
fn value_box_with_swatch(
    p: &Paint,
    right: f64,
    y: f64,
    word: &str,
    color: Rgba,
    swatch: Option<Rgba>,
) {
    let look = p.look;
    let t = Text {
        size: SIZE_SMALL,
        bold: false,
        color,
        text: word,
    };
    let swatch_pad = if swatch.is_some() { 22.0 } else { 0.0 };
    let w = (draw::measure(p.cr, &t).0 + 20.0 + swatch_pad).min(260.0);
    let (bx, by) = (right - w, y + (SETTING_H - 26.0) / 2.0);
    draw::fill_round_rect(p.cr, bx, by, w, 26.0, look.small_radius, look.chosen_fill());
    if let Some(c) = swatch {
        draw::fill_round_rect(p.cr, bx + 8.0, by + 6.0, 14.0, 14.0, 3.0, c);
        draw::stroke_round_rect(p.cr, bx + 8.0, by + 6.0, 14.0, 14.0, 3.0, look.edge);
    }
    draw::text_max(
        p.cr,
        bx + 10.0 + swatch_pad,
        by + 5.0,
        w - 20.0 - swatch_pad,
        &t,
    );
}

/// A value in a tinted box, its right edge at `right`.
fn value_box(p: &Paint, right: f64, y: f64, word: &str, color: Rgba) {
    value_box_with_swatch(p, right, y, word, color, None);
}

/// What a Settings row says under its name: which shortcut has the keys just pressed, that a
/// change waits for a restart or a login, or the table's words.
fn row_note(state: &State, r: &pages::Row) -> String {
    if let Some(c) = state.conflict.as_ref().filter(|c| c.key == r.key) {
        return format!(
            "{} is used by {}",
            keys::chord_words(&c.chord),
            c.other.name
        );
    }
    if state.waiting.contains(&r.key) {
        match r.after {
            After::Login => return "At the next login".into(),
            After::Restart => return "At the next start".into(),
            _ => {}
        }
    }
    r.says.into()
}

/// The About page's facts, the updates and its buttons, above its one row; returns where the
/// rows start.
fn about_facts(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64, top: f64) -> f64 {
    let look = p.look;
    let (tx, vx, right) = (x + INSET_X, x + INSET_X + 140.0, x + w - INSET_X);
    let Some(a) = &state.about else {
        p.text(tx, top + 12.0, w, SIZE_BODY, look.muted, "Reading");
        return top + LINE_H;
    };
    let sys = facts.system;
    let cpu = (sys.cpu_name.as_ref()).map(|n| format!("{n}, {} threads", sys.threads));
    let mem = (sys.now.mem.2 > 0).then(|| bytes(sys.now.mem.2 * 1024));
    let rows = [
        ("System", a.system.clone()),
        ("Processor", cpu),
        ("Memory", mem),
        ("Graphics", sys.gpu_name.clone()),
        ("Infynitae", a.version.clone()),
        ("Time zone", a.time_zone.clone()),
    ];
    let mut y = top;
    // a fact nothing could read is left out
    for (name, value) in rows.iter().filter_map(|(n, v)| Some((n, v.as_ref()?))) {
        p.text(tx, y + 7.0, 140.0, SIZE_BODY, look.muted, name);
        p.text(vx, y + 7.0, right - vx, SIZE_BODY, look.text, value);
        y += LINE_H;
    }
    // the status file stays as it was when the checks were turned off
    let checking = (state.config.as_ref()).is_none_or(|c| is_on(c.value("UPDATE_CHECK")));
    let words = if checking {
        about::updates_words(&a.updates)
    } else {
        String::new()
    };
    let u = a.updates;
    let waiting = checking && u.system.unwrap_or(0) + u.infynitae.unwrap_or(0) > 0;
    p.text(tx, y + 7.0, 140.0, SIZE_BODY, look.muted, "Updates");
    p.text(
        vx,
        y + 7.0,
        right - vx - 100.0,
        SIZE_BODY,
        look.text,
        &words,
    );
    let update = if waiting {
        strong("Update", look.accent_text)
    } else {
        quiet("Update", look.text)
    };
    p.button(right, y + 7.0, Side::Right, update, Hit::Run(Act::Update));
    y += LINE_H + 8.0;
    let mut bx = tx;
    let undo = (a.last_change.as_ref()).map(|(k, old)| about::undo_words(k, old));
    let buttons = [
        Some(("Open the config file".to_string(), Act::OpenConfig)),
        Some(("Save my settings".to_string(), Act::Save)),
        undo.map(|u| (u, Act::Undo)),
    ];
    for (word, act) in buttons.iter().flatten() {
        let natural = draw::measure(
            p.cr,
            &Text {
                size: SIZE_BODY,
                bold: false,
                color: look.text,
                text: word,
            },
        )
        .0;
        if bx > tx && bx + natural > right {
            bx = tx;
            y += LINE_H;
        }
        let max_w = (right - bx).max(40.0);
        bx += p.button_max(bx, y + 7.0, max_w, quiet(word, look.text), Hit::Run(*act)) + 24.0;
    }
    y += LINE_H;
    if let Some(name) = &a.saved {
        let saved = format!("Last saved to Documents/Infynitae/{name}");
        p.text(tx, y + 4.0, right - tx, SIZE_SMALL, look.muted, &saved);
        y += LINE_H;
    }
    y + 8.0
}

/// Each screen's name and what it shows, then a line per field with its choices in a row,
/// wrapped where the card ends; the choice in effect in the accent colour.
/// Returns `(next_y, total_screen_rows)` so Display settings rows scroll smoothly beneath it.
fn screens_block(
    p: &mut Paint,
    state: &State,
    x: f64,
    w: f64,
    top: f64,
    bottom: f64,
) -> (f64, usize) {
    let look = p.look;
    let (tx, vx, right) = (x + INSET_X, x + INSET_X + 140.0, x + w - INSET_X);
    let (Some(screens), Some(cfg)) = (&state.screens, &state.config) else {
        if state.scroll == 0 && top + LINE_H <= bottom {
            p.text(tx, top + 12.0, w, SIZE_BODY, look.muted, "Reading");
            return (top + LINE_H, 1);
        }
        return (top, 1);
    };
    let mut y = top;
    let mut row_idx = 0usize;
    let alone = screens.len() == 1;
    for (i, s) in screens.iter().enumerate() {
        if row_idx >= state.scroll && y + LINE_H <= bottom {
            let used = p.text(tx, y + 7.0, w, SIZE_BODY, look.text, &s.title());
            p.text(
                tx + used + 16.0,
                y + 7.0,
                right - tx - used - 16.0,
                SIZE_BODY,
                look.muted,
                &s.model,
            );
            y += LINE_H;
        }
        row_idx += 1;
        let mut drew_any_field = false;
        for field in Field::ALL {
            let Some(choices) = s.choices(field, cfg, alone) else {
                continue;
            };
            if row_idx >= state.scroll {
                // Pre-measure how many wrapped lines this field takes so we never clip mid-row.
                let mut lines_needed = 1usize;
                let mut sim_bx = vx;
                for (_, word) in &choices.words {
                    let t = Text {
                        size: SIZE_BODY,
                        bold: false,
                        color: look.text,
                        text: word,
                    };
                    let tw = draw::measure(p.cr, &t).0;
                    if sim_bx > vx && sim_bx + tw > right {
                        sim_bx = vx;
                        lines_needed += 1;
                    }
                    sim_bx += tw + 24.0;
                }
                let field_h = lines_needed as f64 * LINE_H;
                if y + field_h <= bottom {
                    drew_any_field = true;
                    p.text(tx, y + 7.0, 140.0, SIZE_BODY, look.muted, field.name());
                    let mut bx = vx;
                    for (c, (_, word)) in choices.words.iter().enumerate() {
                        let t = Text {
                            size: SIZE_BODY,
                            bold: false,
                            color: look.text,
                            text: word,
                        };
                        if bx > vx && bx + draw::measure(p.cr, &t).0 > right {
                            (bx, y) = (vx, y + LINE_H);
                        }
                        let word = if choices.on == Some(c) {
                            strong(word, look.accent_text)
                        } else {
                            quiet(word, look.text)
                        };
                        bx += p.button(bx, y + 7.0, Side::Left, word, Hit::Screen(i, field, c))
                            + 24.0;
                    }
                    y += LINE_H;
                }
            }
            row_idx += 1;
        }
        if drew_any_field && y + 8.0 <= bottom {
            y += 8.0;
        }
    }
    (y, row_idx)
}

/// The open Settings page: its rows under their headings, each with its control at the right.
fn settings_page(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64, h: f64) {
    let look = p.look;
    let y = PAD;
    p.card(x, y, w, h);
    p.title(x, y, w, state.tab.title(), "");
    let content_top = y + 50.0;
    let bottom = y + h - 8.0;
    let (top, screen_rows) = match state.tab {
        Page::About => (about_facts(p, state, facts, x, w, content_top), 0),
        Page::Display => screens_block(p, state, x, w, content_top, bottom),
        _ => (content_top, 0),
    };
    let page_top = if state.tab == Page::Display {
        content_top
    } else {
        top
    };
    p.hits.page = ((bottom - page_top) / SETTING_H).floor().max(1.0) as usize;
    let Some(cfg) = &state.config else {
        if top + LINE_H <= bottom {
            p.text(x + INSET_X, top + 12.0, w, SIZE_BODY, look.muted, "Reading");
        }
        return;
    };
    let lines = state.lines();
    if lines.is_empty() && screen_rows == 0 {
        let none = "Nothing on this page applies to this computer";
        p.text(x + INSET_X, top + 12.0, w, SIZE_BODY, look.muted, none);
    }
    let (lx, lw) = (x + 8.0, w - 16.0);
    let right = x + w - INSET_X;
    let mut ly = top;
    let lines_skip = state.scroll.saturating_sub(screen_rows);
    for line in lines.iter().skip(lines_skip) {
        let lh = match line {
            Line::Setting(_) => SETTING_H,
            _ => LINE_H,
        };
        if ly + lh > bottom {
            break;
        }
        match *line {
            Line::Heading(hd) => {
                p.text(x + INSET_X, ly + 14.0, w, SIZE_SMALL, look.muted, hd);
            }
            Line::Choice(i, c) => {
                let r = &state.shown[i];
                let (value, word) = r.choices()[c];
                let on = cfg.value(r.key) == value;
                let lit = on || (state.open_pick == Some(r.key) && state.pick_sel == Some(c));
                row_light(p, lx + 24.0, ly, lw - 24.0, LINE_H - 2.0, lit);
                let color = if on { look.accent_text } else { look.text };
                p.text(x + INSET_X + 24.0, ly + 7.0, w, SIZE_BODY, color, word);
                p.hits
                    .add(lx + 24.0, ly, lw - 24.0, LINE_H, Hit::Choice(r.key, c));
            }
            Line::Setting(i) => {
                let r = &state.shown[i];
                row_light(p, lx, ly, lw, SETTING_H - 2.0, state.marked == Some(r.key));
                let edit = edits::edit(r);
                let value = edits::shown_value(r, cfg);
                let control_w = match edit {
                    Edit::Switch { .. } => SWITCH_W,
                    Edit::Slide { .. } => SLIDER_W + VALUE_W,
                    _ => 270.0,
                };
                let name_w = right - control_w - 20.0 - (x + INSET_X);
                name_and_note(
                    p,
                    x + INSET_X,
                    ly,
                    name_w,
                    r.name,
                    &row_note(state, r),
                    look.text,
                );
                let row = (lx, ly, lw, SETTING_H);
                match edit {
                    Edit::Switch { .. } => {
                        switch(p, right, ly, edits::is_switched_on(r, cfg));
                        p.hits.add(row.0, row.1, row.2, row.3, Hit::Switch(r.key));
                    }
                    Edit::Pick(_) => {
                        value_box(p, right, ly, &value, look.accent_text);
                        p.hits.add(row.0, row.1, row.2, row.3, Hit::Pick(r.key));
                    }
                    Edit::Slide { .. } => {
                        let tx = right - VALUE_W - SLIDER_W;
                        let mid = ly + SETTING_H / 2.0;
                        let part = edits::slide_part(r, cfg);
                        infynitae_ui::controls::draw_slider(
                            p.cr,
                            tx,
                            mid,
                            SLIDER_W,
                            part,
                            4.0,
                            6.0,
                            look.track,
                            look.accent,
                            look.text,
                            Some(look.window_bg()),
                        );
                        p.right(right, ly + 12.0, SIZE_BODY, look.text, &value);
                        p.hits.add(tx, ly, SLIDER_W, SETTING_H, Hit::Slide(r.key));
                    }
                    Edit::Step { .. } => {
                        let mut bx = right;
                        bx -= p.button(
                            bx,
                            ly + 12.0,
                            Side::Right,
                            quiet("+", look.text),
                            Hit::Step(r.key, 1),
                        ) + 14.0;
                        bx -= p.right(bx, ly + 12.0, SIZE_BODY, look.text, &value) + 14.0;
                        p.button(
                            bx,
                            ly + 12.0,
                            Side::Right,
                            quiet("−", look.text),
                            Hit::Step(r.key, -1),
                        );
                    }
                    Edit::Chord(_) if state.conflict.as_ref().is_some_and(|c| c.key == r.key) => {
                        let swap = strong("Swap", look.accent_text);
                        let bx = right - p.button(right, ly + 12.0, Side::Right, swap, Hit::Swap);
                        let cancel = quiet("Cancel", look.muted);
                        p.button(bx - 20.0, ly + 12.0, Side::Right, cancel, Hit::Cancel);
                    }
                    Edit::Chord(_) if state.capturing == Some(r.key) => {
                        let (bw, by) = (260.0, ly + (SETTING_H - 26.0) / 2.0);
                        let bx = right - bw;
                        draw::stroke_round_rect(
                            p.cr,
                            bx,
                            by,
                            bw,
                            26.0,
                            look.small_radius,
                            look.accent,
                        );
                        p.text(
                            bx + 10.0,
                            by + 5.0,
                            bw - 20.0,
                            SIZE_SMALL,
                            look.muted,
                            "Press the new keys",
                        );
                    }
                    Edit::Chord(_) => {
                        let (word, color) = if value.is_empty() {
                            ("Not set", look.muted)
                        } else {
                            (value.as_str(), look.accent_text)
                        };
                        value_box(p, right, ly, word, color);
                        p.hits.add(row.0, row.1, row.2, row.3, Hit::Capture(r.key));
                    }
                    Edit::Text => match &state.typing {
                        Some((key, text)) if *key == r.key => {
                            let (bw, by) = (260.0, ly + (SETTING_H - 26.0) / 2.0);
                            let bx = right - bw;
                            draw::stroke_round_rect(
                                p.cr,
                                bx,
                                by,
                                bw,
                                26.0,
                                look.small_radius,
                                look.accent,
                            );
                            let used = p.text_input_tail(
                                (bx + 10.0, by, bw - 24.0, 26.0),
                                by + 5.0,
                                SIZE_SMALL,
                                look.text,
                                text,
                            );
                            draw::vline(p.cr, bx + 11.0 + used, by + 5.0, 16.0, look.text);
                            p.hits.add(row.0, row.1, row.2, row.3, Hit::Type(r.key));
                        }
                        _ => {
                            let (word, color) = if value.is_empty() {
                                ("Not set", look.muted)
                            } else {
                                (value.as_str(), look.accent_text)
                            };
                            let swatch = edits::is_color(r)
                                .then(|| parse_hex_color(&value))
                                .flatten();
                            value_box_with_swatch(p, right, ly, word, color, swatch);
                            p.hits.add(row.0, row.1, row.2, row.3, Hit::Type(r.key));
                        }
                    },
                }
            }
        }
        ly += lh;
    }
    let total_rows = screen_rows + lines.len();
    if total_rows > p.hits.page && p.hits.page > 0 {
        let view_h = (bottom - page_top).max(SETTING_H);
        let max_scroll = (total_rows - p.hits.page) as f64 * SETTING_H;
        let _ = infynitae_ui::controls::draw_scrollbar(
            p.cr,
            x + w,
            page_top,
            view_h,
            state.scroll as f64 * SETTING_H,
            max_scroll,
            view_h,
            look.muted,
            false,
        );
    }
}

/// What a result says: its name, the line under it, and its value at the right.
fn answer_words(state: &State, facts: &Facts, a: &Answer) -> (String, String, String) {
    match a {
        Answer::Setting(page, key) => {
            let Some(r) = state.shown.iter().find(|r| r.key == *key) else {
                return (key.to_string(), String::new(), String::new());
            };
            let section = if r.heading.is_empty() {
                page.title().to_string()
            } else {
                format!("{}, {}", page.title(), r.heading)
            };
            let value = match (&state.config, edits::edit(r)) {
                (Some(cfg), Edit::Switch { .. }) if edits::is_switched_on(r, cfg) => "On".into(),
                (Some(_), Edit::Switch { .. }) => "Off".into(),
                (Some(cfg), _) => edits::shown_value(r, cfg),
                (None, _) => String::new(),
            };
            (r.name.to_string(), section, value)
        }
        Answer::Page(page) => (page.title().to_string(), String::new(), String::new()),
        Answer::File(i) => {
            let e = &state.file_keys[*i];
            let value = state
                .config
                .as_ref()
                .map_or(String::new(), |c| c.value(&e.key).to_string());
            let name = if e.comment.is_empty() {
                &e.key
            } else {
                &e.comment
            };
            (
                name.clone(),
                format!("In the config file as {}", e.key),
                value,
            )
        }
        Answer::App(key) => match state.group_of(key) {
            Some(g) => (
                g.name.to_string(),
                group_note(g, facts.procs),
                percent(g.cpu),
            ),
            None => (String::new(), String::new(), String::new()),
        },
        Answer::Service(i) => match state.services.as_ref().and_then(|v| v.get(*i)) {
            Some(s) => (s.name.clone(), s.unit.clone(), String::new()),
            None => (String::new(), String::new(), String::new()),
        },
        Answer::Start(i) => match state.startup.as_ref().and_then(|s| s.items.get(*i)) {
            Some(item) => (item.name.clone(), "Starts at login".into(), String::new()),
            None => (String::new(), String::new(), String::new()),
        },
    }
}

/// The search's results under Settings, Tasks and Running now, the one Enter opens tinted.
fn results(p: &mut Paint, state: &State, facts: &Facts, x: f64, w: f64, h: f64) {
    let look = p.look;
    let y = PAD;
    p.card(x, y, w, h);
    p.title(x, y, w, "Search", "Enter opens, Escape clears");
    let top = y + 50.0;
    let bottom = y + h - 8.0;
    p.hits.page = (((bottom - top) / SETTING_H).floor().max(1.0)) as usize;
    if state.found.is_empty() {
        let none = if state.config.is_none() {
            "Reading"
        } else {
            "Nothing matches"
        };
        p.text(x + INSET_X, top + 12.0, w, SIZE_BODY, look.muted, none);
        return;
    }
    // each result's top, with a heading line where its group starts
    let mut tops = Vec::with_capacity(state.found.len());
    let mut ly = 0.0;
    for (n, f) in state.found.iter().enumerate() {
        if n == 0 || state.found[n - 1].group != f.group {
            ly += LINE_H;
        }
        tops.push(ly);
        ly += SETTING_H;
    }
    let first_idx = state.scroll.min(state.found.len().saturating_sub(1));
    let scroll_shift = if first_idx == 0 {
        0.0
    } else if state.found[first_idx - 1].group != state.found[first_idx].group {
        tops[first_idx] - LINE_H
    } else {
        tops[first_idx]
    };
    let view_h = (bottom - top).max(SETTING_H);
    let max_shift = (ly - view_h).max(0.0);
    let shift = scroll_shift.min(max_shift);
    let right = x + w - INSET_X;
    for (n, f) in state.found.iter().enumerate() {
        let ry = top + tops[n] - shift;
        if n == 0 || state.found[n - 1].group != f.group {
            let hy = ry - LINE_H;
            if hy >= top && hy + LINE_H <= bottom {
                let heading = match f.group {
                    Heading::Settings => "Settings",
                    Heading::Tasks => "Tasks",
                    Heading::Running => "Running now",
                };
                p.text(x + INSET_X, hy + 14.0, w, SIZE_SMALL, look.muted, heading);
            }
        }
        if ry < top || ry + SETTING_H > bottom {
            continue;
        }
        row_light(
            p,
            x + 8.0,
            ry,
            w - 16.0,
            SETTING_H - 2.0,
            n == state.found_at,
        );
        let (name, note, value) = answer_words(state, facts, &f.item);
        let value_w = p.right(right, ry + 12.0, SIZE_BODY, look.muted, &value);
        let name_w = right - value_w - 20.0 - (x + INSET_X);
        name_and_note(p, x + INSET_X, ry, name_w, &name, &note, look.text);
        p.hits.add(x + 8.0, ry, w - 16.0, SETTING_H, Hit::Found(n));
    }
    if state.found.len() > p.hits.page && p.hits.page > 0 {
        let max_scroll = (state.found.len() - p.hits.page) as f64 * SETTING_H;
        let _ = infynitae_ui::controls::draw_scrollbar(
            p.cr,
            x + w,
            top,
            view_h,
            state.scroll as f64 * SETTING_H,
            max_scroll,
            view_h,
            look.muted,
            false,
        );
    }
}

fn draw_context_menu(p: &mut Paint, menu: &ContextMenu, width: f64, height: f64) {
    if menu.items.is_empty() {
        return;
    }
    const PAD_M: f64 = 6.0;
    const ITEM_H: f64 = 32.0;
    const SEP_H: f64 = 9.0;
    const MARGIN: f64 = 4.0;
    let sep_count = menu
        .items
        .iter()
        .enumerate()
        .filter(|(i, it)| *i > 0 && it.separator_before)
        .count();
    let mh = menu.items.len() as f64 * ITEM_H + sep_count as f64 * SEP_H + PAD_M * 2.0;
    let mut mw = 180.0_f64;
    for it in &menu.items {
        let tw = draw::measure(
            p.cr,
            &Text {
                size: SIZE_BODY,
                bold: false,
                color: p.look.text,
                text: it.label,
            },
        )
        .0;
        mw = mw.max((tw + 2.0 * PAD_M + 20.0).min(280.0));
    }
    let axis = |at: f64, len: f64, room: f64| {
        let at = if at + len > room - MARGIN && at - len >= MARGIN {
            at - len
        } else {
            at
        };
        at.min(room - len - MARGIN).max(MARGIN)
    };
    let mx = axis(menu.pos.0, mw, width);
    let my = axis(menu.pos.1, mh, height);

    p.hits.add(0.0, 0.0, width, height, Hit::MenuBackdrop);
    p.hits.add(mx, my, mw, mh, Hit::MenuBg);

    draw::fill_round_rect(p.cr, mx, my, mw, mh, p.look.corners, p.look.window_bg());
    draw::stroke_round_rect(p.cr, mx, my, mw, mh, p.look.corners, p.look.edge);

    let mut y = my + PAD_M;
    for (i, it) in menu.items.iter().enumerate() {
        if i > 0 && it.separator_before {
            draw::hline(
                p.cr,
                mx + PAD_M + 4.0,
                (y + SEP_H * 0.5).floor(),
                mw - PAD_M * 2.0 - 8.0,
                p.look.edge,
            );
            y += SEP_H;
        }
        let (rx, ry, rw, rh) = (mx + PAD_M, y, mw - PAD_M * 2.0, ITEM_H);
        let lit = it.enabled
            && match menu.selected {
                Some(s) => s == i,
                None => p.hovered(rx, ry, rw, rh),
            };
        if lit {
            draw::fill_round_rect(
                p.cr,
                rx,
                ry,
                rw,
                rh,
                p.look.small_radius,
                p.look.hover_fill(),
            );
        }
        let col = if !it.enabled {
            p.look.muted
        } else if it.danger {
            p.look.alert
        } else {
            p.look.text
        };
        let t = Text {
            size: SIZE_BODY,
            bold: false,
            color: col,
            text: it.label,
        };
        let th = draw::measure(p.cr, &t).1;
        draw::text_max(p.cr, rx + 10.0, ry + (rh - th) * 0.5, rw - 20.0, &t);
        if it.enabled {
            p.hits.add(rx, ry, rw, rh, Hit::MenuItem(i, it.action));
        }
        y += ITEM_H;
    }
}

pub fn render(
    cr: &Context,
    look: &Look,
    state: &State,
    facts: &Facts,
    width: f64,
    height: f64,
    hover: Option<(f64, f64)>,
) -> Hits {
    draw::with_font(&look.font, || {
        let mut p = Paint {
            cr,
            look,
            hover,
            hits: Hits::default(),
        };
        let _ = cr.save();
        cr.set_operator(cairo::Operator::Source);
        draw::set(cr, look.window_bg());
        let _ = cr.paint();
        let _ = cr.restore();
        nav(&mut p, state, facts, height);
        let x = PAD + NAV_W + PAD;
        let w = width - x - PAD;
        let banner_h = if state.message.is_some() { 40.0 } else { 0.0 };
        let h = height - 2.0 * PAD - if banner_h > 0.0 { banner_h + 8.0 } else { 0.0 };
        if !state.search.is_empty() {
            results(&mut p, state, facts, x, w, h);
        } else {
            match state.tab {
                Page::Processes => {
                    let list_w = w - ASIDE_W - PAD;
                    process_list(&mut p, state, facts, x, list_w, h);
                    aside(&mut p, state, facts, x + list_w + PAD, h);
                }
                Page::Performance => performance(&mut p, state, facts, x, w),
                Page::Startup | Page::Services | Page::History => {
                    entry_list(&mut p, state, facts, x, w, h)
                }
                _ => settings_page(&mut p, state, facts, x, w, h),
            }
        }
        if let Some(m) = &state.message {
            let by = height - PAD - banner_h;
            let a = look.alert;
            draw::fill_round_rect(cr, x, by, w, banner_h, look.corners, look.box_fill());
            draw::stroke_round_rect(
                cr,
                x,
                by,
                w,
                banner_h,
                look.corners,
                Rgba(a.0, a.1, a.2, 0.55),
            );
            draw::text_wrapped_clipped(
                cr,
                (x + INSET_X, by + 6.0, w - 2.0 * INSET_X, banner_h - 12.0),
                SIZE_SMALL,
                look.alert,
                m,
            );
        }
        if let Some(menu) = &state.menu {
            draw_context_menu(&mut p, menu, width, height);
        }
        p.hits
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lists::Startup;
    use crate::state::tests::{sample, with_config};

    #[test]
    fn writes_sizes_the_way_the_list_shows_them() {
        assert_eq!(bytes(143_360), "140 kB");
        assert_eq!(bytes(300 << 20), "300 MB");
        assert_eq!(bytes(6554 << 20), "6.4 GB");
    }

    #[test]
    fn every_tab_draws_and_its_controls_are_where_they_are_drawn() {
        let (mut state, procs) = sample();
        let system = SystemReader::new(
            "/nonexistent".into(),
            std::path::Path::new("/nonexistent"),
            "",
            std::path::Path::new("/nonexistent"),
        );
        let lines = Lines::default();
        let facts = Facts {
            procs: &procs,
            system: &system,
            lines: &lines,
            spaces: &[],
            service_mem: &[],
            started: None,
            passwd: "",
            details: None,
        };
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
        let cr = Context::new(&surface).unwrap();
        let look = Look::default();
        let hits = render(&cr, &look, &state, &facts, 1280.0, 820.0, None);
        let (x, y) = hits.center_of(Hit::End).unwrap();
        assert_eq!(hits.at(x, y), Some(Hit::End));
        assert!(hits.center_of(Hit::Tab(Page::History)).is_some());
        assert!(hits.center_of(Hit::Tab(Page::Appearance)).is_none());

        state.tab = Page::Startup;
        state.startup = Some(Startup {
            items: vec![StartItem {
                name: "Discord".into(),
                source: Source::Unit("discord.service".into()),
                on: true,
                delay: Some(0.62),
            }],
            login: Some(2.3),
        });
        let hits = render(&cr, &look, &state, &facts, 960.0, 620.0, None);
        assert!(hits.center_of(Hit::Toggle(0)).is_some());
        state.tab = Page::Performance;
        render(&cr, &look, &state, &facts, 960.0, 620.0, None);
        state.tab = Page::History;
        state.history = Some(History {
            apps: vec![Use {
                name: "Firefox".into(),
                cpu_s: 7200,
                gpu_s: 0,
            }],
            since: Some(0),
        });
        let hits = render(&cr, &look, &state, &facts, 960.0, 620.0, None);
        assert!(hits.center_of(Hit::Tab(Page::History)).is_some());
    }

    #[test]
    fn a_row_with_no_note_has_its_name_level_with_its_value() {
        let (mut state, procs) = sample();
        let system = SystemReader::new(
            "/nonexistent".into(),
            std::path::Path::new("/nonexistent"),
            "",
            std::path::Path::new("/nonexistent"),
        );
        let lines = Lines::default();
        let facts = Facts {
            procs: &procs,
            system: &system,
            lines: &lines,
            spaces: &[],
            service_mem: &[],
            started: None,
            passwd: "",
            details: None,
        };
        state.tab = Page::History;
        state.history = Some(History {
            apps: vec![Use {
                name: "Firefox".into(),
                cpu_s: 7200,
                gpu_s: 0,
            }],
            since: Some(0),
        });
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 960, 620).unwrap();
        let cr = Context::new(&surface).unwrap();
        render(&cr, &Look::default(), &state, &facts, 960.0, 620.0, None);
        drop(cr);
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        // the first row, across the start of the name
        let x = (PAD + NAV_W + PAD + INSET_X) as usize;
        let top = (PAD + 50.0) as usize;
        let pixel = |x: usize, y: usize| &data[y * stride + x * 4..y * stride + x * 4 + 4];
        let card = pixel(x - 4, top);
        let ink: Vec<usize> = (top..top + ROW_H as usize - 2)
            .filter(|&y| (x..x + 80).any(|x| pixel(x, y) != card))
            .collect();
        let middle = (ink[0] + ink[ink.len() - 1]) as f64 / 2.0 - top as f64;
        assert!(
            (middle - (ROW_H - 2.0) / 2.0).abs() <= 4.0,
            "name centred {middle} px into a {ROW_H} px row"
        );
    }

    #[test]
    fn a_list_tab_reads_as_the_same_view_until_something_it_writes_changes() {
        let (mut state, procs) = sample();
        let system = SystemReader::new(
            "/nonexistent".into(),
            std::path::Path::new("/nonexistent"),
            "",
            std::path::Path::new("/nonexistent"),
        );
        let lines = Lines::default();
        let view = |state: &State, procs: &[Proc], service_mem: &[Option<u64>]| {
            let facts = Facts {
                procs,
                system: &system,
                lines: &lines,
                spaces: &[],
                service_mem,
                started: None,
                passwd: "",
                details: None,
            };
            read_view(state, &facts, 0)
        };
        let mb = 1024 * 1024;
        assert_eq!(view(&state, &procs, &[]), None);
        state.tab = Page::Performance;
        assert_eq!(view(&state, &procs, &[]), None);
        state.tab = Page::Services;
        let first = view(&state, &procs, &[Some(100 * mb), Some(10 * mb)]);
        assert!(first.is_some());
        assert_eq!(
            view(&state, &procs, &[Some(100 * mb + 1024), Some(10 * mb)]),
            first
        );
        assert_ne!(
            view(&state, &procs, &[Some(100 * mb), Some(11 * mb)]),
            first
        );
        // the Processes hint counts the processes
        assert_ne!(
            view(&state, &procs[1..], &[Some(100 * mb), Some(10 * mb)]),
            first
        );
    }

    #[test]
    fn history_says_how_long_it_has_counted_until_it_holds_the_30_days() {
        assert_eq!(duration(345_600), "96 h");
        assert_eq!(duration(2_400), "40 min");
        assert_eq!(duration(12), "12 s");
        let day = 24 * 60;
        let h = |since| History {
            apps: Vec::new(),
            since: Some(since),
        };
        let now = 40 * day;
        assert_eq!(history_hint(None, now), "CPU time per app");
        assert_eq!(
            history_hint(Some(&h(now - 20)), now),
            "CPU time per app, counted for less than an hour"
        );
        assert_eq!(
            history_hint(Some(&h(now - 60)), now),
            "CPU time per app, counted for 1 hour"
        );
        assert_eq!(
            history_hint(Some(&h(now - 4 * day - 300)), now),
            "CPU time per app, counted for 4 days"
        );
        assert_eq!(
            history_hint(Some(&h(now - 29 * day)), now),
            "CPU time per app"
        );
    }

    fn no_facts<R>(procs: &[Proc], then: impl FnOnce(&Facts) -> R) -> R {
        let system = SystemReader::new(
            "/nonexistent".into(),
            std::path::Path::new("/nonexistent"),
            "",
            std::path::Path::new("/nonexistent"),
        );
        let lines = Lines::default();
        then(&Facts {
            procs,
            system: &system,
            lines: &lines,
            spaces: &[],
            service_mem: &[],
            started: None,
            passwd: "",
            details: None,
        })
    }

    #[test]
    fn every_settings_page_draws_each_control_where_its_click_lands() {
        let (mut state, procs) = with_config();
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
        let cr = Context::new(&surface).unwrap();
        for page in Page::ALL.into_iter().filter(|p| !p.is_task()) {
            state.open_page(page);
            let hits = no_facts(&procs, |f| {
                render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
            });
            let shown = state.lines().into_iter().take(hits.page);
            for line in shown {
                let Line::Setting(i) = line else { continue };
                let r = &state.shown[i];
                let hit = match edits::edit(r) {
                    Edit::Switch { .. } => Hit::Switch(r.key),
                    Edit::Pick(_) => Hit::Pick(r.key),
                    Edit::Slide { .. } => Hit::Slide(r.key),
                    Edit::Step { .. } => Hit::Step(r.key, 1),
                    Edit::Text => Hit::Type(r.key),
                    Edit::Chord(_) => Hit::Capture(r.key),
                };
                let (x, y) = hits
                    .center_of(hit)
                    .unwrap_or_else(|| panic!("{page:?}: no {hit:?} drawn"));
                assert_eq!(hits.at(x, y), Some(hit));
            }
        }
    }

    #[test]
    fn display_draws_each_screens_choices_where_their_clicks_land() {
        let (mut state, procs) = with_config();
        state.open_page(Page::Display);
        let snapshot = r#"{"outputs":[{"name":"DP-1","mode":[2560,1440],"refresh_mhz":144000},
            {"name":"DP-2","mode":[1920,1080],"refresh_mhz":60000}]}"#;
        let wlr = r#"[{"name":"DP-1","modes":[{"width":2560,"height":1440,"refresh":144.0},
            {"width":2560,"height":1440,"refresh":60.0},{"width":1920,"height":1080,"refresh":60.0}]}]"#;
        state.screens = crate::screens::parse(snapshot, wlr);
        let hits = no_facts(&procs, |f| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
            let cr = Context::new(&surface).unwrap();
            render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
        });
        // DP-1 has wlr-randr's lists; DP-2 only its scale
        let drawn = [
            Hit::Screen(0, Field::Resolution, 1),
            Hit::Screen(0, Field::Rate, 1),
            Hit::Screen(0, Field::Scale, 3),
            Hit::Screen(0, Field::Turned, 3),
            Hit::Screen(1, Field::Scale, 2),
        ];
        for hit in drawn {
            let (x, y) = hits
                .center_of(hit)
                .unwrap_or_else(|| panic!("no {hit:?} drawn"));
            assert_eq!(hits.at(x, y), Some(hit));
        }
        assert_eq!(hits.center_of(Hit::Screen(1, Field::Resolution, 0)), None);
    }

    #[test]
    fn about_draws_its_facts_and_each_button_where_its_click_lands() {
        let (mut state, procs) = with_config();
        state.open_page(Page::About);
        state.about = Some(about::About {
            system: Some("CachyOS, kernel 7.3.7".into()),
            last_change: Some(("DARK".into(), "true".into())),
            ..Default::default()
        });
        let hits = no_facts(&procs, |f| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
            let cr = Context::new(&surface).unwrap();
            render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
        });
        let acts = [Act::Update, Act::OpenConfig, Act::Save, Act::Undo];
        for hit in acts
            .map(Hit::Run)
            .into_iter()
            .chain([Hit::Switch("UPDATE_CHECK")])
        {
            let (x, y) = hits.center_of(hit).unwrap_or_else(|| panic!("no {hit:?}"));
            assert_eq!(hits.at(x, y), Some(hit));
        }
    }

    #[test]
    fn a_slider_click_writes_the_value_at_that_point() {
        let (mut state, procs) = with_config();
        state.open_page(Page::Display);
        let hits = no_facts(&procs, |f| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
            let cr = Context::new(&surface).unwrap();
            render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
        });
        let hit = Hit::Slide("NIGHT_LIGHT_TEMP");
        let (x, y) = hits.center_of(hit).unwrap();
        assert!((hits.along(x, y) - 0.5).abs() < 0.01);
        let r = *state
            .shown
            .iter()
            .find(|r| r.key == "NIGHT_LIGHT_TEMP")
            .unwrap();
        let Edit::Slide { min, max, .. } = edits::edit(&r) else {
            panic!("NIGHT_LIGHT_TEMP is not a slider")
        };
        state.slide("NIGHT_LIGHT_TEMP", hits.along(x, y));
        let now: f64 = state
            .config
            .as_ref()
            .unwrap()
            .value("NIGHT_LIGHT_TEMP")
            .parse()
            .unwrap();
        assert!(
            (now - (min + max) / 2.0).abs() <= (max - min) / 20.0,
            "{now}"
        );
    }

    #[test]
    fn search_results_draw_in_place_of_the_page_and_open_on_click() {
        let (mut state, procs) = with_config();
        for c in "wallpaer".chars() {
            state.press(crate::state::Press::Char(c), 10, &procs);
        }
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
        let cr = Context::new(&surface).unwrap();
        let hits = no_facts(&procs, |f| {
            render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
        });
        assert!(hits.center_of(Hit::End).is_none());
        let (x, y) = hits.center_of(Hit::Found(0)).unwrap();
        let hit = hits.at(x, y).unwrap();
        assert_eq!(hit, Hit::Found(0));
        state.click(hit, &procs);
        assert_eq!(state.tab, Page::Appearance);
    }

    #[test]
    fn a_chosen_process_shows_its_details_and_its_links_land_where_drawn() {
        let (mut state, procs) = sample();
        let firefox = state
            .rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if &*state.groups[*i].name == "Firefox"))
            .unwrap();
        state.click(Hit::Row(firefox), &procs);
        state.click(Hit::Row(firefox), &procs);
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
        let cr = Context::new(&surface).unwrap();
        let draw = |state: &State, details: Option<&Details>| {
            let system = SystemReader::new(
                "/nonexistent".into(),
                std::path::Path::new("/nonexistent"),
                "",
                std::path::Path::new("/nonexistent"),
            );
            let facts = Facts {
                procs: &procs,
                system: &system,
                lines: &Lines::default(),
                spaces: &[],
                service_mem: &[],
                started: None,
                passwd: "",
                details,
            };
            render(&cr, &Look::default(), state, &facts, 1280.0, 820.0, None)
        };
        // the process row lands where it is drawn
        let hits = draw(&state, None);
        let (x, y) = hits.center_of(Hit::Row(firefox + 2)).unwrap();
        state.click(hits.at(x, y).unwrap(), &procs);
        assert_eq!(state.chosen, Some((21, 21)));
        assert!(draw(&state, None).center_of(Hit::Parent).is_none());

        let details = Details {
            pid: 21,
            start: 21,
            user: Some("vy".to_string()),
            threads: Some(31),
            nice: Some(0),
            memory: Some((200 << 20, 10 << 20, 2 << 20)),
            swap: Some(0),
            files: Some((12, 3)),
            command: "/usr/lib/firefox/firefox -contentproc".to_string(),
            exe: Some("/usr/lib/firefox/firefox".to_string()),
            cwd: Some("/home/vy".to_string()),
            unit: Some("app-firefox@1.service".to_string()),
            flatpak: None,
        };
        let hits = draw(&state, Some(&details));
        // the window acts on these: it holds the details they name
        for hit in [Hit::Unit, Hit::CopyCommand, Hit::Lower(0)] {
            let (x, y) = hits.center_of(hit).unwrap();
            assert_eq!(hits.at(x, y), Some(hit));
        }
        let (x, y) = hits.center_of(Hit::Parent).unwrap();
        state.click(hits.at(x, y).unwrap(), &procs);
        assert_eq!(state.chosen, Some((20, 20)));
    }

    #[test]
    fn the_details_table_and_its_chooser_land_where_drawn() {
        let (mut state, procs) = sample();
        state.click(Hit::Table, &procs);
        state.click(Hit::Columns, &procs);
        let hits = no_facts(&procs, |f| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
            let cr = Context::new(&surface).unwrap();
            render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
        });
        assert!(hits.center_of(Hit::Row(1)).is_none());
        for hit in [
            Hit::Table,
            Hit::Column(Detail::Parent),
            Hit::SortTable(Detail::Memory),
            Hit::TableRow(4),
        ] {
            let (x, y) = hits.center_of(hit).unwrap();
            assert_eq!(hits.at(x, y), Some(hit));
        }
    }

    #[test]
    fn context_menu_blocks_background_clicks_and_clamps_inside_window() {
        let (mut state, procs) = sample();
        let firefox = state
            .rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if state.groups[*i].name.as_ref() == "Firefox"))
            .unwrap();
        state.right_click(Some(Hit::Row(firefox)), (1270.0, 810.0), &procs);
        assert!(state.menu.is_some());
        let hits = no_facts(&procs, |f| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
            let cr = Context::new(&surface).unwrap();
            render(&cr, &Look::default(), &state, f, 1280.0, 820.0, None)
        });
        assert_eq!(hits.at(10.0, 10.0), Some(Hit::MenuBackdrop));
        let (mx, my, mw, mh, _) = hits
            .rects
            .iter()
            .find(|r| r.4 == Hit::MenuBg)
            .copied()
            .expect("MenuBg rect");
        assert!(mx + mw <= 1280.0 - 4.0);
        assert!(my + mh <= 820.0 - 4.0);
        assert!(hits.center_of(Hit::Search).is_some());
    }

    #[test]
    fn all_nav_tabs_and_error_banner_fit_at_min_size() {
        for mode in [
            crate::instance::WindowMode::Tasks,
            crate::instance::WindowMode::Settings,
        ] {
            let (mut state, procs) = with_config();
            state.mode = mode;
            state.tab = mode.default_page();
            state.message = Some("Could not change DARK: test error".into());
            let hits = no_facts(&procs, |f| {
                let surface =
                    cairo::ImageSurface::create(cairo::Format::ARgb32, MIN_W as i32, MIN_H as i32)
                        .unwrap();
                let cr = Context::new(&surface).unwrap();
                render(
                    &cr,
                    &Look::default(),
                    &state,
                    f,
                    MIN_W as f64,
                    MIN_H as f64,
                    None,
                )
            });
            for tab in state.mode_pages() {
                let (x, y) = hits
                    .center_of(Hit::Tab(tab))
                    .unwrap_or_else(|| panic!("tab {tab:?} missing at MIN_H in {mode:?}"));
                assert_eq!(hits.at(x, y), Some(Hit::Tab(tab)));
                assert!(y < MIN_H as f64 - 36.0, "tab {tab:?} overlapped banner");
            }
        }
    }

    #[test]
    fn appearance_exposes_surface_colors_and_opacity_and_history_exposes_log_buttons() {
        let (mut state, _procs) = with_config();
        state.open_page(Page::Appearance);
        let keys: Vec<&str> = state
            .shown
            .iter()
            .filter(|r| r.page == Page::Appearance)
            .map(|r| r.key)
            .collect();
        for required in [
            "ACCENT",
            "SURFACE_COLOR",
            "TEXT_COLOR",
            "BORDER_INACTIVE",
            "CANVAS_COLOR",
            "SURFACE_OPACITY",
            "CARD_OPACITY",
        ] {
            assert!(
                keys.contains(&required),
                "missing Appearance key {required}"
            );
        }
        assert!(parse_hex_color("#cc70a9").is_some());
        assert!(parse_hex_color("not-a-color").is_none());

        let (mut tasks_state, procs) = sample();
        tasks_state.open_page(Page::History);
        tasks_state.history = Some(History::default());
        let hits = no_facts(&procs, |f| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
            let cr = Context::new(&surface).unwrap();
            render(&cr, &Look::default(), &tasks_state, f, 1280.0, 820.0, None)
        });
        assert!(hits.center_of(Hit::Run(Act::ExportHistory)).is_some());
        assert!(hits.center_of(Hit::Run(Act::ClearHistory)).is_some());
    }

    #[test]
    fn multi_monitor_display_scrolls_to_settings_and_table_clamps_columns() {
        let (mut state, procs) = with_config();
        state.open_page(Page::Display);
        let snapshot = r#"{"outputs":[
            {"name":"DP-1","mode":[2560,1440],"refresh_mhz":144000,"scale":1.0},
            {"name":"DP-2","mode":[1920,1080],"refresh_mhz":60000,"scale":1.0},
            {"name":"HDMI-A-1","mode":[1920,1080],"refresh_mhz":60000,"scale":1.0}]}"#;
        let wlr = r#"[
            {"name":"DP-1","modes":[{"width":2560,"height":1440,"refresh":144.0},{"width":1920,"height":1080,"refresh":60.0}]},
            {"name":"DP-2","modes":[{"width":1920,"height":1080,"refresh":60.0},{"width":1280,"height":720,"refresh":60.0}]},
            {"name":"HDMI-A-1","modes":[{"width":1920,"height":1080,"refresh":60.0},{"width":1280,"height":720,"refresh":60.0}]}]"#;
        state.screens = crate::screens::parse(snapshot, wlr);
        let header_rows = state.display_header_rows();
        assert!(header_rows >= 9);
        state.scroll = header_rows;
        let hits = no_facts(&procs, |f| {
            let surface =
                cairo::ImageSurface::create(cairo::Format::ARgb32, MIN_W as i32, MIN_H as i32)
                    .unwrap();
            let cr = Context::new(&surface).unwrap();
            render(
                &cr,
                &Look::default(),
                &state,
                f,
                MIN_W as f64,
                MIN_H as f64,
                None,
            )
        });
        assert!(
            hits.center_of(Hit::Slide("NIGHT_LIGHT_TEMP")).is_some(),
            "scrolling past monitors must reveal Display settings"
        );

        // Details table with all columns enabled at MIN_W must keep Name width >= 120px.
        let (mut ts, tprocs) = sample();
        ts.click(Hit::Table, &tprocs);
        ts.columns = Detail::CHOICES.to_vec();
        let thits = no_facts(&tprocs, |f| {
            let surface =
                cairo::ImageSurface::create(cairo::Format::ARgb32, MIN_W as i32, MIN_H as i32)
                    .unwrap();
            let cr = Context::new(&surface).unwrap();
            render(
                &cr,
                &Look::default(),
                &ts,
                f,
                MIN_W as f64,
                MIN_H as f64,
                None,
            )
        });
        let (_, _, name_w, _) = thits.rect_of(Hit::SortTable(Detail::Name)).unwrap();
        assert!(name_w >= 120.0, "Name column shrunk to {name_w}");
    }
}
