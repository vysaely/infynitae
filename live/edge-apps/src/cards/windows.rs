//! Open windows and saved places card (`windows/list`). Reads live toplevels from `cx.windows`
//! (populated by the Wayland core via `wlr-foreign-toplevel`) and `PLACE_<NAME>` entries from the
//! `"config"` source, filters both via `Event::Text`, and emits `Action::Focus`,
//! `Action::CloseWindow`, `Action::Run` (for places), and `Action::ClosePanel`.

use crate::app::app_matches_window_id;
use crate::app::App;
use crate::card::{Action, Button, Card, Cx, Data, Event, Hits, Rect, Source, Status, Window};
use crate::draw::{self, Text};
use crate::provider::{CardKind, Claim, Listed, Provider, Size};
use crate::ui;
use cairo::Context;
use infynitae_settings::config::ConfigData;
use std::any::Any;
use std::cell::Cell;
use std::path::PathBuf;

const ROW_H: f64 = 44.0;
const EMPTY_H: f64 = 26.0;
const ICON_SZ: f64 = 28.0;
const CLOSE_SZ: f64 = 24.0;
const SLOT_GUTTER_W: f64 = 16.0;
const DRAG_THRESHOLD: f64 = 6.0;
const MAX_ROWS_S: usize = 4;
const MAX_ROWS_M: usize = 6;
const MAX_ROWS_L: usize = 12;

/// Provider for the open windows list (`windows/list`).
pub struct Windows;

const KINDS: [CardKind; 1] = [CardKind {
    id: "list",
    title: "Windows",
    about: "Switch windows or jump to saved places.",
    sizes: &[Size::M, Size::L],
    default: Size::M,
    half: false,
    sources: &["config"],
}];

impl Provider for Windows {
    fn id(&self) -> &'static str {
        "windows"
    }

    fn name(&self) -> &'static str {
        "Windows"
    }

    fn claims(&self) -> &'static [Claim] {
        &[]
    }

    fn listed(&self) -> Listed {
        Listed::Always
    }

    fn cards(&self) -> &'static [CardKind] {
        &KINDS
    }

    fn card(&self, kind: &str, argument: Option<&str>) -> Option<Box<dyn Card>> {
        if kind == "list" && argument.is_none() {
            Some(Box::new(WindowsCard::default()))
        } else {
            None
        }
    }

    fn source(&self, key: &str) -> Option<Box<dyn Source>> {
        (key == "config").then(|| Box::new(ConfigSource::system()) as Box<dyn Source>)
    }
}

/// The config files and PATH, read off the UI thread, once each time the panel opens.
pub struct ConfigSource {
    pub config: PathBuf,
    pub defaults: PathBuf,
    pub path: String,
}

impl ConfigSource {
    pub fn system() -> ConfigSource {
        ConfigSource {
            config: crate::config::config_path().unwrap_or_default(),
            defaults: crate::paths::home()
                .map(|h| crate::paths::checkout_dir(&h).join("config/config"))
                .unwrap_or_default(),
            path: std::env::var("PATH").unwrap_or_default(),
        }
    }
}

impl Source for ConfigSource {
    fn fetch(&mut self) -> Data {
        Box::new(ConfigData::read(&self.config, &self.defaults, &self.path))
    }

    fn every(&self) -> Option<std::time::Duration> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    name: String,
    x: String,
    y: String,
    zoom: String,
    chord: Option<String>,
}

enum ListItem<'a> {
    Window(&'a Window, &'a str, Option<u8>),
    Place(&'a Place),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DragState {
    from: usize,
    win_id: u64,
    start_y: f64,
    target: usize,
    dragging: bool,
}

/// Interactive open windows and saved places list card.
#[derive(Default)]
pub struct WindowsCard {
    scroll: usize,
    scroll_accum: f64,
    filter: String,
    places: Vec<Place>,
    body_y: Cell<Option<f64>>,
    drag: Option<DragState>,
}

fn parse_place(key: &str, val: &str) -> Option<Place> {
    let raw_name = key.strip_prefix("PLACE_")?;
    if raw_name.is_empty()
        || !raw_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let mut tokens = val.split_whitespace();
    let coords = tokens.next()?;
    let mut parts = coords.split(',');
    let parse_f = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
    let x = parse_f(parts.next()?)?;
    let y = parse_f(parts.next()?)?;
    let zoom = parse_f(parts.next()?).filter(|z| *z > 0.0)?;
    if parts.next().is_some() {
        return None;
    }
    let norm = |v: f64| (if v == 0.0 { 0.0 } else { v }).to_string();
    let rest: Vec<&str> = tokens.collect();
    Some(Place {
        name: raw_name.to_ascii_lowercase(),
        x: norm(x),
        y: norm(y),
        zoom: norm(zoom),
        chord: (!rest.is_empty()).then(|| rest.join(" ")),
    })
}

fn parse_places(cfg: &ConfigData) -> Vec<Place> {
    let mut places: Vec<Place> = cfg
        .now
        .iter()
        .filter_map(|(k, v)| parse_place(k, v))
        .collect();
    places.sort_by(|a, b| a.name.cmp(&b.name));
    places
}

fn place_matches_filter(place: &Place, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let name_low = place.name.to_lowercase();
    let chord_low = place.chord.as_deref().unwrap_or("").to_lowercase();
    let matches = |s: &str| {
        s.split_whitespace()
            .all(|word| name_low.contains(word) || chord_low.contains(word))
    };
    matches(&q)
        || infynitae_ui::search::cyrillic_to_latin(&q)
            .as_deref()
            .is_some_and(matches)
}

fn max_rows(size: Size) -> usize {
    match size {
        Size::S => MAX_ROWS_S,
        Size::M => MAX_ROWS_M,
        Size::L => MAX_ROWS_L,
    }
}

fn hit_row(idx: usize) -> u32 {
    (idx as u32).saturating_mul(2).saturating_add(1)
}

