//! Draws the window (docs/design/EDGE_DESIGN.md, "One style for every module"): the tabs on the
//! left, then the tab's cards. Returns where each control is, for the pointer.

use crate::apps::{Group, Kind};
use crate::draw::{self, Text, SIZE_BODY, SIZE_NOTE, SIZE_SMALL, SIZE_TITLE};
use crate::history::{self, History, Use};
use crate::lists::{Service, Source, StartItem, Verb};
use crate::look::{Look, Rgba};
use crate::procs::Proc;
use crate::state::{Column, Hit, Row, State, Tab, TABS};
use crate::system::{Lines, Series, SystemReader, LINE};
use cairo::Context;

pub const MIN_W: u32 = 960;
pub const MIN_H: u32 = 620;

const PAD: f64 = 12.0;
const NAV_W: f64 = 180.0;
const ASIDE_W: f64 = 280.0;
const INSET_X: f64 = 18.0;
const INSET_Y: f64 = 16.0;
/// the list tabs' memory or time column, and the bar in it
const MEASURE_W: f64 = 220.0;
const MEASURE_BAR_W: f64 = MEASURE_W - 80.0;
pub const ROW_H: f64 = 42.0;
const BIG: f64 = 22.0;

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

    /// The last minute of a line, newest at the right, `top` at the card's top.
    fn chart(&self, x: f64, y: f64, w: f64, h: f64, series: &Series, top: f32) {
        draw::hline(self.cr, x, y + h, w, self.look.track);
        let n = series.values().count();
        let step = w / (LINE - 1) as f64;
        let mut pen = false;
        self.cr.new_path();
        for (i, v) in series.values().enumerate() {
            let Some(v) = v else {
                pen = false;
                continue;
            };
            let px = x + w - (n - 1 - i) as f64 * step;
            let py = y + h - 1.0 - f64::from(v / top.max(f32::EPSILON)).clamp(0.0, 1.0) * (h - 2.0);
            if pen {
                self.cr.line_to(px, py);
            } else {
                self.cr.move_to(px, py);
            }
            pen = true;
        }
        draw::set(self.cr, self.look.accent);
        self.cr.set_line_width(1.5);
        let _ = self.cr.stroke();
    }
}

fn tab_name(t: Tab) -> &'static str {
    match t {
        Tab::Processes => "Processes",
        Tab::Performance => "Performance",
        Tab::Startup => "Startup",
        Tab::Services => "Services",
        Tab::History => "History",
    }
}

/// The tabs' 16 px line icons, as in the design's mock-up.
fn tab_icon(cr: &Context, t: Tab, x: f64, y: f64, color: Rgba) {
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(16.0 / 24.0, 16.0 / 24.0);
    draw::set(cr, color);
    cr.set_line_width(2.0);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.new_path();
    let line = |points: &[(f64, f64)]| {
        cr.move_to(points[0].0, points[0].1);
        for p in &points[1..] {
            cr.line_to(p.0, p.1);
        }
    };
    match t {
        Tab::Processes => {
            line(&[(4.0, 6.0), (20.0, 6.0)]);
            line(&[(4.0, 12.0), (20.0, 12.0)]);
            line(&[(4.0, 18.0), (14.0, 18.0)]);
        }
        Tab::Performance => line(&[(3.0, 17.0), (8.0, 11.0), (12.0, 15.0), (20.0, 6.0)]),
        Tab::Startup => {
            line(&[(12.0, 3.0), (12.0, 12.0)]);
            cr.new_sub_path();
            cr.arc(12.0, 13.0, 8.0, -0.85, std::f64::consts::PI + 0.85);
        }
        Tab::Services => {
            cr.rectangle(4.0, 5.0, 16.0, 6.0);
            cr.rectangle(4.0, 13.0, 16.0, 6.0);
        }
        Tab::History => {
            line(&[(12.0, 7.0), (12.0, 12.0), (15.0, 14.0)]);
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 9.0, 0.0, 1.5 * std::f64::consts::PI);
        }
    }
    let _ = cr.stroke();
    let _ = cr.restore();
}

