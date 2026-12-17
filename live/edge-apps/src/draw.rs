//! Drawing helpers for `edge-apps`, delegating shared Cairo/Pango primitives to `infynitae-ui`.

use crate::theme::{Rgba, Theme};
use cairo::Context;

pub const PAD_X: f64 = 18.0;
pub const PAD_Y: f64 = 16.0;

pub use infynitae_ui::draw::{
    measure, round_rect, search_icon, set, text, text_center, text_max, text_right, with_font,
    wrapped_layout, Text, SIZE_BODY, SIZE_NOTE, SIZE_SMALL, SIZE_TITLE,
};

pub fn with_measure_context<R>(f: impl FnOnce(&Context) -> R) -> R {
    infynitae_ui::draw::with_measure_context(f).expect("1x1 Cairo measure surface")
}

/// A module's card: its fill and its 1 px edge.
pub fn card(cr: &Context, t: &Theme, x: f64, y: f64, w: f64, h: f64) {
    round_rect(cr, x.round(), y.round(), w.round(), h.round(), t.corners);
    set(cr, t.card);
    let _ = cr.fill();
    round_rect(
        cr,
        x.round() + 0.5,
        y.round() + 0.5,
        w.round() - 1.0,
        h.round() - 1.0,
        (t.corners - 0.5).max(0.0),
    );
    set(cr, t.edge);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

/// Tests that sort pixels by colour: text edges in grey, whatever the machine's font smoothing.
#[cfg(test)]
pub fn grey_text_edges(cr: &Context) {
    let mut fo = cairo::FontOptions::new().unwrap();
    fo.set_antialias(cairo::Antialias::Gray);
    cr.set_font_options(&fo);
}

/// A thin bar (3 px): its track and the filled part, `part` 0..1.
#[allow(dead_code)]
pub fn bar(cr: &Context, th: &Theme, x: f64, y: f64, w: f64, part: f64, fill: Rgba) {
    round_rect(cr, x, y, w, 3.0, 1.5);
    set(cr, th.track);
    let _ = cr.fill();
    if part > 0.0 {
        round_rect(cr, x, y, (w * part.clamp(0.0, 1.0)).max(3.0), 3.0, 1.5);
        set(cr, fill);
        let _ = cr.fill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_font_changes_measured_and_wrapped_text_width() {
        let t_sans = Theme::from_config(&crate::config::Config::from_text(
            "FONT_NAME=\"sans-serif\"\n",
        ));
        let t_mono = Theme::from_config(&crate::config::Config::from_text(
            "FONT_NAME=\"monospace\"\n",
        ));
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 80).unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        let sample = Text {
            size: SIZE_BODY,
            bold: false,
            color: t_sans.text,
            text: "iiiiiiiiiiiiiiiiiiii",
        };
        let (w_sans, _) = with_font(&t_sans.font, || measure(&cr, &sample));
        let (w_mono, _) = with_font(&t_mono.font, || measure(&cr, &sample));
        assert_ne!(
            w_sans, w_mono,
            "different installed font families should measure differently"
        );
        let wrap_sans = with_font(&t_sans.font, || {
            wrapped_layout(&cr, SIZE_SMALL, false, 400.0, None, "iiiiiiiiiiiiiiiiiiii")
                .pixel_size()
                .0
        });
        let wrap_mono = with_font(&t_mono.font, || {
            wrapped_layout(&cr, SIZE_SMALL, false, 400.0, None, "iiiiiiiiiiiiiiiiiiii")
                .pixel_size()
                .0
        });
        assert_ne!(wrap_sans, wrap_mono);
    }
}