fn hit_close(idx: usize) -> u32 {
    (idx as u32).saturating_mul(2).saturating_add(2)
}

fn decode_hit(hit: u32) -> Option<(usize, bool)> {
    if hit == 0 {
        return None;
    }
    let zero_based = hit - 1;
    let idx = (zero_based / 2) as usize;
    let is_close = zero_based % 2 == 1;
    Some((idx, is_close))
}

pub(crate) fn resolve_app_name<'a>(apps: &'a [App], win: &'a Window) -> &'a str {
    apps.iter()
        .find(|a| app_matches_window_id(a, &win.app_id))
        .map(|a| a.name.as_str())
        .filter(|n| !n.is_empty())
        .unwrap_or(win.app_id.as_str())
}

fn matches_filter(win: &Window, app_name: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let title_low = win.title.to_lowercase();
    let app_low = app_name.to_lowercase();
    let id_low = win.app_id.to_lowercase();
    let matches = |s: &str| {
        s.split_whitespace()
            .all(|word| title_low.contains(word) || app_low.contains(word) || id_low.contains(word))
    };
    matches(&q)
        || infynitae_ui::search::cyrillic_to_latin(&q)
            .as_deref()
            .is_some_and(matches)
}

fn window_slot_numbers(windows: &[Window]) -> Vec<Option<u8>> {
    let mut next: u8 = 1;
    windows
        .iter()
        .map(|w| {
            if !w.minimized && next <= 9 {
                let slot = next;
                next += 1;
                Some(slot)
            } else {
                None
            }
        })
        .collect()
}

fn filtered_items<'a>(cx: &'a Cx, places: &'a [Place], query: &str) -> Vec<ListItem<'a>> {
    let slots = window_slot_numbers(cx.windows);
    let mut items: Vec<ListItem<'a>> = cx
        .windows
        .iter()
        .zip(slots)
        .filter_map(|(win, slot)| {
            let app_name = resolve_app_name(cx.apps, win);
            matches_filter(win, app_name, query).then_some(ListItem::Window(win, app_name, slot))
        })
        .collect();
    for place in places {
        if place_matches_filter(place, query) {
            items.push(ListItem::Place(place));
        }
    }
    items
}

fn activate_item(item: &ListItem<'_>, out: &mut Vec<Action>) {
    match item {
        ListItem::Window(win, _, _) => {
            out.push(Action::Focus(win.id));
            out.push(Action::ClosePanel);
        }
        ListItem::Place(place) => {
            out.push(Action::Run(format!(
                "infynitae msg navigate {} {} {} >/dev/null 2>&1",
                place.x, place.y, place.zoom
            )));
            out.push(Action::ClosePanel);
        }
    }
}

fn draw_row_labels(
    cr: &Context,
    th: &crate::theme::Theme,
    area: Rect,
    title: &str,
    subtitle: &str,
    bold: bool,
) {
    let (tx, ry, max_w, rh) = area;
    if !subtitle.is_empty() {
        let ty = ry + (rh - 32.0) / 2.0;
        draw::text_max(
            cr,
            tx,
            ty,
            max_w,
            &Text {
                size: 13.0,
                bold,
                color: th.text,
                text: title,
            },
        );
        draw::text_max(
            cr,
            tx,
            ty + 17.0,
            max_w,
            &Text {
                size: 11.0,
                bold: false,
                color: th.muted,
                text: subtitle,
            },
        );
    } else {
        let t = Text {
            size: 13.0,
            bold,
            color: th.text,
            text: title,
        };
        let (_, lh) = draw::measure(cr, &t);
        draw::text_max(cr, tx, ry + (rh - lh) / 2.0, max_w, &t);
    }
}

fn draw_close_mark(cr: &Context, xr: Rect, color: crate::theme::Rgba) {
    let cx = xr.0 + xr.2 / 2.0;
    let cy = xr.1 + xr.3 / 2.0;
    let d = 4.0;
    draw::set(cr, color);
    cr.set_line_width(1.5);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.move_to(cx - d, cy - d);
    cr.line_to(cx + d, cy + d);
    let _ = cr.stroke();
    cr.move_to(cx + d, cy - d);
    cr.line_to(cx - d, cy + d);
    let _ = cr.stroke();
}

impl Card for WindowsCard {
    fn panel_closed(&mut self) {
        self.drag = None;
    }

    fn apply(&mut self, key: &str, data: &dyn Any) -> bool {
        if key != "config" {
            return false;
        }
        let Some(cfg) = data.downcast_ref::<ConfigData>() else {
            return false;
        };
        let next = parse_places(cfg);
        if next == self.places {
            return false;
        }
        self.places = next;
        self.scroll = 0;
        true
    }

    fn status(&self, _cx: &Cx) -> Status {
        Status::Ready
    }

    fn height(&self, cx: &Cx, _width: f64) -> f64 {
        let count = filtered_items(cx, &self.places, &self.filter).len();
        if count == 0 {
            EMPTY_H
        } else {
            count.min(max_rows(cx.size)) as f64 * ROW_H
        }
    }

