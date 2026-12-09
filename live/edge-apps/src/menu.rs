//! The small menus the edge draws by the pointer (the window menu, "Edit panel"): one look and one
//! set of keys, the same rows as a tray app's menu card (`ui::LIST_ROW_H`, `ui::list_row`).

use crate::card::{Cx, Hits, Rect};
use crate::ui::LIST_ROW_H;

/// Space between the menu's edge and its rows.
pub const PAD: f64 = 6.0;
pub const WIDTH: f64 = 180.0;
/// How far a menu stays from the screen's edges.
const MARGIN: f64 = 4.0;

/// The height of a menu of `rows` rows.
pub fn height(rows: usize) -> f64 {
    rows as f64 * LIST_ROW_H + 2.0 * PAD
}

/// Where a `size` menu opens for a click at `at` on a `screen`: right of and below the point,
/// flipped to its left or above it where it would leave the screen (so it never lands under the
/// pointer), then kept on the screen.
pub fn place(at: (f64, f64), size: (f64, f64), screen: (f64, f64)) -> Rect {
    let axis = |p: f64, len: f64, room: f64| {
        let p = if p + len > room - MARGIN && p - len >= MARGIN {
            p - len
        } else {
            p
        };
        p.min(room - len - MARGIN).max(MARGIN)
    };
    (
        axis(at.0, size.0, screen.0),
        axis(at.1, size.1, screen.1),
        size.0,
        size.1,
    )
}

/// The rectangle of row `i` of a menu at `r`.
pub fn row(r: Rect, i: usize) -> Rect {
    (
        r.0 + PAD,
        r.1 + PAD + i as f64 * LIST_ROW_H,
        r.2 - 2.0 * PAD,
        LIST_ROW_H,
    )
}

/// Draws a menu at `r` with `rows` (`(label, checked)`); row `i` is hit `i`.
pub fn draw(cr: &cairo::Context, cx: &Cx, hits: &mut Hits, r: Rect, rows: &[(&str, bool)]) {
    crate::draw::card(cr, cx.theme, r.0, r.1, r.2, r.3);
    for (i, (label, checked)) in rows.iter().enumerate() {
        let rr = row(r, i);
        if i > 0 && *label == "Close" {
            crate::draw::set(cr, cx.theme.edge);
            cr.rectangle(rr.0 + 4.0, rr.1, rr.2 - 8.0, 1.0);
            let _ = cr.fill();
        }
        crate::cards::tray_menu::draw_menu_row(cr, cx, hits, i as u32, rr, label, true, *checked);
    }
}

/// The row a typed letter selects: the next one after `from` whose label starts with `c`, case
/// folded, wrapping round.
pub fn by_letter<'a>(
    labels: impl ExactSizeIterator<Item = &'a str> + Clone,
    from: Option<usize>,
    c: char,
) -> Option<usize> {
    let n = labels.len();
    let start = from.map_or(0, |i| i + 1);
    let c = c.to_lowercase().next()?;
    (0..n).map(|k| (start + k) % n).find(|&i| {
        labels
            .clone()
            .nth(i)
            .and_then(|l| l.chars().next())
            .and_then(|f| f.to_lowercase().next())
            == Some(c)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_flips_at_the_screen_edges_and_stays_on_it() {
        let screen = (1000.0, 600.0);
        // room right and below: it opens there
        assert_eq!(
            place((100.0, 100.0), (180.0, 172.0), screen),
            (100.0, 100.0, 180.0, 172.0)
        );
        // at the bottom right corner: left of and above the pointer, not under it
        assert_eq!(
            place((990.0, 590.0), (180.0, 172.0), screen),
            (810.0, 418.0, 180.0, 172.0)
        );
        // no room on either side: kept inside
        assert_eq!(
            place((50.0, 100.0), (180.0, 172.0), (200.0, 600.0)),
            (16.0, 100.0, 180.0, 172.0)
        );
    }

    #[test]
    fn a_letter_selects_the_next_row_starting_with_it() {
        let l = ["Keep on top", "Minimize", "Maximize", "Fullscreen", "Close"];
        assert_eq!(by_letter(l.iter().copied(), None, 'm'), Some(1));
        assert_eq!(by_letter(l.iter().copied(), Some(1), 'M'), Some(2));
        assert_eq!(by_letter(l.iter().copied(), Some(2), 'm'), Some(1));
        assert_eq!(by_letter(l.iter().copied(), Some(4), 'c'), Some(4));
        assert_eq!(by_letter(l.iter().copied(), None, 'x'), None);
    }
}