fn tab_hint(state: &State, facts: &Facts, tab: Tab) -> (String, bool) {
    match tab {
        Tab::Processes => (facts.procs.len().to_string(), false),
        Tab::Performance => (
            facts
                .system
                .now
                .cpu
                .map_or_else(String::new, |c| format!("{c}%")),
            false,
        ),
        Tab::Startup => (
            state
                .startup
                .as_ref()
                .and_then(|s| s.login)
                .map_or_else(String::new, |s| format!("{s:.1} s")),
            false,
        ),
        Tab::Services => {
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
        Tab::History => (String::new(), false),
    }
}

/// All that a one-second read can change on a list tab: the left column's hints, how long
/// History has counted, and each service's memory as written and as a bar. While it stays the
/// same the window is not drawn again. None on the tabs whose figures move with every read.
pub fn read_view(state: &State, facts: &Facts, now: u64) -> Option<String> {
    if matches!(state.tab, Tab::Processes | Tab::Performance) {
        return None;
    }
    let hints = TABS.map(|t| tab_hint(state, facts, t));
    let counted = (state.tab == Tab::History).then(|| history_hint(state.history.as_ref(), now));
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

fn nav(p: &mut Paint, state: &State, facts: &Facts, height: f64) {
    let look = p.look;
    p.bold(
        PAD + 12.0,
        PAD + 12.0,
        NAV_W,
        SIZE_TITLE,
        look.text,
        "Tasks",
    );
    let mut y = PAD + 50.0;
    for tab in TABS {
        let on = state.tab == tab;
        if on || p.hovered(PAD, y, NAV_W, 36.0) {
            let fill = if on {
                look.box_fill()
            } else {
                look.hover_fill()
            };
            draw::fill_round_rect(p.cr, PAD, y, NAV_W, 36.0, look.corners, fill);
        }
        let color = if on { look.accent_text } else { look.text };
        tab_icon(p.cr, tab, PAD + 12.0, y + 10.0, color);
        p.text(
            PAD + 38.0,
            y + 9.0,
            NAV_W - 40.0,
            SIZE_BODY,
            color,
            tab_name(tab),
        );
        let (hint, alert) = tab_hint(state, facts, tab);
        let hint_color = if alert { look.accent_text } else { look.muted };
        p.right(PAD + NAV_W - 12.0, y + 10.0, SIZE_SMALL, hint_color, &hint);
        p.hits.add(PAD, y, NAV_W, 36.0, Hit::Tab(tab));
        y += 38.0;
    }
    if let Some(m) = &state.message {
        draw::text_wrapped_clipped(
            p.cr,
            (PAD + 12.0, y + 16.0, NAV_W - 24.0, height - y - 28.0),
            SIZE_SMALL,
            look.alert,
            m,
        );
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
    let sorted = match state.sort {
        Column::Name => "sorted by name",
        Column::Cpu => "sorted by CPU",
        Column::Memory => "sorted by memory",
        Column::Gpu => "sorted by GPU",
    };
    p.text(
        x + INSET_X + used + 12.0,
        y + INSET_Y + 3.0,
        160.0,
        SIZE_SMALL,
        look.muted,
        sorted,
    );
    let (sx, sw) = (x + w - INSET_X - 200.0, 200.0);
    draw::stroke_round_rect(p.cr, sx, y + 11.0, sw, 30.0, look.corners, look.edge);
    draw::icon(p.cr, draw::Icon::Search, sx + 10.0, y + 18.0, look.muted);
    let (shown, color) = if state.search.is_empty() {
        ("Search", look.muted)
    } else {
        (state.search.as_str(), look.text)
    };
    p.text(sx + 34.0, y + 17.0, sw - 44.0, SIZE_BODY, color, shown);

    let has_gpu = facts.system.now.gpu.is_some();
    let narrow = w < 560.0;
    let (cw, gap) = if narrow { (84.0, 14.0) } else { (110.0, 20.0) };
    let gpu_w = if has_gpu { 60.0 } else { 0.0 };
    let right = x + w - INSET_X;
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
        let color = if state.sort == column || p.hovered(hx, head_y - 4.0, hw, 22.0) {
            look.text
        } else {
            look.muted
        };
        p.text(hx, head_y, hw, SIZE_SMALL, color, word);
        p.hits.add(hx, head_y - 4.0, hw, 22.0, Hit::Sort(column));
    }

    let top = head_y + 22.0;
    p.hits.page = (((y + h - 8.0 - top) / ROW_H).floor().max(1.0)) as usize;
    if state.rows.is_empty() {
        let none = if state.search.is_empty() {
            "No processes could be read"
        } else {
            "Nothing matches the search"
        };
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
                p.text(name_x, ry + 20.0, w, SIZE_SMALL, look.muted, word);
                continue;
            }
            Row::Group(i) => *i,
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
        let name_w = cpu_x - name_x - gap;
        p.text(name_x, ry + 4.0, name_w, SIZE_BODY, name_color, &g.name);
        p.text(
            name_x,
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
    cy += 10.0;
    p.text(ix, cy, iw, SIZE_SMALL, look.muted, "Processes");
    cy += 22.0;
    let bottom = y + h - 70.0;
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

    let by = y + h - 56.0;
    if state.confirm.is_some() {
        let ask = format!("Kill {}? Unsaved work is lost.", g.name);
        p.text(ix, by - 22.0, iw, SIZE_SMALL, look.alert, &ask);
        let cancel = quiet("Cancel", look.muted);
        p.button(ix, by + 6.0, Side::Left, cancel, Hit::Cancel);
        let kill = strong("Kill", look.alert);
        p.button(right, by + 6.0, Side::Right, kill, Hit::ConfirmKill);
        return;
    }
    if g.own {
        let folder = quiet("Open folder", look.muted);
        let w = p.button(ix, by, Side::Left, folder, Hit::OpenFolder);
        if State::may_end(g) {
            let kill = quiet("Kill", look.muted);
            p.button(ix + w + 20.0, by, Side::Left, kill, Hit::Kill);
            let end = strong("End task", look.accent_text);
            p.button(right, by, Side::Right, end, Hit::End);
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
            stats.push(stat("VRAM", bytes(v), part));
        }
        if let Some(t) = g.temp_c {
            stats.push(stat("Temp", format!("{t} °C"), Some(f64::from(t) / 100.0)));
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
    let ch = 252.0;
    for (n, d) in devices(state, facts).iter().enumerate() {
        let cx = x + (n % 2) as f64 * (cw + PAD);
        let cy = PAD + (n / 2) as f64 * (ch + PAD);
        p.card(cx, cy, cw, ch);
        p.title(cx, cy, cw, d.name, &d.hint);
        let (ix, iw) = (cx + INSET_X, cw - 2.0 * INSET_X);
        p.chart(ix, cy + 46.0, iw, 90.0, d.series, d.top);
        let sw = (iw - 24.0) / 3.0;
        for (i, s) in d.stats.iter().enumerate() {
            let sx = ix + i as f64 * (sw + 12.0);
            p.text(sx, cy + 148.0, sw, SIZE_NOTE, look.muted, &s.name);
            p.bold(sx, cy + 163.0, sw, BIG, look.text, &s.value);
            if let Some(part) = s.part {
                draw::bar(p.cr, look, sx, cy + 198.0, sw, part, look.accent);
            }
        }
        draw::text_wrapped_clipped(
            p.cr,
            (ix, cy + 214.0, iw, 34.0),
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
        Tab::Services => (
            "Services",
            "what runs without a window".to_string(),
            state.services.is_some(),
            "No services",
        ),
        Tab::History => (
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
    p.title(x, y, w, title, &hint);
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
            Tab::Services => {
                let Some(list) = &state.services else { break };
                let mem = facts.service_mem.get(i).copied().flatten();
                service_entry(i, &list[i], mem, largest)
            }
            Tab::History => {
                let Some(h) = &state.history else { break };
                history_entry(&h.apps[i], most_cpu)
            }
            _ => {
                let Some(s) = &state.startup else { break };
                startup_entry(i, &s.items[i], longest)
            }
        };
        let ry = top + n as f64 * ROW_H;
        if p.hovered(x + 8.0, ry, w - 16.0, ROW_H - 2.0) {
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
        let note_color = if e.alert {
            look.accent_text
        } else {
            look.muted
        };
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
        let h = height - 2.0 * PAD;
        match state.tab {
            Tab::Processes => {
                let list_w = w - ASIDE_W - PAD;
                process_list(&mut p, state, facts, x, list_w, h);
                aside(&mut p, state, facts, x + list_w + PAD, h);
            }
            Tab::Performance => performance(&mut p, state, facts, x, w),
            Tab::Startup | Tab::Services | Tab::History => {
                entry_list(&mut p, state, facts, x, w, h)
            }
        }
        p.hits
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lists::Startup;
    use crate::state::tests::sample;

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
        };
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 820).unwrap();
        let cr = Context::new(&surface).unwrap();
        let look = Look::default();
        let hits = render(&cr, &look, &state, &facts, 1280.0, 820.0, None);
        let (x, y) = hits.center_of(Hit::End).unwrap();
        assert_eq!(hits.at(x, y), Some(Hit::End));
        assert!(hits.center_of(Hit::Tab(Tab::Services)).is_some());

        state.tab = Tab::Startup;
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
        state.tab = Tab::Performance;
        render(&cr, &look, &state, &facts, 960.0, 620.0, None);
        state.tab = Tab::History;
        state.history = Some(History {
            apps: vec![Use {
                name: "Firefox".into(),
                cpu_s: 7200,
                gpu_s: 0,
            }],
            since: Some(0),
        });
        let hits = render(&cr, &look, &state, &facts, 960.0, 620.0, None);
        assert!(hits.center_of(Hit::Tab(Tab::History)).is_some());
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
        };
        state.tab = Tab::History;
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
            };
            read_view(state, &facts, 0)
        };
        let mb = 1024 * 1024;
        assert_eq!(view(&state, &procs, &[]), None);
        state.tab = Tab::Performance;
        assert_eq!(view(&state, &procs, &[]), None);
        state.tab = Tab::Services;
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
}
