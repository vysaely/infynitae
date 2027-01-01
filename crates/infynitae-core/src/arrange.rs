//! Cluster layouts (owner, 2026-11-21): the windows of a cluster (`Core::clusters`, windows
//! within 300 px of each other) arranged once when the person asks (a key, `infynitae msg
//! arrange`). These are the only paths on which one window's change moves other windows
//! (docs/DECISIONS.md, 2026-11-06 and 2026-11-21). Nothing arranges by itself: a window that
//! closes or is minimized leaves its gap (owner, 2026-11-28).
//!
//! - magnet (owner, 2026-11-29, in place of the grid: "magnetizing the closest windows to each
//!   other as close as possible", "fill in places around the free space in the cluster"): the
//!   window nearest the middle of the cluster's bounding box stays, the others packed around it
//!   nearest first, the free space between them filled.
//! - by app (`BIND_CLUSTER_BY_APP`): one row per app from the cluster's top-left corner.
//!
//! Both keep every window's size (no configure is sent). Fullscreen, minimized, kept-on-top and
//! notification windows and children (dialogs) are left out; a child moves with its parent.

use crate::Core;
use crate::protocol::Effect;
use crate::stage::ElementId;

/// The placement gap between windows (F-PLACE-1).
pub(crate) const GAP: i64 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterLayout {
    /// The layout key (`BIND_CLUSTER_LAYOUT`) and `infynitae msg arrange magnet`.
    Magnet,
    /// By app (owner, 2026-11-22; `BIND_CLUSTER_BY_APP` since 2026-12-05): every window at its
    /// own size, one row per app, rows as
    /// wide as they need (not squeezed into one view: an app with a minimum size such as Discord
    /// keeps it).
    ByApp,
}

impl ClusterLayout {
    /// The layout's name as `infynitae msg arrange` takes it.
    pub fn parse(name: &str) -> Option<ClusterLayout> {
        match name.trim().to_ascii_lowercase().as_str() {
            "magnet" => Some(ClusterLayout::Magnet),
            "app" | "by-app" => Some(ClusterLayout::ByApp),
            _ => None,
        }
    }
}

/// `CLUSTER_SORT`: off by default, no window moves another unless the person asks (owner,
/// 2026-11-06).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClusterSort {
    /// "app": a new window opens beside its app's newest window in the first screen's view.
    pub app: bool,
}

impl ClusterSort {
    /// The config's words separated by spaces or commas: "app" turns it on; "off", an empty value
    /// and other words (the removed "tidy", which live/config-check names) turn nothing on.
    pub fn parse(value: &str) -> ClusterSort {
        ClusterSort {
            app: value
                .split([' ', ',', '\t'])
                .any(|word| word.eq_ignore_ascii_case("app")),
        }
    }
}

/// A window's place and size on the Canvas: its anchor (the window geometry's origin) and size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

/// Reading order of `rects`: rows from the top, left to right in a row. The topmost rect not yet
/// ordered starts a row; every rect whose vertical centre lies within that rect's height joins it.
pub(crate) fn reading_order(rects: &[Cell]) -> Vec<usize> {
    let mut left: Vec<usize> = (0..rects.len()).collect();
    left.sort_by_key(|&i| (rects[i].y, rects[i].x));
    let mut order = Vec::with_capacity(rects.len());
    while let Some(&lead) = left.first() {
        let (top, bottom) = (rects[lead].y, rects[lead].y + rects[lead].h);
        let (mut row, rest): (Vec<usize>, Vec<usize>) = left.iter().partition(|&&i| {
            let c = rects[i].y + rects[i].h / 2;
            (top..=bottom).contains(&c)
        });
        row.sort_by_key(|&i| (rects[i].x, rects[i].y));
        order.extend(row);
        left = rest;
    }
    order
}

/// Whether `a` and `b` are `gap` apart at least, on one axis or the other.
pub(crate) fn apart_by(a: Cell, b: Cell, gap: i64) -> bool {
    a.x + a.w + gap <= b.x
        || b.x + b.w + gap <= a.x
        || a.y + a.h + gap <= b.y
        || b.y + b.h + gap <= a.y
}

/// Integer square root of a non-negative `u128`, returned as `i64`.
fn isqrt_u128(n: u128) -> i64 {
    if n == 0 {
        return 0;
    }
    let mut x = 1u128 << (n.ilog2() / 2 + 1);
    loop {
        let next = (x + n / x) / 2;
        if next >= x {
            return x as i64;
        }
        x = next;
    }
}

/// Euclidean distance in pixels between `(dx, dy)` using exact integer arithmetic.
fn dist_px(dx: i64, dy: i64) -> i64 {
    let dx = i128::from(dx);
    let dy = i128::from(dy);
    isqrt_u128((dx * dx + dy * dy) as u128)
}