    fn draw(&self, cr: &Context, cx: &Cx, body: Rect, hits: &mut Hits) {
        self.body_y.set(Some(body.1));
        let th = cx.theme;
        let filtered = filtered_items(cx, &self.places, &self.filter);
        if filtered.is_empty() {
            let msg = if cx.windows.is_empty() || self.filter.trim().is_empty() {
                "No open windows"
            } else if self.places.is_empty() {
                "No matching windows"
            } else {
                "No matching windows or places"
            };
            draw::text(
                cr,
                body.0 + 8.0,
                body.1 + 3.0,
                &Text {
                    size: 13.0,
                    bold: false,
                    color: th.muted,
                    text: msg,
                },
            );
            return;
        }

        let max_vis = max_rows(cx.size);
        let max_scroll = filtered.len().saturating_sub(max_vis);
        let start = self.scroll.min(max_scroll);
        let end = (start + max_vis).min(filtered.len());
        let show_slots = cx.windows.iter().any(|w| !w.minimized);
        let active_drag = self.drag.filter(|d| d.dragging && self.filter.is_empty());

        for (slot, idx) in (start..end).enumerate() {
            let r = (body.0, body.1 + slot as f64 * ROW_H, body.2, ROW_H);
            let row_id = hit_row(idx);
            let ix = if show_slots {
                r.0 + 7.0 + SLOT_GUTTER_W
            } else {
                r.0 + 9.0
            };
            let iy = r.1 + (r.3 - ICON_SZ) / 2.0;
            let tx = ix + ICON_SZ + 10.0;

            match &filtered[idx] {
                ListItem::Window(win, app_name, slot_num) => {
                    let xr = (
                        r.0 + r.2 - CLOSE_SZ - 4.0,
                        r.1 + (r.3 - CLOSE_SZ) / 2.0,
                        CLOSE_SZ,
                        CLOSE_SZ,
                    );
                    // Register the row hit first so the close mark sits on top inside the row.
                    let close_id = hit_close(idx);
                    let row_lit = hits.add(row_id, r) || hits.selected(row_id);
                    let close_lit = hits.add_pointer_only(close_id, xr) || hits.selected(close_id);
                    let is_dragged = active_drag.is_some_and(|d| d.win_id == win.id);
                    let hovered = active_drag.is_none() && (row_lit || close_lit);
                    if hovered || is_dragged {
                        ui::light(cr, cx, r);
                    }

                    if win.focused {
                        draw::round_rect(cr, r.0 + 2.0, r.1 + 8.0, 3.0, r.3 - 16.0, 1.5);
                        draw::set(cr, th.accent);
                        let _ = cr.fill();
                    }

                    if let Some(num) = slot_num {
                        let label = num.to_string();
                        let t = Text {
                            size: 11.0,
                            bold: win.focused || is_dragged,
                            color: if win.focused || is_dragged {
                                th.accent
                            } else {
                                th.muted
                            },
                            text: &label,
                        };
                        let (lw, lh) = draw::measure(cr, &t);
                        draw::text(
                            cr,
                            r.0 + 6.0 + (SLOT_GUTTER_W - lw) / 2.0,
                            r.1 + (r.3 - lh) / 2.0,
                            &t,
                        );
                    }

                    let tile_label = if !app_name.is_empty() {
                        app_name
                    } else {
                        win.title.as_str()
                    };
                    // the app's icon; a window with no entry tries its app id as an icon name
                    let icon = cx
                        .apps
                        .iter()
                        .find(|a| crate::app::app_matches_window_id(a, &win.app_id))
                        .map_or(win.app_id.as_str(), |a| a.icon.as_str());
                    crate::icons::draw_app_icon(cr, cx, icon, tile_label, ix, iy, ICON_SZ);

                    let right_edge = if hovered { xr.0 - 4.0 } else { r.0 + r.2 - 8.0 };
                    let max_w = (right_edge - tx).max(20.0);
                    let title = if !win.title.is_empty() {
                        win.title.as_str()
                    } else if !app_name.is_empty() {
                        app_name
                    } else {
                        "Window"
                    };
                    draw_row_labels(cr, th, (tx, r.1, max_w, r.3), title, app_name, win.focused);

                    if hovered {
                        if close_lit {
                            ui::light(cr, cx, xr);
                        }
                        draw_close_mark(cr, xr, if close_lit { th.text } else { th.muted });
                    }
                }
                ListItem::Place(place) => {
                    if active_drag.is_none() && (hits.add(row_id, r) || hits.selected(row_id)) {
                        ui::light(cr, cx, r);
                    } else if active_drag.is_some() {
                        let _ = hits.add(row_id, r);
                    }
                    crate::icons::draw_app_icon(cr, cx, "", &place.name, ix, iy, ICON_SZ);
                    let max_w = (r.0 + r.2 - 8.0 - tx).max(20.0);
                    let subtitle = match &place.chord {
                        Some(chord) => format!("Place — {chord}"),
                        None => "Place".to_string(),
                    };
                    draw_row_labels(cr, th, (tx, r.1, max_w, r.3), &place.name, &subtitle, false);
                }
            }
        }
        if let Some(drag) = active_drag {
            if let Some(from_now) = cx.windows.iter().position(|w| w.id == drag.win_id) {
                if drag.target != from_now && drag.target >= start && drag.target < end {
                    let target_vis = drag.target - start;
                    let line_y = if drag.target < from_now {
                        body.1 + target_vis as f64 * ROW_H
                    } else {
                        body.1 + (target_vis + 1) as f64 * ROW_H - 2.0
                    };
                    draw::round_rect(cr, body.0 + 6.0, line_y, (body.2 - 12.0).max(8.0), 2.0, 1.0);
                    draw::set(cr, th.accent);
                    let _ = cr.fill();
                }
            }
        }
        ui::scrollbar(
            cr,
            cx,
            body,
            filtered.len() as f64 * ROW_H,
            start as f64 * ROW_H,
        );
    }

