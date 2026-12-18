//! Drawing a panel, open or closing, with its cards and their headers.

use super::*;

impl Shell {
    /// Draws the open (or closing) panel on a screen of `w x h`: each card's box, header and body,
    /// fading in where it stands as the panel opens or fading out as it closes; keeps each card's
    /// hits for the pointer while open. Returns the panel's box.
    pub fn draw(&self, cr: &cairo::Context, w: f64, h: f64) -> Option<Rect> {
        self.draw_on(screen_key(w, h), cr, w, h)
    }

    pub fn draw_on(&self, output: OutputId, cr: &cairo::Context, w: f64, h: f64) -> Option<Rect> {
        self.drawn_private.borrow_mut().clear();
        if !self.visible_on(output) {
            return None;
        }
        draw::with_font(&self.theme.font, || {
            self.draw_open_or_closing(output, cr, w, h)
        })
    }

    pub(super) fn draw_open_or_closing(
        &self,
        output: OutputId,
        cr: &cairo::Context,
        w: f64,
        h: f64,
    ) -> Option<Rect> {
        let store_menu_frame = |r: Rect, hits: Hits| {
            let frame = vec![(0, r, hits)];
            self.frames.borrow_mut().insert(
                output,
                OutputFrame {
                    hits: frame.clone(),
                    scroll: 0.0,
                    screen: (w, h),
                },
            );
            *self.frame.borrow_mut() = frame;
            self.frame_scroll.set(0.0);
            self.frame_screen.set((w, h));
        };
        if self.ask.ask.on {
            let ask_r = crate::ask::draw(cr, &self.theme, &self.ask.ask, (w, h));
            if let (Some(tm), Some(mr)) = (self.text_menu, self.text_menu_rect(w, h)) {
                let cx = self.cx(Size::M, None, false);
                let sel = self
                    .selected
                    .filter(|(c, _)| self.keyboard && *c == 0)
                    .map(|(_, h)| h);
                let ptr = self.pointers.get(&output).copied().or(self.pointer);
                let mut hits = Hits::new(ptr, sel);
                let items = tm.items();
                crate::menu::draw_items(cr, &cx, &mut hits, mr, &items);
                store_menu_frame(mr, hits);
            }
            return Some(ask_r);
        }
        if let (Some(wm), Some(r)) = (self.window_menu, self.window_menu_rect(w, h)) {
            let cx = self.cx(Size::M, None, false);
            let sel = self
                .selected
                .filter(|(c, _)| self.keyboard && *c == 0)
                .map(|(_, h)| h);
            let ptr = self.pointers.get(&output).copied().or(self.pointer);
            let mut hits = Hits::new(ptr, sel);
            let items = wm.menu_items();
            crate::menu::draw_items(cr, &cx, &mut hits, r, &items);
            store_menu_frame(r, hits);
            return Some(r);
        }
        if let (Some(_dm), Some(r)) = (self.desktop_menu, self.desktop_menu_rect(w, h)) {
            let cx = self.cx(Size::M, None, false);
            let sel = self
                .selected
                .filter(|(c, _)| self.keyboard && *c == 0)
                .map(|(_, h)| h);
            let ptr = self.pointers.get(&output).copied().or(self.pointer);
            let mut hits = Hits::new(ptr, sel);
            crate::menu::draw_items(cr, &cx, &mut hits, r, DesktopMenu::items());
            store_menu_frame(r, hits);
            return Some(r);
        }
        if self.shortcuts.open {
            let cx = self.cx(Size::M, None, false);
            let sel = self
                .selected
                .filter(|(c, _)| self.keyboard && *c == 0)
                .map(|(_, h)| h);
            let ptr = self.pointers.get(&output).copied().or(self.pointer);
            let mut hits = Hits::new(ptr, sel);
            let r =
                crate::shortcuts::draw(cr, &cx, &self.shortcuts, &self.cfg.keys, w, h, &mut hits);
            store_menu_frame(r, hits);
            return Some(r);
        }
        if let Some(idx) = self.open {
            let panel_r =
                self.draw_panel(output, cr, w, h, &self.panels[idx], self.panel_scroll, true);
            if let (Some(tm), Some(mr)) = (self.text_menu, self.text_menu_rect(w, h)) {
                let cx = self.cx(Size::M, None, false);
                let sel = self
                    .selected
                    .filter(|(c, _)| self.keyboard && *c == 0)
                    .map(|(_, h)| h);
                let ptr = self.pointers.get(&output).copied().or(self.pointer);
                let mut hits = Hits::new(ptr, sel);
                let items = tm.items();
                crate::menu::draw_items(cr, &cx, &mut hits, mr, &items);
                store_menu_frame(mr, hits);
            }
            return Some(panel_r);
        }
        if let Some(c) = &self.closing {
            let ps = c.transient.as_ref().or_else(|| self.panels.get(c.idx))?;
            return Some(self.draw_panel(output, cr, w, h, ps, c.scroll, false));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_panel(
        &self,
        output: OutputId,
        cr: &cairo::Context,
        w: f64,
        h: f64,
        ps: &PanelState,
        scroll_pos: f64,
        interactive: bool,
    ) -> Rect {
        let pointer = self.pointer_for(output);
        let (rooms, pbox, local_rects, content_h) = self.layout_panel_with_rooms(ps, w, h);
        let max_scroll = (content_h - pbox.3).max(0.0);
        let scroll = scroll_pos.clamp(0.0, max_scroll);
        let rects: Vec<(usize, Rect)> = local_rects
            .iter()
            .map(|&(ci, r)| (ci, (pbox.0 + r.0, pbox.1 + r.1 - scroll, r.2, r.3)))
            .collect();
        let above = ps.panel.side == Side::Bottom;
        let th = &self.theme;
        let mut frame = Vec::new();
        // The whole panel fades in place: no travel, no scale, every card at once.
        let alpha = self.panel_alpha();
        if alpha <= 0.0 {
            if interactive {
                for &(ci, r) in &rects {
                    frame.push((ci, r, Hits::new(None, None)));
                }
            }
        } else {
            cr.save().ok();
            cr.rectangle(pbox.0, pbox.1, pbox.2, pbox.3);
            cr.clip();
            let faded = alpha < 1.0;
            if faded {
                cr.push_group();
            }
            for (ci, r) in &rects {
                let pc = &ps.cards[*ci];
                let cx = Cx {
                    room: rooms[*ci],
                    ..self.cx(pc.size, pc.app_id.as_deref(), above)
                };
                let status = pc.card.status(&cx);
                let sel = if !interactive {
                    None
                } else {
                    self.selected
                        .filter(|(c, _)| self.keyboard && c == ci)
                        .map(|(_, h)| h)
                };
                let mut hits = Hits::new(if !interactive { None } else { pointer }, sel);
                draw_card(cr, th, pc, &cx, status, *r, &mut hits);
                self.drawn_private
                    .borrow_mut()
                    .extend_from_slice(&hits.private);
                if interactive {
                    frame.push((*ci, *r, hits));
                }
            }
            if self.show_no_results(ps, &rects) {
                let top = rects[0].1;
                let nr = (top.0, top.1 + top.3 + GAP, top.2, Self::NO_RESULTS_H);
                draw::card(cr, th, nr.0, nr.1, nr.2, nr.3);
                let msg = draw::Text {
                    size: 13.0,
                    bold: false,
                    color: th.muted,
                    text: "No results",
                };
                let (_, mh) = draw::measure(cr, &msg);
                draw::text(
                    cr,
                    nr.0 + PAD_X,
                    nr.1 + PAD_TOP + (crate::ui::LIST_ROW_H - mh) / 2.0,
                    &msg,
                );
            }
            if max_scroll > 0.0 {
                let sb_cx = self.cx(Size::M, None, above);
                // the bar keeps the margin from the screen's edges (the panel runs edge to edge)
                let m = if pbox.3 >= h { MARGIN } else { 0.0 };
                let view = (pbox.0, pbox.1 + m, pbox.2, pbox.3 - 2.0 * m);
                crate::ui::scrollbar(cr, &sb_cx, view, content_h - 2.0 * m, scroll);
            }
            if faded {
                let _ = cr.pop_group_to_source();
                let _ = cr.paint_with_alpha(alpha);
            }
            cr.restore().ok();
        }
        if interactive {
            self.frames.borrow_mut().insert(
                output,
                OutputFrame {
                    hits: frame.clone(),
                    scroll,
                    screen: (w, h),
                },
            );
            *self.frame.borrow_mut() = frame;
            self.frame_scroll.set(scroll);
            self.frame_screen.set((w, h));
        }
        pbox
    }
}

/// One card in its box `r`: the box, its header, and its body as its status says (a panel's card
/// or a desktop widget).
pub fn draw_card(
    cr: &cairo::Context,
    th: &Theme,
    pc: &Placed,
    cx: &Cx,
    status: Status,
    r: Rect,
    hits: &mut Hits,
) {
    // a card without its header only while it shows itself (Loading and Missing say
    // whose they are)
    let headed = pc.card.header(cx) || status != Status::Ready;
    let head = if headed { HEAD_H } else { 0.0 };
    let body = (
        r.0 + PAD_X - 8.0,
        r.1 + PAD_TOP + head,
        r.2 - 2.0 * (PAD_X - 8.0),
        r.3 - PAD_TOP - head - PAD_BOTTOM,
    );
    draw::card(cr, th, r.0, r.1, r.2, r.3);
    if headed {
        let title = pc
            .card
            .title(cx)
            .unwrap_or_else(|| pc.kind.title.to_string());
        draw_header(cr, th, r, &title, &pc.from);
    }
    match status {
        Status::Ready => {
            cr.save().ok();
            cr.rectangle(body.0 - 1.0, body.1 - 1.0, body.2 + 2.0, body.3 + 2.0);
            cr.clip();
            pc.card.draw(cr, cx, body, hits);
            cr.restore().ok();
        }
        Status::Loading => {
            draw::text(
                cr,
                body.0 + 8.0,
                body.1,
                &Text {
                    size: 12.0,
                    bold: false,
                    color: th.muted,
                    text: "Loading",
                },
            );
        }
        Status::Missing(why) => {
            let l = missing_layout(cr, body.2 - 16.0, &why);
            draw::set(cr, th.muted);
            cr.move_to((body.0 + 8.0).round(), body.1.round());
            pangocairo::functions::show_layout(cr, &l);
        }
        Status::Hidden => {}
    }
}

pub(super) fn header_title_max_w(card_w: f64, from_w: f64) -> (f64, f64) {
    let head_w = (card_w - 2.0 * PAD_X).max(40.0);
    // Keep at least half of the header for the title when the app name is long.
    let max_from = ((head_w - 12.0) * 0.45).max(0.0);
    let capped_from = from_w.min(max_from);
    let title_w = if capped_from > 0.0 {
        (head_w - capped_from - 12.0).max(40.0)
    } else {
        head_w
    };
    (capped_from, title_w)
}

pub(super) fn draw_header(cr: &cairo::Context, th: &Theme, r: Rect, title: &str, from: &str) {
    let title_t = Text {
        size: 15.0,
        bold: true,
        color: th.text,
        text: title,
    };
    let title_h = draw::measure(cr, &title_t).1;
    let from_w = if from.is_empty() {
        0.0
    } else {
        let from_t = Text {
            size: 12.0,
            bold: false,
            color: th.muted,
            text: from,
        };
        let (full_w, from_h) = draw::measure(cr, &from_t);
        let from_y = r.1 + PAD_TOP + ((title_h - from_h) * 0.65).max(0.0);
        let (capped, _) = header_title_max_w(r.2, full_w);
        if full_w <= capped {
            draw::text_right(cr, r.0 + r.2 - PAD_X, from_y, &from_t)
        } else {
            draw::text_max(cr, r.0 + r.2 - PAD_X - capped, from_y, capped, &from_t);
            capped
        }
    };
    let (_, title_w) = header_title_max_w(r.2, from_w);
    draw::text_max(cr, r.0 + PAD_X, r.1 + PAD_TOP, title_w, &title_t);
}

pub(super) fn missing_layout(cr: &cairo::Context, max_w: f64, why: &str) -> pango::Layout {
    draw::wrapped_layout(cr, draw::SIZE_SMALL, false, max_w.max(20.0), Some(2), why)
}

pub(super) fn wrapped_text_height(max_w: f64, text: &str) -> f64 {
    let Ok(surf) = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1) else {
        return 20.0;
    };
    let Ok(cr) = cairo::Context::new(&surf) else {
        return 20.0;
    };
    let l = missing_layout(&cr, max_w, text);
    (l.pixel_size().1 as f64).max(20.0)
}

pub(super) fn missing_height(card_width: f64, why: &str) -> f64 {
    wrapped_text_height(card_width - 2.0 * PAD_X, why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::tests::*;

    #[test]
    fn long_app_name_on_half_card_leaves_at_least_half_header_for_title() {
        let half_w = (380.0 - GAP) / 2.0;
        let head_w = half_w - 2.0 * PAD_X;
        let long_name = "Very Long Application Name Forty Charact";
        assert_eq!(long_name.chars().count(), 40);

        let th = Theme::from_config(&Config::from_text(""));
        let r0 = (40.0, 20.0, half_w, 100.0);
        let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 200).unwrap();
        {
            let cr = cairo::Context::new(&surf).unwrap();
            draw::grey_text_edges(&cr);
            let full_from_w = draw::measure(
                &cr,
                &Text {
                    size: 12.0,
                    bold: false,
                    color: th.muted,
                    text: long_name,
                },
            )
            .0;
            let (capped_from, title_w) = header_title_max_w(half_w, full_from_w);
            assert!(capped_from <= head_w * 0.45);
            assert!(
                title_w >= head_w * 0.5,
                "title width {title_w} must be at least half of header {head_w}"
            );
            draw_header(&cr, &th, r0, "Card", long_name);
        }
        surf.flush();
        // Verify no header text spills left of the card's left edge.
        let stride = surf.stride() as usize;
        let data = surf.data().unwrap();
        let out_x = (r0.0 - 4.0).max(0.0) as usize;
        let y_start = (r0.1 + PAD_TOP) as usize;
        let y_end = (r0.1 + PAD_TOP + HEAD_H) as usize;
        for y in y_start..y_end {
            let px = &data[y * stride + out_x * 4..y * stride + out_x * 4 + 4];
            assert_eq!(px, &[0, 0, 0, 0], "header overflowed left of card at y={y}");
        }
    }

    #[test]
    fn missing_reason_wraps_and_fits_at_half_width() {
        let longest = "Memory information is not available";
        let half_w = (380.0 - GAP) / 2.0;
        let body_text_w = half_w - 2.0 * PAD_X;
        let mh = missing_height(half_w, longest);
        assert!(
            mh > 20.0,
            "wrapped missing text height ({mh}) should exceed single-line 20 px"
        );

        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 200).unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        let l = missing_layout(&cr, body_text_w, longest);
        assert_eq!(l.line_count(), 2);
        assert!(
            !l.is_ellipsized(),
            "longest Missing string should fit in 2 lines without ellipsis at half width"
        );
    }

    #[test]
    fn private_cutout_rect_matches_when_panel_is_fading_in() {
        let mut sh = shell("SUPER+A top right 380 notifications/list");
        sh.notes = vec![crate::card::Note {
            id: 1,
            app: "Signal".into(),
            summary: "Secret".into(),
            body: "body".into(),
            actions: vec![],
            urgency: 1,
            time: "12:00".into(),
            private: true,
        }];
        let idx = sh
            .panels
            .iter()
            .position(|p| p.panel.name == "control")
            .unwrap();
        assert!(sh.open_panel(idx, false, Instant::now()));
        let draw_private = |sh: &Shell| {
            let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 800).unwrap();
            let cr = cairo::Context::new(&surf).unwrap();
            sh.draw(&cr, 1280.0, 800.0);
            sh.drawn_private.borrow().clone()
        };
        sh.open_ms = ARRIVE_MS / 2.0;
        let fading = draw_private(&sh);
        sh.open_ms = f64::INFINITY;
        let settled = draw_private(&sh);
        assert_eq!(fading.len(), 1);
        assert_eq!(
            fading, settled,
            "private notification cutout rect stays identical during fade-in"
        );
    }
}