/// Length of the flush shared border between `a` and `b` (0 when they do not share an edge
/// or touch only at a corner).
pub(crate) fn contact(a: Cell, b: Cell) -> i64 {
    let mut len = 0;
    if a.x + a.w == b.x || b.x + b.w == a.x {
        let overlap = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
        if overlap > 0 {
            len += overlap;
        }
    }
    if a.y + a.h == b.y || b.y + b.h == a.y {
        let overlap = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
        if overlap > 0 {
            len += overlap;
        }
    }
    len
}

/// Magnet: `rects` at their own sizes gathered flush edge-to-edge. The rect whose centre is
/// nearest the middle of their bounding box stays; the others, nearest that staying rect first
/// (reading order between equals), each snap flush against at least one already-placed rect
/// with positive shared border length. Candidates align to any placed rect's edges (top, bottom,
/// left, right, or centre) and are scored by bounding-box growth, distance from the rect's old
/// position, distance from the staying rect's centre, and shared border length, so rows keep
/// their alignment, edges snap flush, and pockets fill cleanly.
pub(crate) fn magnet(rects: &[Cell]) -> Option<Vec<Cell>> {
    // doubled coordinates, so that the middle and every centre are whole pixels
    let centre = |c: &Cell| (2 * c.x + c.w, 2 * c.y + c.h);
    let mid = (
        rects.iter().map(|r| r.x).min()? + rects.iter().map(|r| r.x + r.w).max()?,
        rects.iter().map(|r| r.y).min()? + rects.iter().map(|r| r.y + r.h).max()?,
    );
    let dist2 = |(ax, ay): (i64, i64), (bx, by): (i64, i64)| {
        let dx = i128::from(ax) - i128::from(bx);
        let dy = i128::from(ay) - i128::from(by);
        dx * dx + dy * dy
    };
    let mut order = reading_order(rects);
    order.sort_by_key(|&i| dist2(centre(&rects[i]), mid));
    let (&lead, rest_slice) = order.split_first()?;
    let (lx, ly) = centre(&rects[lead]);
    let mut rest = rest_slice.to_vec();
    rest.sort_by_key(|&i| dist2(centre(&rects[i]), (lx, ly)));

    let mut cells = rects.to_vec();
    let mut placed = vec![rects[lead]];
    let mut bx0 = rects[lead].x;
    let mut by0 = rects[lead].y;
    let mut bx1 = rects[lead].x + rects[lead].w;
    let mut by1 = rects[lead].y + rects[lead].h;

    for &i in &rest {
        let old = rects[i];
        let old_perim = (bx1 - bx0) + (by1 - by0);

        let mut align_x = Vec::with_capacity(placed.len() * 5);
        let mut align_y = Vec::with_capacity(placed.len() * 5);
        let mut flush_x = Vec::with_capacity(placed.len() * 2);
        let mut flush_y = Vec::with_capacity(placed.len() * 2);
        for p in &placed {
            let rx = p.x + p.w;
            let lx_p = p.x - old.w;
            let cx = (2 * p.x + p.w - old.w).div_euclid(2);
            flush_x.push(rx);
            flush_x.push(lx_p);
            align_x.extend([p.x, p.x + p.w - old.w, rx, lx_p, cx]);

            let by = p.y + p.h;
            let ty = p.y - old.h;
            let cy = (2 * p.y + p.h - old.h).div_euclid(2);
            flush_y.push(by);
            flush_y.push(ty);
            align_y.extend([p.y, p.y + p.h - old.h, by, ty, cy]);
        }
        flush_x.sort_unstable();
        flush_x.dedup();
        flush_y.sort_unstable();
        flush_y.dedup();
        align_x.sort_unstable();
        align_x.dedup();
        align_y.sort_unstable();
        align_y.dedup();

        let mut best: Option<(Cell, [i64; 6])> = None;
        let mut consider = |x: i64, y: i64| {
            let c = Cell { x, y, ..old };
            if !placed.iter().all(|&p| apart_by(c, p, 0)) {
                return;
            }
            let touch: i64 = placed.iter().map(|&p| contact(c, p)).sum();
            if touch <= 0 {
                return;
            }
            let nx0 = bx0.min(c.x);
            let ny0 = by0.min(c.y);
            let nx1 = bx1.max(c.x + c.w);
            let ny1 = by1.max(c.y + c.h);
            let perim_added = (nx1 - nx0 + ny1 - ny0) - old_perim;
            let move_px = dist_px(c.x - old.x, c.y - old.y);
            let (cx2, cy2) = centre(&c);
            let center_px = dist_px(cx2 - lx, cy2 - ly) / 2;
            // Small bonus when an outer edge lines up flush with a neighbour's edge, so slight
            // misalignments snap straight without pulling already-packed windows out of place.
            let flush_edges =
                i64::from(placed.iter().any(|p| p.x == c.x || p.x + p.w == c.x + c.w))
                    + i64::from(placed.iter().any(|p| p.y == c.y || p.y + p.h == c.y + c.h));
            let score = perim_added + 3 * move_px + center_px - touch / 2 - 160 * flush_edges;
            let key = [score, perim_added, move_px, -touch, c.y, c.x];
            if best.is_none_or(|(_, bk)| key < bk) {
                best = Some((c, key));
            }
        };

        // Keep an already-snapped window in place if it still touches a placed neighbour.
        consider(old.x, old.y);
        for &x in &flush_x {
            for &y in &align_y {
                consider(x, y);
            }
        }
        for &y in &flush_y {
            for &x in &align_x {
                consider(x, y);
            }
        }

        let chosen = best?.0;
        cells[i] = chosen;
        placed.push(chosen);
        bx0 = bx0.min(chosen.x);
        by0 = by0.min(chosen.y);
        bx1 = bx1.max(chosen.x + chosen.w);
        by1 = by1.max(chosen.y + chosen.h);
    }
    Some(cells)
}