    fn event(&mut self, ev: &Event, cx: &Cx, out: &mut Vec<Action>) -> bool {
        match ev {
            Event::Text(q) => {
                if self.filter == *q {
                    return false;
                }
                self.filter = (*q).to_string();
                self.scroll = 0;
                self.drag = None;
                true
            }
            Event::Scroll { dy, notches, .. } => {
                let total = filtered_items(cx, &self.places, &self.filter).len();
                let max_scroll = total.saturating_sub(max_rows(cx.size));
                crate::card::scroll_rows(
                    &mut self.scroll,
                    &mut self.scroll_accum,
                    max_scroll,
                    *dy,
                    *notches,
                )
            }
            Event::Delete { hit } => {
                let Some((idx, _)) = decode_hit(*hit) else {
                    return false;
                };
                let filtered = filtered_items(cx, &self.places, &self.filter);
                let Some(ListItem::Window(win, _, _)) = filtered.get(idx) else {
                    return false;
                };
                out.push(Action::CloseWindow(win.id));
                true
            }
            Event::Press { hit, button, at } => {
                let Some((idx, is_close)) = decode_hit(*hit) else {
                    return false;
                };
                let filtered = filtered_items(cx, &self.places, &self.filter);
                let Some(item) = filtered.get(idx) else {
                    return false;
                };
                if *button == Button::Right {
                    if let ListItem::Window(win, _, _) = item {
                        out.push(Action::OpenWindowMenu {
                            id: win.id,
                            at: (at.0.round() as i32, at.1.round() as i32),
                        });
                        return true;
                    }
                    return false;
                }
                if *button != Button::Left {
                    return false;
                }
                match item {
                    ListItem::Window(win, _, _) if is_close => {
                        self.drag = None;
                        out.push(Action::CloseWindow(win.id));
                    }
                    ListItem::Place(_) if is_close => return false,
                    ListItem::Window(win, _, _)
                        if self.filter.is_empty() && cx.windows.len() > 1 =>
                    {
                        self.drag = Some(DragState {
                            from: idx,
                            win_id: win.id,
                            start_y: at.1,
                            target: idx,
                            dragging: false,
                        });
                    }
                    item => {
                        self.drag = None;
                        activate_item(item, out);
                    }
                }
                true
            }
            Event::Drag { at, .. } => {
                if !self.filter.is_empty() {
                    return self.drag.take().is_some();
                }
                let Some(mut d) = self.drag else {
                    return false;
                };
                if cx.windows.len() <= 1 {
                    self.drag = None;
                    return true;
                }
                let was_dragging = d.dragging;
                if !d.dragging {
                    if (at.1 - d.start_y).abs() < DRAG_THRESHOLD {
                        return false;
                    }
                    d.dragging = true;
                }
                let max_idx = cx.windows.len() - 1;
                let next_target = match self.body_y.get() {
                    Some(by) => {
                        let max_vis = max_rows(cx.size);
                        let max_scroll = filtered_items(cx, &self.places, &self.filter)
                            .len()
                            .saturating_sub(max_vis);
                        let start = self.scroll.min(max_scroll);
                        // `clamp` panics when min > max: keep the visible range inside the
                        // window list even after a scroll or a close during the drag
                        let lo = start.min(max_idx);
                        let hi = (start + max_vis)
                            .min(cx.windows.len())
                            .saturating_sub(1)
                            .max(lo);
                        let vis_row = ((at.1 - by) / ROW_H).floor() as isize;
                        (start as isize + vis_row).clamp(lo as isize, hi as isize) as usize
                    }
                    None => {
                        let delta = ((at.1 - d.start_y) / ROW_H).round() as isize;
                        (d.from as isize + delta).clamp(0, max_idx as isize) as usize
                    }
                };
                let changed = !was_dragging || next_target != d.target;
                d.target = next_target;
                self.drag = Some(d);
                changed
            }
            Event::Release { .. } => {
                let Some(d) = self.drag.take() else {
                    return false;
                };
                if d.dragging {
                    if self.filter.is_empty() {
                        if let Some(from) = cx.windows.iter().position(|w| w.id == d.win_id) {
                            let to = d.target.min(cx.windows.len().saturating_sub(1));
                            if from != to {
                                out.push(Action::ReorderWindow { from, to });
                            }
                        }
                    }
                    return true;
                }
                if cx.windows.iter().any(|w| w.id == d.win_id) {
                    out.push(Action::Focus(d.win_id));
                    out.push(Action::ClosePanel);
                }
                true
            }
            Event::Cancel { .. } => self.drag.take().is_some(),
            // typed a name, then Enter: the first window or place that matches
            Event::Enter => {
                if self.filter.is_empty() {
                    return false;
                }
                let filtered = filtered_items(cx, &self.places, &self.filter);
                let Some(first) = filtered.first() else {
                    return false;
                };
                activate_item(first, out);
                true
            }
            Event::Step { .. } => false,
        }
    }

    fn scroll_edge(&mut self, cx: &Cx, hit: u32, dir: i32) -> Option<u32> {
        let (idx, _) = decode_hit(hit)?;
        let filtered = filtered_items(cx, &self.places, &self.filter);
        let max_vis = max_rows(cx.size);
        let max_scroll = filtered.len().saturating_sub(max_vis);
        if max_scroll == 0 {
            return None;
        }
        if dir > 0 && idx + 1 < filtered.len() && self.scroll < max_scroll {
            let next = idx + 1;
            self.scroll = (next + 1).saturating_sub(max_vis).min(max_scroll);
            Some(hit_row(next))
        } else if dir < 0 && idx > 0 && self.scroll > 0 {
            let prev = idx - 1;
            self.scroll = self.scroll.min(prev);
            Some(hit_row(prev))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::{Button, Rect};
    use crate::config::Config;
    use crate::provider::providers;
    use crate::theme::Theme;

    fn test_app(id: &str, name: &str, wm_class: Option<&str>, exec: &str) -> App {
        App {
            id: id.into(),
            name: name.into(),
            icon: id.into(),
            exec: exec.into(),
            categories: Vec::new(),
            wm_class: wm_class.map(str::to_string),
            terminal: false,
        }
    }

    fn test_win(id: u64, title: &str, app_id: &str, focused: bool) -> Window {
        Window {
            id,
            title: title.into(),
            app_id: app_id.into(),
            focused,
            minimized: false,
        }
    }

    fn test_theme() -> Theme {
        Theme::from_config(&Config::from_text(""))
    }

    fn make_cx<'a>(size: Size, apps: &'a [App], windows: &'a [Window], theme: &'a Theme) -> Cx<'a> {
        let mut cx = crate::cards::settings::tests::test_cx(theme);
        cx.size = size;
        cx.apps = apps;
        cx.windows = windows;
        cx
    }

    fn draw_card(card: &WindowsCard, cx: &Cx, pointer: Option<(f64, f64)>) -> (f64, Hits) {
        let h = card.height(cx, 360.0);
        let surf =
            cairo::ImageSurface::create(cairo::Format::ARgb32, 360, (h as i32).max(1)).unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        let mut hits = Hits::new(pointer, None);
        card.draw(&cr, cx, (0.0, 0.0, 360.0, h), &mut hits);
        (h, hits)
    }

    #[test]
    fn provider_metadata_and_registration() {
        let p = &Windows;
        assert_eq!(p.id(), "windows");
        assert_eq!(p.name(), "Windows");
        assert_eq!(p.listed(), Listed::Always);
        assert!(p.claims().is_empty());
        assert!(p.source("any").is_none());
        assert!(p.source("config").is_some());

        assert_eq!(p.cards().len(), 1);
        let kind = &p.cards()[0];
        assert_eq!(kind.id, "list");
        assert_eq!(kind.sizes, &[Size::M, Size::L]);
        assert_eq!(kind.default, Size::M);
        assert!(!kind.half);
        assert_eq!(kind.sources, &["config"]);

        assert!(p.card("list", None).is_some());
        assert!(p.card("list", Some("arg")).is_none());
        assert!(p.card("other", None).is_none());

        let all = providers();
        assert!(
            all.iter().any(|x| x.id() == "windows"),
            "windows must be registered"
        );
    }

    #[test]
    fn apply_and_status() {
        let th = test_theme();
        let cx = make_cx(Size::M, &[], &[], &th);
        let mut c = Windows.card("list", None).unwrap();
        assert_eq!(c.status(&cx), Status::Ready);
        assert!(!c.apply("anything", &() as &dyn Any));
        assert_eq!(c.status(&cx), Status::Ready);
    }

    #[test]
    fn resolves_app_name_by_id_wm_class_exec_or_raw() {
        let apps = [
            test_app(
                "org.mozilla.firefox",
                "Firefox",
                Some("firefox-bin"),
                "firefox %u",
            ),
            test_app("foot", "Foot Terminal", None, "/usr/bin/foot"),
        ];
        let w_wm = test_win(1, "Docs", "firefox-bin", true);
        let w_exec = test_win(2, "~", "foot", false);
        let w_raw = test_win(3, "Custom", "com.example.App", false);

        assert_eq!(resolve_app_name(&apps, &w_wm), "Firefox");
        assert_eq!(resolve_app_name(&apps, &w_exec), "Foot Terminal");
        assert_eq!(resolve_app_name(&apps, &w_raw), "com.example.App");
    }

    #[test]
    fn empty_state_height_and_no_hits() {
        let th = test_theme();
        let cx = make_cx(Size::M, &[], &[], &th);
        let c = WindowsCard::default();
        let (h, hits) = draw_card(&c, &cx, None);
        assert_eq!(h, EMPTY_H);
        assert!(hits.list.is_empty());
    }

    #[test]
    fn height_matches_drawn_rows_for_m_and_l() {
        let th = test_theme();
        let windows: Vec<Window> = (1..=15)
            .map(|i| test_win(i, &format!("Window {i}"), "term", i == 1))
            .collect();

        let c = WindowsCard::default();
        let cx_m = make_cx(Size::M, &[], &windows, &th);
        let (hm, hits_m) = draw_card(&c, &cx_m, None);
        assert_eq!(hm, MAX_ROWS_M as f64 * ROW_H);
        assert_eq!(hits_m.list.len(), MAX_ROWS_M * 2);
        for (_, r) in &hits_m.list {
            assert!(r.1 >= 0.0 && r.1 + r.3 <= hm);
        }

        let cx_l = make_cx(Size::L, &[], &windows, &th);
        let (hl, hits_l) = draw_card(&c, &cx_l, None);
        assert_eq!(hl, MAX_ROWS_L as f64 * ROW_H);
        assert_eq!(hits_l.list.len(), MAX_ROWS_L * 2);
        for (_, r) in &hits_l.list {
            assert!(r.1 >= 0.0 && r.1 + r.3 <= hl);
        }

        // Fewer windows than max_rows shrinks to fit.
        let cx_few = make_cx(Size::M, &[], &windows[..2], &th);
        let (hf, hits_f) = draw_card(&c, &cx_few, None);
        assert_eq!(hf, 2.0 * ROW_H);
        assert_eq!(hits_f.list.len(), 4);
        assert!(hits_f
            .list
            .iter()
            .all(|(_, r)| r.1 >= 0.0 && r.1 + r.3 <= hf));
        assert_eq!(
            hits_f
                .list
                .iter()
                .filter(|(id, _)| *id % 2 == 1)
                .map(|(_, r)| r.1 + r.3)
                .next_back(),
            Some(hf)
        );
    }