/// By app: `sizes` in order at their own sizes, left to right from `origin` with `GAP` between,
/// a new row where `apps` changes; rows `GAP` apart, as wide as they need, as high as their
/// tallest window, each window at its row's top.
pub(crate) fn by_app(sizes: &[(i64, i64)], apps: &[&str], origin: (i64, i64)) -> Vec<Cell> {
    let (mut x, mut y, mut row_h) = (origin.0, origin.1, 0);
    sizes
        .iter()
        .enumerate()
        .map(|(i, &(w, h))| {
            if i > 0 && apps[i - 1] != apps[i] {
                (x, y, row_h) = (origin.0, y + row_h + GAP, 0);
            }
            let cell = Cell { x, y, w, h };
            x += w + GAP;
            row_h = row_h.max(h);
            cell
        })
        .collect()
}

impl Core {
    /// `CLUSTER_SORT`, read on save like the other placement keys.
    pub fn set_cluster_sort(&mut self, sort: ClusterSort) {
        self.cluster_sort = sort;
    }

    pub fn cluster_sort(&self) -> ClusterSort {
        self.cluster_sort
    }

    /// The windows of `members` a layout moves, with their places: mapped, shown, windowed, on
    /// the Canvas (not kept on top), not a notification and not a child of a mapped window.
    fn arranged(&self, members: &[ElementId]) -> Vec<(ElementId, Cell)> {
        members
            .iter()
            .filter_map(|&e| {
                let (a, t, _) = self.stage.mapped(e)?;
                let s = t.geometry.size;
                Some((
                    e,
                    Cell {
                        x: a.x,
                        y: a.y,
                        w: i64::from(s.w),
                        h: i64::from(s.h),
                    },
                ))
            })
            .filter(|&(e, _)| {
                !self.stage.is_minimized(e)
                    && self.fullscreen_of(e).is_none()
                    && !self.stage.is_above(e)
                    && !self.is_notification(e)
                    && self
                        .toplevel_parent(e)
                        .is_none_or(|p| self.stage.mapped(p).is_none())
            })
            .collect()
    }

    /// Arranges `members` by `layout`. Each window keeps its size; its children move with it.
    /// Returns the windows' bounding box `(x, y, w, h)`, or `None` when no window is arranged.
    pub(crate) fn arrange(
        &mut self,
        members: &[ElementId],
        layout: ClusterLayout,
        out: &mut Vec<Effect>,
    ) -> Option<(i64, i64, i64, i64)> {
        let (ids, rects): (Vec<ElementId>, Vec<Cell>) = self.arranged(members).into_iter().unzip();
        let (order, cells): (Vec<usize>, Vec<Cell>) = match layout {
            ClusterLayout::Magnet => ((0..rects.len()).collect(), magnet(&rects)?),
            // each app's windows together, the apps in the order their first window reads
            ClusterLayout::ByApp => {
                let app_of = |i: usize| -> String {
                    self.stage
                        .meta(ids[i])
                        .and_then(|m| m.app_id.clone())
                        .unwrap_or_default()
                };
                let mut order = reading_order(&rects);
                let mut firsts: Vec<String> = Vec::new();
                for &i in &order {
                    let a = app_of(i);
                    if !firsts.contains(&a) {
                        firsts.push(a);
                    }
                }
                order.sort_by_key(|&i| firsts.iter().position(|a| *a == app_of(i)));
                let origin = (
                    rects.iter().map(|r| r.x).min()?,
                    rects.iter().map(|r| r.y).min()?,
                );
                let sizes: Vec<_> = order.iter().map(|&i| (rects[i].w, rects[i].h)).collect();
                let apps: Vec<String> = order.iter().map(|&i| app_of(i)).collect();
                let apps: Vec<&str> = apps.iter().map(String::as_str).collect();
                let cells = by_app(&sizes, &apps, origin);
                (order, cells)
            }
        };
        let children: Vec<(ElementId, ElementId)> = self
            .stage
            .mapped_elements()
            .into_iter()
            .filter_map(|c| Some((c, self.toplevel_parent(c)?)))
            .collect();
        for (&i, &cell) in order.iter().zip(&cells) {
            let (e, old) = (ids[i], rects[i]);
            let at = crate::geom::CanvasPoint {
                x: cell.x,
                y: cell.y,
            };
            let (dx, dy) = (at.x - old.x, at.y - old.y);
            if self.place_by_shell(e, at, out).is_err() {
                continue;
            }
            for &(child, _) in children.iter().filter(|(_, p)| *p == e) {
                if let Some(a) = self.stage.anchor(child) {
                    let to = crate::geom::CanvasPoint {
                        x: a.x + dx,
                        y: a.y + dy,
                    };
                    let _ = self.place_by_shell(child, to, out);
                }
            }
        }
        let x0 = cells.iter().map(|c| c.x).min()?;
        let y0 = cells.iter().map(|c| c.y).min()?;
        let x1 = cells.iter().map(|c| c.x + c.w).max()?;
        let y1 = cells.iter().map(|c| c.y + c.h).max()?;
        Some((x0, y0, x1 - x0, y1 - y0))
    }

    /// The layout key (Super+Shift+G, `BIND_CLUSTER_LAYOUT`), `BIND_CLUSTER_BY_APP` and `infynitae msg
    /// arrange`: `around`'s cluster (its parent's, for a child) arranged by `layout`. With
    /// `proof`, the camera frames the result. False when nothing was arranged, and when `around`
    /// is a window a layout leaves out (a fullscreen game focused: the windows hidden behind it
    /// stay as they are).
    pub(crate) fn arrange_cluster(
        &mut self,
        around: ElementId,
        layout: ClusterLayout,
        proof: Option<crate::authority::Authorized>,
        out: &mut Vec<Effect>,
    ) -> bool {
        let around = self
            .toplevel_parent(around)
            .filter(|p| self.stage.mapped(*p).is_some())
            .unwrap_or(around);
        if self.arranged(&[around]).is_empty() {
            return false;
        }
        let clusters = self.clusters();
        let mut cluster = clusters
            .iter()
            .find(|c| c.contains(&around))
            .cloned()
            .unwrap_or_else(|| vec![around]);
        // When pulling windows together with magnet on a normal (non-overview) screen view, also
        // include other visible windows on that same output so closing a middle window (> 300 px
        // gap) does not strand the remaining visible windows in separate clusters.
        if layout == ClusterLayout::Magnet
            && let Some(output) = self
                .pointer_output()
                .or_else(|| self.outputs().first().map(|o| o.id))
            && !self.overview_at.iter().any(|(o, _)| *o == output)
            && self.view_covers(output, around)
        {
            for e in self.focusable_elements_in_creation_order() {
                if !cluster.contains(&e) && self.view_covers(output, e) {
                    if let Some(c) = clusters.iter().find(|c| c.contains(&e)) {
                        for &m in c {
                            if !cluster.contains(&m) {
                                cluster.push(m);
                            }
                        }
                    } else {
                        cluster.push(e);
                    }
                }
            }
        }
        let Some(bounds) = self.arrange(&cluster, layout, out) else {
            return false;
        };
        if let Some(p) = proof {
            self.frame_bounds(p, bounds, out);
        }
        true
    }