    #[test]
    fn focus_and_close_hits_and_actions() {
        let th = test_theme();
        let apps = [test_app("org.mozilla.firefox", "Firefox", None, "firefox")];
        let windows = [
            test_win(10, "Cargo Docs", "firefox", true),
            test_win(20, "Notes", "mousepad", false),
        ];
        let cx = make_cx(Size::M, &apps, &windows, &th);
        let mut c = WindowsCard::default();

        // Draw to inspect exact hit rects for row 1 (second window, id 20).
        let (_, hits) = draw_card(&c, &cx, None);
        let row1_rect: Rect = hits
            .list
            .iter()
            .find(|(id, _)| *id == hit_row(1))
            .unwrap()
            .1;
        let close1_rect: Rect = hits
            .list
            .iter()
            .find(|(id, _)| *id == hit_close(1))
            .unwrap()
            .1;

        // Clicking left side of row 1 hits row_hit (focus + close panel).
        let row_pt = (row1_rect.0 + 40.0, row1_rect.1 + ROW_H / 2.0);
        let (_, row_hits) = draw_card(&c, &cx, Some(row_pt));
        let row_hit_id = row_hits.top_at(row_pt).unwrap();
        assert_eq!(row_hit_id, hit_row(1));
        let mut out = Vec::new();
        assert!(c.event(
            &Event::Press {
                hit: row_hit_id,
                button: Button::Left,
                at: row_pt,
            },
            &cx,
            &mut out
        ));
        assert!(
            out.is_empty(),
            "press waits for release to distinguish click from drag"
        );
        assert!(c.event(&Event::Release { hit: row_hit_id }, &cx, &mut out));
        assert_eq!(out, vec![Action::Focus(20), Action::ClosePanel]);

        // Clicking inside close mark hits close_hit on top of row_hit (CloseWindow only).
        let close_pt = (
            close1_rect.0 + close1_rect.2 / 2.0,
            close1_rect.1 + close1_rect.3 / 2.0,
        );
        let (_, close_hits) = draw_card(&c, &cx, Some(close_pt));
        let close_hit_id = close_hits.top_at(close_pt).unwrap();
        assert_eq!(close_hit_id, hit_close(1));
        out.clear();
        assert!(c.event(
            &Event::Press {
                hit: close_hit_id,
                button: Button::Left,
                at: close_pt,
            },
            &cx,
            &mut out
        ));
        assert_eq!(out, vec![Action::CloseWindow(20)]);

        // Right click opens the window menu at the pointer.
        out.clear();
        assert!(c.event(
            &Event::Press {
                hit: row_hit_id,
                button: Button::Right,
                at: row_pt,
            },
            &cx,
            &mut out
        ));
        assert_eq!(
            out,
            vec![Action::OpenWindowMenu {
                id: 20,
                at: (row_pt.0.round() as i32, row_pt.1.round() as i32),
            }]
        );
    }

    #[test]
    fn text_filter_by_title_and_app_name_and_empty_match() {
        let th = test_theme();
        let apps = [
            test_app("org.mozilla.firefox", "Firefox", None, "firefox"),
            test_app("Alacritty", "Alacritty", None, "alacritty"),
        ];
        let windows = [
            test_win(1, "Crate docs", "org.mozilla.firefox", false),
            test_win(2, "shell", "Alacritty", true),
            test_win(3, "README", "raw.editor", false),
        ];
        let cx = make_cx(Size::M, &apps, &windows, &th);
        let mut c = WindowsCard::default();
        let mut out = Vec::new();

        // Filter by app name ("fire").
        assert!(c.event(&Event::Text("fire"), &cx, &mut out));
        assert!(!c.event(&Event::Text("fire"), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), ROW_H);
        let (_, hits) = draw_card(&c, &cx, None);
        assert_eq!(hits.list.len(), 2);
        c.event(
            &Event::Press {
                hit: hit_row(0),
                button: Button::Left,
                at: (10.0, 10.0),
            },
            &cx,
            &mut out,
        );
        assert_eq!(out, vec![Action::Focus(1), Action::ClosePanel]);

        // Multi-word filter across title + app name ("alac shell").
        assert!(c.event(&Event::Text("alac shell"), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), ROW_H);
        out.clear();
        c.event(
            &Event::Press {
                hit: hit_row(0),
                button: Button::Left,
                at: (10.0, 10.0),
            },
            &cx,
            &mut out,
        );
        assert_eq!(out, vec![Action::Focus(2), Action::ClosePanel]);

        // Unmatched filter shows single muted line height and no hits.
        assert!(c.event(&Event::Text("nomatch"), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), EMPTY_H);
        let (_, empty_hits) = draw_card(&c, &cx, None);
        assert!(empty_hits.list.is_empty());

        // Clearing filter restores all 3 rows.
        assert!(c.event(&Event::Text(""), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), 3.0 * ROW_H);
    }

    #[test]
    fn scroll_past_size_for_m_and_l() {
        let th = test_theme();
        let windows: Vec<Window> = (1..=14)
            .map(|i| test_win(i, &format!("Win {i}"), "term", false))
            .collect();

        // Size::M holds 6 rows -> 14 windows give max_scroll = 8.
        let cx_m = make_cx(Size::M, &[], &windows, &th);
        let mut c = WindowsCard::default();
        let mut out = Vec::new();
        // Scroll up at top is a no-op.
        assert!(!c.event(
            &Event::Scroll {
                hit: None,
                dy: -36.0,
                notches: -1.0,
            },
            &cx_m,
            &mut out
        ));
        // Scroll down advances to offset 1 (windows 2..8).
        assert!(c.event(
            &Event::Scroll {
                hit: None,
                dy: 36.0,
                notches: 1.0,
            },
            &cx_m,
            &mut out
        ));
        assert_eq!(c.scroll, 1);
        let (_, hits) = draw_card(&c, &cx_m, None);
        // First visible row hit belongs to filtered index 1 (Window id 2).
        assert_eq!(hits.list[0].0, hit_row(1));
        assert!(c.event(
            &Event::Press {
                hit: hits.list[0].0,
                button: Button::Left,
                at: (20.0, 20.0),
            },
            &cx_m,
            &mut out
        ));
        assert!(c.event(
            &Event::Release {
                hit: hits.list[0].0
            },
            &cx_m,
            &mut out
        ));
        assert_eq!(out, vec![Action::Focus(2), Action::ClosePanel]);

        // Typing a filter resets scroll back to 0.
        assert!(c.event(&Event::Text("Win 14"), &cx_m, &mut out));
        assert_eq!(c.scroll, 0);
        // Only 1 window matches -> scroll is a no-op.
        assert!(!c.event(
            &Event::Scroll {
                hit: None,
                dy: 36.0,
                notches: 1.0,
            },
            &cx_m,
            &mut out
        ));

        // Size::L holds 12 rows -> 14 windows give max_scroll = 2.
        assert!(c.event(&Event::Text(""), &cx_m, &mut out));
        let cx_l = make_cx(Size::L, &[], &windows, &th);
        assert!(c.event(
            &Event::Scroll {
                hit: None,
                dy: 36.0,
                notches: 1.0,
            },
            &cx_l,
            &mut out
        ));
        assert!(c.event(
            &Event::Scroll {
                hit: None,
                dy: 36.0,
                notches: 1.0,
            },
            &cx_l,
            &mut out
        ));
        assert!(!c.event(
            &Event::Scroll {
                hit: None,
                dy: 36.0,
                notches: 1.0,
            },
            &cx_l,
            &mut out
        ));
        assert_eq!(c.scroll, 2);
    }