    /// `CLUSTER_SORT` "app": where a new window of an app goes when the app already has a window
    /// in the first screen's view: right of the newest such window, the gap kept (the free-space
    /// search moves it on from there if that spot is taken).
    pub(crate) fn beside_own_app(&self, id: ElementId) -> Option<(i64, i64)> {
        if !self.cluster_sort.app {
            return None;
        }
        let output = self.outputs().first()?.id;
        let app = self.stage.meta(id)?.app_id.as_deref()?.to_ascii_lowercase();
        let same = self
            .stage
            .mapped_in_creation_order()
            .into_iter()
            .rev()
            .find(|&e| {
                e != id
                    && !self.stage.is_minimized(e)
                    && !self.stage.is_above(e)
                    && self.fullscreen_of(e).is_none()
                    && self
                        .stage
                        .meta(e)
                        .and_then(|m| m.app_id.as_deref())
                        .is_some_and(|a| a.eq_ignore_ascii_case(&app))
                    && self.view_covers(output, e)
            })?;
        let (a, t) = (self.stage.anchor(same)?, self.stage.tree(same)?);
        Some((a.x + i64::from(t.geometry.size.w) + GAP, a.y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{CanvasPoint, LocalPoint, LocalRect, LocalSize};
    use crate::navigation::PersistedCameras;
    use crate::output::{OutputDescriptor, OutputId, Transform};
    use crate::snapshot::{InputRegion, SnapshotSurface, SurfaceKey, SurfaceRole, SurfaceTree};
    use crate::stage::ElementRef;
    use crate::{InputPort, PlacementPolicy, ShellCommand, ShellError, ShellPort};

    fn win(k: u64, w: i32, h: i32, mapped: bool) -> SurfaceTree {
        SurfaceTree {
            geometry: LocalRect {
                loc: LocalPoint::default(),
                size: LocalSize { w, h },
            },
            surfaces: vec![SnapshotSurface {
                key: SurfaceKey::from_raw(std::num::NonZeroU64::new(k).unwrap()),
                role: SurfaceRole::Root,
                size: if mapped {
                    LocalSize { w, h }
                } else {
                    LocalSize::default()
                },
                mapped,
                input: InputRegion::Infinite,
                frame_requested: false,
            }],
        }
    }

    /// One 1920 x 1080 screen at scale 1, camera at the origin.
    struct Desk {
        c: Core,
        i: InputPort,
        s: ShellPort,
        o: OutputId,
    }

    fn desk() -> Desk {
        let (mut c, i, s, mut t) = Core::new(PersistedCameras::default());
        c.set_placement_policy(PlacementPolicy::ClusterTiling);
        let o = c
            .output_connected(
                &mut t,
                OutputDescriptor {
                    key: crate::output::tests::key("A"),
                    mode: (1920, 1080),
                    transform: Transform::Normal,
                    scale_120: 120,
                    refresh_mhz: 60_000,
                },
            )
            .unwrap()
            .0;
        Desk { c, i, s, o }
    }

    /// A window of app `app`, `w` x `h`, mapped and then put at `at`.
    fn open(d: &mut Desk, k: u64, app: &str, (w, h): (i32, i32), at: (i64, i64)) -> ElementId {
        let id = d.c.toplevel_created();
        d.c.toplevel_metadata(id, None, Some(app)).unwrap();
        d.c.toplevel_committed(id, win(k, w, h, false)).unwrap();
        d.c.toplevel_committed(id, win(k, w, h, true)).unwrap();
        let mut fx = Vec::new();
        d.c.place_by_shell(id, CanvasPoint { x: at.0, y: at.1 }, &mut fx)
            .unwrap();
        id
    }

    fn rect(c: &Core, id: ElementId) -> Cell {
        let (a, t, _) = c.stage().mapped(id).unwrap();
        Cell {
            x: a.x,
            y: a.y,
            w: i64::from(t.geometry.size.w),
            h: i64::from(t.geometry.size.h),
        }
    }

    fn anchor(c: &Core, id: ElementId) -> (i64, i64) {
        let a = c.stage().anchor(id).unwrap();
        (a.x, a.y)
    }

    fn asked(fx: &[Effect], id: ElementId) -> Option<(i32, i32)> {
        fx.iter().rev().find_map(|f| match f {
            Effect::ToplevelConfigureSize { element, size } if *element == id => {
                Some((size.w, size.h))
            }
            _ => None,
        })
    }

    fn cell(x: i64, y: i64, w: i64, h: i64) -> Cell {
        Cell { x, y, w, h }
    }

    /// Rows from the top, left to right in a row; a window a little lower is in the same row.
    #[test]
    fn reading_order_is_rows_then_left_to_right() {
        let rects = [
            cell(900, 20, 400, 300),  // top row, right
            cell(0, 0, 400, 300),     // top row, left
            cell(100, 500, 300, 200), // second row
            cell(450, 40, 300, 300),  // top row, middle (lower, centre within the first)
        ];
        assert_eq!(reading_order(&rects), vec![1, 3, 0, 2]);
    }

    /// A row with gaps: the middle window stays, the others snap flush edge-to-edge beside it
    /// with aligned centres, though spots above and below it are nearer its centre.
    #[test]
    fn magnet_closes_a_row_and_keeps_its_sides() {
        let rects = [
            cell(0, 0, 400, 300),
            cell(600, 0, 400, 300),
            cell(1300, 0, 400, 300),
        ];
        assert_eq!(
            magnet(&rects).unwrap(),
            vec![
                cell(200, 0, 400, 300),
                cell(600, 0, 400, 300),
                cell(1000, 0, 400, 300),
            ]
        );
    }

    /// Four windows at the corners of a square with the middle empty: the first in reading order
    /// stays, the others gather flush 2 x 2 around it.
    #[test]
    fn magnet_gathers_corners_into_a_square() {
        let rects = [
            cell(0, 0, 400, 300),
            cell(1000, 0, 400, 300),
            cell(0, 1000, 400, 300),
            cell(1000, 1000, 400, 300),
        ];
        assert_eq!(
            magnet(&rects).unwrap(),
            vec![
                cell(0, 0, 400, 300),
                cell(400, 0, 400, 300),
                cell(0, 300, 400, 300),
                cell(400, 300, 400, 300),
            ]
        );
    }

    /// A tall window (nearest the middle) stays; the short one at its top right snaps flush
    /// keeping its top alignment, and the small window from far right fills the pocket under it,
    /// flush against both.
    #[test]
    fn magnet_fills_a_pocket_a_small_window_fits() {
        let rects = [
            cell(0, 0, 400, 800),
            cell(412, 0, 300, 380),
            cell(-312, 0, 300, 800),
            cell(900, 450, 250, 300),
        ];
        let cells = magnet(&rects).unwrap();
        assert_eq!(
            cells,
            vec![
                cell(0, 0, 400, 800),
                cell(400, 0, 300, 380),
                cell(-300, 0, 300, 800),
                cell(400, 380, 250, 300),
            ]
        );
        assert!(
            cells
                .iter()
                .enumerate()
                .all(|(i, &a)| cells[i + 1..].iter().all(|&b| apart_by(a, b, 0)))
        );
        // Pressing magnet a second time is idempotent.
        assert_eq!(magnet(&cells).unwrap(), cells);
        assert_eq!(magnet(&rects[..1]).unwrap(), rects[..1]);
        assert_eq!(magnet(&[]), None);
    }

    /// A tall window beside two shorter windows packs into a single zero-waste rectangle with
    /// flush top/bottom edges instead of centring the first short window and blocking the pocket.
    #[test]
    fn magnet_packs_tall_and_two_stacked_windows_flush() {
        let rects = [
            cell(0, 0, 1000, 900),
            cell(1150, 50, 800, 450),
            cell(1150, 550, 800, 450),
        ];
        let cells = magnet(&rects).unwrap();
        assert_eq!(
            cells,
            vec![
                cell(0, 0, 1000, 900),
                cell(1000, 0, 800, 450),
                cell(1000, 450, 800, 450),
            ]
        );
        assert_eq!(magnet(&cells).unwrap(), cells);
    }

    /// Equal-sized windows that already touch neighbours with a ~15-40 px stagger snap straight
    /// into clean flush rows and columns instead of preserving the stagger.
    #[test]
    fn magnet_straightens_staggered_touching_grid() {
        let (w, h) = (1920, 1040);
        let rects = [
            cell(0, 24, w, h),
            cell(w, 0, w, h),
            cell(2 * w, 20, w, h),
            cell(0, h + 24, w, h),
            cell(w, h, w, h),
            cell(2 * w, h + 20, w, h),
            cell(0, 2 * h + 24, w, h),
            cell(w, 2 * h, w, h),
            cell(2 * w, 2 * h + 20, w, h),
        ];
        let cells = magnet(&rects).unwrap();
        // Every row shares the exact same y, every column shares the exact same x.
        for row in 0..3 {
            let y = cells[row * 3].y;
            assert_eq!(cells[row * 3 + 1].y, y, "row {row} middle aligned");
            assert_eq!(cells[row * 3 + 2].y, y, "row {row} right aligned");
        }
        for col in 0..3 {
            let x = cells[col].x;
            assert_eq!(cells[col + 3].x, x, "col {col} middle aligned");
            assert_eq!(cells[col + 6].x, x, "col {col} bottom aligned");
        }
        assert_eq!(magnet(&cells).unwrap(), cells);
    }

    #[test]
    fn by_app_gives_each_app_a_row_at_own_sizes() {
        let cells = by_app(
            &[(900, 600), (900, 600), (1200, 800), (900, 600)],
            &["game", "game", "chat", "chat"],
            (0, 0),
        );
        assert_eq!(cells[0], cell(0, 0, 900, 600));
        assert_eq!(cells[1], cell(912, 0, 900, 600), "same app: same row");
        assert_eq!(
            cells[2],
            cell(0, 612, 1200, 800),
            "another app: the next row"
        );
        assert_eq!(cells[3], cell(1212, 612, 900, 600));
        // no width limit: ten windows stay in one row
        let ten = by_app(&[(900, 600); 10], &["game"; 10], (0, 0));
        assert!(ten.iter().all(|c| c.y == 0));
        assert_eq!(ten[9].x, 9 * 912);
        assert_eq!(ClusterLayout::parse("app"), Some(ClusterLayout::ByApp));
        assert_eq!(ClusterLayout::parse("magnet"), Some(ClusterLayout::Magnet));
        assert_eq!(ClusterLayout::parse("grid"), None, "replaced on 2026-11-29");
    }

    /// "tidy" was removed (owner, 2026-11-28): read as nothing, beside "app" too.
    #[test]
    fn cluster_sort_reads_its_words() {
        let app = ClusterSort { app: true };
        assert_eq!(ClusterSort::parse("off"), ClusterSort::default());
        assert_eq!(ClusterSort::parse(""), ClusterSort::default());
        assert_eq!(ClusterSort::parse("tidy"), ClusterSort::default());
        assert_eq!(ClusterSort::parse("Tidy App"), app);
        assert_eq!(ClusterSort::parse("app,tidy"), app);
    }

    /// Kept-on-top, minimized and fullscreen windows are left where they are; a dialog moves with
    /// its parent.
    #[test]
    fn a_layout_leaves_out_what_is_not_on_the_canvas_and_dialogs_follow() {
        let mut d = desk();
        let q = open(&mut d, 1, "q", (800, 600), (-500, 0));
        let p = open(&mut d, 2, "p", (600, 400), (400, 0));
        let dialog = open(&mut d, 3, "p", (200, 100), (600, 150));
        d.c.set_toplevel_parent(dialog, Some(p));
        let top = open(&mut d, 4, "top", (300, 200), (100, 450));
        d.c.set_on_top(top, true);
        let mini = open(&mut d, 5, "mini", (300, 200), (-300, 350));
        let full = open(&mut d, 6, "full", (300, 200), (650, 100));
        let r = |c: &Core, id| ElementRef {
            instance: c.stage().instance(),
            element: id,
        };
        let element = r(&d.c, mini);
        d.c.shell_command(&mut d.s, ShellCommand::MinimizeElement { element })
            .unwrap();
        let element = r(&d.c, full);
        d.c.shell_command(
            &mut d.s,
            ShellCommand::FullscreenElement {
                element,
                output: Some(d.o),
                fullscreen: true,
            },
        )
        .unwrap();
        assert!(d.c.fullscreen_of(full).is_some());
        let before: Vec<_> = [top, mini, full].map(|e| anchor(&d.c, e)).to_vec();
        let mut fx = Vec::new();
        assert!(d.c.arrange_cluster(q, ClusterLayout::Magnet, None, &mut fx));
        // Q, nearest the middle, stays; P flush right of it, keeping its top alignment
        assert_eq!(anchor(&d.c, q), (-500, 0));
        assert_eq!(anchor(&d.c, p), (-500 + 800, 0));
        assert_eq!(
            anchor(&d.c, dialog),
            (600 - 100, 150),
            "the dialog moved with P"
        );
        let after: Vec<_> = [top, mini, full].map(|e| anchor(&d.c, e)).to_vec();
        assert_eq!(after, before);
        // pressed on the fullscreen window or the one kept on top: nothing is arranged
        let (q_at, p_at) = (anchor(&d.c, q), anchor(&d.c, p));
        for e in [full, top] {
            assert!(!d.c.arrange_cluster(e, ClusterLayout::Magnet, None, &mut fx));
        }
        assert_eq!((anchor(&d.c, q), anchor(&d.c, p)), (q_at, p_at));
        // pressed on the dialog, its parent's cluster is arranged: P moved away comes back
        d.c.place_by_shell(p, CanvasPoint { x: 500, y: -50 }, &mut fx)
            .unwrap();
        d.c.place_by_shell(dialog, CanvasPoint { x: 700, y: 100 }, &mut fx)
            .unwrap();
        assert!(d.c.arrange_cluster(dialog, ClusterLayout::Magnet, None, &mut fx));
        assert_eq!(anchor(&d.c, q), (-500, 0));
        assert_eq!(anchor(&d.c, p), (300, 0));
        assert_eq!(anchor(&d.c, dialog), (700 - 200, 100 + 50));
        for e in [p, q, dialog] {
            assert_eq!(asked(&fx, e), None, "no window is asked for another size");
        }
    }

    /// The shell's command: the focused window's cluster without an element; refused with no
    /// window focused and with nothing to arrange, and then nothing moved.
    #[test]
    fn the_shell_command_arranges_the_focused_cluster() {
        let mut d = desk();
        let a = open(&mut d, 1, "a", (400, 300), (-900, -500));
        let b = open(&mut d, 2, "b", (500, 400), (-700, -450));
        d.c.set_focus(&mut d.i, None).unwrap();
        let cmd = ShellCommand::ArrangeCluster {
            element: None,
            layout: ClusterLayout::Magnet,
        };
        assert_eq!(d.c.shell_command(&mut d.s, cmd), Err(ShellError::Refused));
        assert_eq!(anchor(&d.c, b), (-700, -450));
        d.c.set_focus(&mut d.i, Some(b)).unwrap();
        d.c.shell_command(&mut d.s, cmd).unwrap();
        // B, nearer the middle, stays; A flush left of it, aligned to its top edge
        assert_eq!(anchor(&d.c, b), (-700, -450));
        assert_eq!(anchor(&d.c, a), (-700 - 400, -450));
    }

    /// Closing a middle window leaves a >300 px gap between two visible windows on screen:
    /// magnet pulls the visible windows together while leaving a far off-screen cluster untouched.
    #[test]
    fn magnet_pulls_visible_windows_across_a_large_gap_without_touching_offscreen() {
        let mut d = desk();
        // Both visible inside the 1920x1080 screen centred at (0, 0), 600 px apart (> 300 px CLUSTER_GAP)
        let left = open(&mut d, 1, "a", (400, 300), (-700, -150));
        let right = open(&mut d, 2, "b", (400, 300), (300, -150));
        let far = open(&mut d, 3, "c", (400, 300), (5000, 5000));
        let mut fx = Vec::new();
        assert!(d.c.arrange_cluster(left, ClusterLayout::Magnet, None, &mut fx));
        assert_eq!(anchor(&d.c, left), (-700, -150));
        assert_eq!(
            anchor(&d.c, right),
            (-300, -150),
            "visible window across >300 px gap snapped flush"
        );
        assert_eq!(
            anchor(&d.c, far),
            (5000, 5000),
            "off-screen cluster stayed untouched"
        );
    }

    /// By app (owner, 2026-11-22): sizes kept, nothing asked to resize, one row per app.
    #[test]
    fn by_app_keeps_sizes_and_groups_apps() {
        let mut d = desk();
        let a = open(&mut d, 1, "game", (900, 600), (-900, -500));
        let b = open(&mut d, 2, "chat", (1200, 800), (-700, -450));
        let c = open(&mut d, 3, "game", (900, 600), (-500, -400));
        d.c.set_focus(&mut d.i, Some(b)).unwrap();
        let mut fx = Vec::new();
        assert!(d.c.arrange_cluster(b, ClusterLayout::ByApp, None, &mut fx));
        for e in [a, b, c] {
            assert_eq!(asked(&fx, e), None, "no window is asked for another size");
        }
        assert_eq!(rect(&d.c, a), cell(-900, -500, 900, 600));
        assert_eq!(
            rect(&d.c, c),
            cell(-900 + 912, -500, 900, 600),
            "game beside game"
        );
        assert_eq!(
            rect(&d.c, b),
            cell(-900, -500 + 612, 1200, 800),
            "chat on the next row"
        );
    }

    /// Nothing arranges by itself (owner, 2026-11-28): a window that closes, is destroyed while
    /// mapped or is minimized (by its app or the shell) leaves its gap, whatever `CLUSTER_SORT`
    /// says, "tidy" from an old config included.
    #[test]
    fn a_window_leaving_its_cluster_moves_nothing() {
        for sort in ["off", "tidy", "tidy app"] {
            let mut d = desk();
            d.c.set_cluster_sort(ClusterSort::parse(sort));
            let a = open(&mut d, 1, "a", (400, 300), (-900, 0));
            let b = open(&mut d, 2, "b", (400, 300), (-488, 0));
            let c = open(&mut d, 3, "c", (400, 300), (-76, 0));
            let e = open(&mut d, 4, "e", (400, 300), (336, 0));
            let f = open(&mut d, 5, "f", (400, 300), (748, 0));
            let g = open(&mut d, 6, "g", (400, 300), (1160, 0));
            // B closes: its client unmaps it, then destroys it
            d.c.toplevel_committed(b, win(2, 400, 300, false)).unwrap();
            d.c.toplevel_destroyed(b);
            // E is destroyed while mapped
            d.c.toplevel_destroyed(e);
            // C is minimized by its app, F by the shell
            d.c.set_focus(&mut d.i, Some(c)).unwrap();
            d.c.client_minimize(c);
            assert!(d.c.stage().is_minimized(c));
            let element = ElementRef {
                instance: d.c.stage().instance(),
                element: f,
            };
            d.c.shell_command(&mut d.s, ShellCommand::MinimizeElement { element })
                .unwrap();
            assert_eq!(anchor(&d.c, a), (-900, 0), "{sort}");
            assert_eq!(anchor(&d.c, g), (1160, 0), "{sort}");
        }
    }

    /// CLUSTER_SORT "app": a new window of an app with a window in view opens right of it, the
    /// gap kept, instead of beside the cluster nearest the view's middle; not when that window is
    /// out of view, and not with the setting off.
    #[test]
    fn cluster_sort_app_opens_beside_the_apps_window() {
        let centre_spot = |sort: &str, far: bool| {
            let mut d = desk();
            d.c.set_cluster_sort(ClusterSort::parse(sort));
            let x = if far { 5000 } else { -900 };
            let _ = open(&mut d, 1, "foot", (400, 300), (x, -400));
            let _ = open(&mut d, 2, "other", (300, 200), (600, 200));
            let id = d.c.toplevel_created();
            d.c.toplevel_metadata(id, None, Some("foot")).unwrap();
            d.c.toplevel_committed(id, win(3, 400, 300, false)).unwrap();
            d.c.toplevel_committed(id, win(3, 400, 300, true)).unwrap();
            anchor(&d.c, id)
        };
        // without the setting, beside the cluster nearest the view's middle (the pointer is not
        // on the screen): foot's window, right of it at the middle's height
        assert_eq!(centre_spot("off", false), (-900 + 412, -150));
        assert_eq!(centre_spot("tidy", false), (-900 + 412, -150));
        assert_eq!(centre_spot("app", false), (-900 + 412, -400));
        assert_eq!(centre_spot("tidy app", false), (-900 + 412, -400));
        // foot's window out of view: beside the other one, left of it, bottom edges in line
        assert_eq!(centre_spot("app", true), (600 - 412, 400 - 300));
    }
}