    #[test]
    fn shell_resolves_old_word_and_clicks_focus_and_close() {
        let cfg = Config::from_text("PANEL_CONTROL=\"SUPER+L left top 380 windows\"\n");
        let apps = vec![test_app(
            "org.mozilla.firefox",
            "Firefox",
            None,
            "firefox %u",
        )];
        let mut sh = crate::shell::Shell::new(cfg, apps);
        sh.windows = vec![
            test_win(11, "Home", "org.mozilla.firefox", true),
            test_win(12, "Notes", "mousepad", false),
        ];
        let idx = sh
            .panels
            .iter()
            .position(|p| p.panel.name == "control")
            .unwrap();
        assert_eq!(sh.panels[idx].cards.len(), 1);
        assert_eq!(sh.panels[idx].cards[0].provider.id(), "windows");
        assert_eq!(sh.panels[idx].cards[0].kind.id, "list");

        assert!(sh.open_panel(idx, false, std::time::Instant::now()));
        sh.open_ms = f64::INFINITY;
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 800).unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        sh.draw(&cr, 1280.0, 800.0);

        let (close_rect, row_rect) = {
            let f = sh.frame.borrow();
            let list = &f[0].2.list;
            let close_rect = list.iter().find(|(id, _)| *id == hit_close(1)).unwrap().1;
            let row_rect = list.iter().find(|(id, _)| *id == hit_row(0)).unwrap().1;
            (close_rect, row_rect)
        };

        assert!(sh.click(
            1280.0,
            800.0,
            close_rect.0 + 4.0,
            close_rect.1 + 4.0,
            Button::Left
        ));
        assert!(sh.open.is_some(), "closing a window leaves the panel open");

        assert!(sh.click(
            1280.0,
            800.0,
            row_rect.0 + 40.0,
            row_rect.1 + 10.0,
            Button::Left
        ));
        assert!(sh.release());
        assert!(sh.open.is_none(), "focusing a window closes the panel");
        let actions: Vec<Action> = sh.actions.iter().map(|(a, _, _, _)| a.clone()).collect();
        assert_eq!(actions, vec![Action::CloseWindow(12), Action::Focus(11)]);
    }

    #[test]
    fn config_places_parse_filter_draw_click_and_enter() {
        use infynitae_settings::config::parse_config;
        use std::collections::{HashMap, HashSet};

        let th = test_theme();
        let windows = [test_win(10, "Terminal", "kitty", true)];
        let cx = make_cx(Size::M, &[], &windows, &th);
        let mut c = WindowsCard::default();

        let cfg_text = "\
            BORDER=2\n\
            PLACE_WORK=\"-200,150,1.25 SUPER+F1\"\n\
            PLACE_NOTES=\"800,-40,1\"\n\
            PLACE_BAD=\"nan,0,1\"\n\
            PLACE_ZERO_ZOOM=\"0,0,0\"\n\
            PLACE_=\"1,2,1\"\n";
        let cfg = ConfigData {
            now: parse_config(cfg_text),
            default: HashMap::new(),
            programs: HashSet::new(),
        };
        assert!(c.apply("config", &cfg as &dyn Any));
        assert!(!c.apply("config", &cfg as &dyn Any));
        assert_eq!(c.places.len(), 2);

        // 1 window + 2 sorted places (notes, work) = 3 rows.
        // Place rows emit only hit_row (no close button).
        let (h, hits) = draw_card(&c, &cx, None);
        assert_eq!(h, 3.0 * ROW_H);
        assert_eq!(hits.list.len(), 4);
        assert!(hits.list.iter().any(|(id, _)| *id == hit_row(0)));
        assert!(hits.list.iter().any(|(id, _)| *id == hit_close(0)));
        assert!(hits.list.iter().any(|(id, _)| *id == hit_row(1)));
        assert!(hits.list.iter().any(|(id, _)| *id == hit_row(2)));
        assert!(!hits.list.iter().any(|(id, _)| *id == hit_close(1)));

        // Clicking place row 1 (notes) runs navigate + closes panel.
        let mut out = Vec::new();
        assert!(c.event(
            &Event::Press {
                hit: hit_row(1),
                button: Button::Left,
                at: (20.0, ROW_H + 10.0),
            },
            &cx,
            &mut out
        ));
        assert_eq!(
            out,
            vec![
                Action::Run("infynitae msg navigate 800 -40 1 >/dev/null 2>&1".into()),
                Action::ClosePanel,
            ]
        );

        // Filtering by place name + Enter navigates to the matching place.
        assert!(c.event(&Event::Text("work"), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), ROW_H);
        out.clear();
        assert!(c.event(&Event::Enter, &cx, &mut out));
        assert_eq!(
            out,
            vec![
                Action::Run("infynitae msg navigate -200 150 1.25 >/dev/null 2>&1".into()),
                Action::ClosePanel,
            ]
        );

        // Right-clicking a window row opens its context menu; right-clicking a place does nothing.
        assert!(c.event(&Event::Text(""), &cx, &mut out));
        out.clear();
        assert!(c.event(
            &Event::Press {
                hit: hit_row(0),
                button: Button::Right,
                at: (120.0, 24.0),
            },
            &cx,
            &mut out
        ));
        assert_eq!(
            out,
            vec![Action::OpenWindowMenu {
                id: 10,
                at: (120, 24),
            }]
        );
        out.clear();
        assert!(!c.event(
            &Event::Press {
                hit: hit_row(1),
                button: Button::Right,
                at: (120.0, ROW_H + 10.0),
            },
            &cx,
            &mut out
        ));
        assert!(out.is_empty());

        // Filtering by chord text matches the place too.
        assert!(c.event(&Event::Text("super+f1"), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), ROW_H);

        // Unmatched filter with places still collapses cleanly.
        assert!(c.event(&Event::Text("nonexistent"), &cx, &mut out));
        assert_eq!(c.height(&cx, 360.0), EMPTY_H);
    }

    #[test]
    fn slot_numbers_skip_minimized_and_cap_at_nine() {
        let mut windows: Vec<Window> = (1..=11)
            .map(|i| test_win(i, &format!("W{i}"), "term", i == 1))
            .collect();
        windows[1].minimized = true;
        let slots = window_slot_numbers(&windows);
        assert_eq!(
            slots,
            vec![
                Some(1),
                None,
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8),
                Some(9),
                None,
            ]
        );
    }

    #[test]
    fn drag_reorders_windows_up_and_down_and_keeps_panel_open() {
        let cfg = Config::from_text("PANEL_CONTROL=\"SUPER+L left top 380 windows\"\n");
        let mut sh = crate::shell::Shell::new(cfg, Vec::new());
        sh.windows = vec![
            test_win(10, "One", "app1", true),
            test_win(20, "Two", "app2", false),
            test_win(30, "Three", "app3", false),
        ];
        let idx = sh
            .panels
            .iter()
            .position(|p| p.panel.name == "control")
            .unwrap();
        assert!(sh.open_panel(idx, false, std::time::Instant::now()));
        sh.open_ms = f64::INFINITY;
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 800).unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        sh.draw(&cr, 1280.0, 800.0);

        let (row0, row2) = {
            let f = sh.frame.borrow();
            let list = &f[0].2.list;
            let r0 = list.iter().find(|(id, _)| *id == hit_row(0)).unwrap().1;
            let r2 = list.iter().find(|(id, _)| *id == hit_row(2)).unwrap().1;
            (r0, r2)
        };

        // Drag row 2 ("Three", id 30) up to row 0.
        assert!(sh.click(
            1280.0,
            800.0,
            row2.0 + 40.0,
            row2.1 + ROW_H / 2.0,
            Button::Left
        ));
        assert!(sh.pointer_motion(1280.0, 800.0, row0.0 + 40.0, row0.1 + ROW_H / 2.0));
        // Redraw mid-drag to verify drop indicator path renders cleanly.
        sh.draw(&cr, 1280.0, 800.0);
        assert!(sh.release());

        assert!(sh.open.is_some(), "reordering leaves the panel open");
        let ids: Vec<u64> = sh.windows.iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![30, 10, 20]);
        let actions: Vec<Action> = sh.actions.iter().map(|(a, ..)| a.clone()).collect();
        assert_eq!(actions, vec![Action::ReorderWindow { from: 2, to: 0 }]);

        // Drag row 0 ("Three", id 30) back down to row 1.
        sh.actions.clear();
        sh.draw(&cr, 1280.0, 800.0);
        let row1 = {
            let f = sh.frame.borrow();
            f[0].2
                .list
                .iter()
                .find(|(id, _)| *id == hit_row(1))
                .unwrap()
                .1
        };
        assert!(sh.click(
            1280.0,
            800.0,
            row0.0 + 40.0,
            row0.1 + ROW_H / 2.0,
            Button::Left
        ));
        assert!(sh.pointer_motion(1280.0, 800.0, row1.0 + 40.0, row1.1 + ROW_H / 2.0));
        assert!(sh.release());

        let ids: Vec<u64> = sh.windows.iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![10, 30, 20]);
        let actions: Vec<Action> = sh.actions.iter().map(|(a, ..)| a.clone()).collect();
        assert_eq!(actions, vec![Action::ReorderWindow { from: 0, to: 1 }]);
    }

    #[test]
    fn small_movement_focuses_and_cancel_aborts_drag() {
        let th = test_theme();
        let windows = [
            test_win(10, "One", "app1", true),
            test_win(20, "Two", "app2", false),
        ];
        let cx = make_cx(Size::M, &[], &windows, &th);
        let mut c = WindowsCard::default();
        let _ = draw_card(&c, &cx, None);

        // Jitter below DRAG_THRESHOLD still acts as a click on release.
        let mut out = Vec::new();
        assert!(c.event(
            &Event::Press {
                hit: hit_row(1),
                button: Button::Left,
                at: (40.0, ROW_H + 20.0),
            },
            &cx,
            &mut out
        ));
        assert!(!c.event(
            &Event::Drag {
                hit: hit_row(1),
                at: (40.0, ROW_H + 23.0),
            },
            &cx,
            &mut out
        ));
        assert!(c.event(&Event::Release { hit: hit_row(1) }, &cx, &mut out));
        assert_eq!(out, vec![Action::Focus(20), Action::ClosePanel]);

        // Cancel clears an active drag without reordering or focusing.
        out.clear();
        assert!(c.event(
            &Event::Press {
                hit: hit_row(1),
                button: Button::Left,
                at: (40.0, ROW_H + 20.0),
            },
            &cx,
            &mut out
        ));
        assert!(c.event(
            &Event::Drag {
                hit: hit_row(1),
                at: (40.0, 10.0),
            },
            &cx,
            &mut out
        ));
        assert!(c.event(&Event::Cancel { hit: hit_row(1) }, &cx, &mut out));
        assert!(!c.event(&Event::Release { hit: hit_row(1) }, &cx, &mut out));
        assert!(out.is_empty());
    }
}
