//! Cairo/Pango drawing primitives (re-exported from `infynitae-ui`) and `files`-specific
//! 16 px / 1.6 px line icons. Every colour comes from `Look`.

use crate::look::Rgba;
use cairo::Context;
use std::f64::consts::PI;

pub use infynitae_ui::draw::{
    bar, fill_round_rect, hline, measure, round_rect, set, stroke_round_rect, text, text_center,
    text_index_x, text_max, text_right, text_wrapped_clipped, text_x_to_index, vline, with_font,
    with_measure_context, wrapped, Text, SIZE_BODY, SIZE_NOTE, SIZE_SMALL, SIZE_TITLE,
};

/// 16 px / 1.6 px stroke line icons matching `docs/mockups/file-picker.html`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Back,
    Forward,
    Up,
    Search,
    Preview,
    Hidden,
    NewFolder,
    Close,
    Clock,
    Home,
    Folder,
    Drive,
    Usb,
    File,
    Image,
    TextFile,
    ChevronDown,
    Check,
    Trash,
    SplitView,
    GridView,
    Plus,
}

pub fn icon(cr: &Context, ic: Icon, x: f64, y: f64, color: Rgba) {
    cr.new_path();
    cr.set_line_width(1.6);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    set(cr, color);
    let (ox, oy) = (x.round(), y.round());
    match ic {
        Icon::Back => {
            cr.move_to(ox + 10.0, oy + 3.5);
            cr.line_to(ox + 5.5, oy + 8.0);
            cr.line_to(ox + 10.0, oy + 12.5);
            let _ = cr.stroke();
        }
        Icon::Forward => {
            cr.move_to(ox + 6.0, oy + 3.5);
            cr.line_to(ox + 10.5, oy + 8.0);
            cr.line_to(ox + 6.0, oy + 12.5);
            let _ = cr.stroke();
        }
        Icon::Up => {
            cr.move_to(ox + 8.0, oy + 12.5);
            cr.line_to(ox + 8.0, oy + 4.0);
            let _ = cr.stroke();
            cr.move_to(ox + 4.5, oy + 7.5);
            cr.line_to(ox + 8.0, oy + 4.0);
            cr.line_to(ox + 11.5, oy + 7.5);
            let _ = cr.stroke();
        }
        Icon::Search => {
            cr.new_sub_path();
            cr.arc(ox + 7.0, oy + 7.0, 4.5, 0.0, 2.0 * PI);
            let _ = cr.stroke();
            cr.move_to(ox + 10.5, oy + 10.5);
            cr.line_to(ox + 14.0, oy + 14.0);
            let _ = cr.stroke();
        }
        Icon::Preview => {
            round_rect(cr, ox + 2.0, oy + 3.0, 12.0, 10.0, 1.5);
            let _ = cr.stroke();
            cr.move_to(ox + 10.0, oy + 3.0);
            cr.line_to(ox + 10.0, oy + 13.0);
            let _ = cr.stroke();
        }
        Icon::Hidden => {
            cr.move_to(ox + 2.0, oy + 8.0);
            cr.curve_to(ox + 4.4, oy + 4.0, ox + 11.6, oy + 4.0, ox + 14.0, oy + 8.0);
            cr.curve_to(
                ox + 11.6,
                oy + 12.0,
                ox + 4.4,
                oy + 12.0,
                ox + 2.0,
                oy + 8.0,
            );
            let _ = cr.stroke();
            cr.new_sub_path();
            cr.arc(ox + 8.0, oy + 8.0, 1.8, 0.0, 2.0 * PI);
            let _ = cr.stroke();
        }
        Icon::NewFolder => {
            draw_folder_outline(cr, ox, oy);
            cr.move_to(ox + 8.0, oy + 7.6);
            cr.line_to(ox + 8.0, oy + 11.4);
            cr.move_to(ox + 6.1, oy + 9.5);
            cr.line_to(ox + 9.9, oy + 9.5);
            let _ = cr.stroke();
        }
        Icon::Close => {
            cr.move_to(ox + 4.0, oy + 4.0);
            cr.line_to(ox + 12.0, oy + 12.0);
            cr.move_to(ox + 12.0, oy + 4.0);
            cr.line_to(ox + 4.0, oy + 12.0);
            let _ = cr.stroke();
        }
        Icon::Clock => {
            cr.new_sub_path();
            cr.arc(ox + 8.0, oy + 8.0, 5.5, 0.0, 2.0 * PI);
            let _ = cr.stroke();
            cr.move_to(ox + 8.0, oy + 5.0);
            cr.line_to(ox + 8.0, oy + 8.2);
            cr.line_to(ox + 10.2, oy + 9.5);
            let _ = cr.stroke();
        }
        Icon::Home => {
            cr.move_to(ox + 2.5, oy + 7.5);
            cr.line_to(ox + 8.0, oy + 3.0);
            cr.line_to(ox + 13.5, oy + 7.5);
            let _ = cr.stroke();
            cr.move_to(ox + 4.2, oy + 6.8);
            cr.line_to(ox + 4.2, oy + 13.0);
            cr.line_to(ox + 11.8, oy + 13.0);
            cr.line_to(ox + 11.8, oy + 6.8);
            let _ = cr.stroke();
        }
        Icon::Folder => {
            draw_folder_outline(cr, ox, oy);
        }
        Icon::Drive => {
            round_rect(cr, ox + 1.5, oy + 3.5, 13.0, 9.0, 1.5);
            let _ = cr.stroke();
            cr.move_to(ox + 4.0, oy + 9.5);
            cr.line_to(ox + 8.5, oy + 9.5);
            let _ = cr.stroke();
            cr.new_sub_path();
            cr.arc(ox + 11.5, oy + 9.5, 0.8, 0.0, 2.0 * PI);
            let _ = cr.fill();
        }
        Icon::Usb => {
            round_rect(cr, ox + 1.5, oy + 4.5, 9.0, 7.0, 1.0);
            let _ = cr.stroke();
            cr.rectangle(ox + 10.5, oy + 5.5, 4.0, 5.0);
            let _ = cr.stroke();
        }
        Icon::File => {
            draw_doc_outline(cr, ox, oy);
        }
        Icon::Image => {
            round_rect(cr, ox + 2.0, oy + 3.0, 12.0, 10.0, 1.5);
            let _ = cr.stroke();
            cr.new_sub_path();
            cr.arc(ox + 5.5, oy + 6.2, 1.0, 0.0, 2.0 * PI);
            let _ = cr.fill();
            cr.move_to(ox + 3.0, oy + 11.5);
            cr.line_to(ox + 6.5, oy + 8.5);
            cr.line_to(ox + 9.0, oy + 10.5);
            cr.line_to(ox + 11.0, oy + 8.8);
            cr.line_to(ox + 13.0, oy + 11.5);
            let _ = cr.stroke();
        }
        Icon::TextFile => {
            draw_doc_outline(cr, ox, oy);
            cr.move_to(ox + 5.5, oy + 8.5);
            cr.line_to(ox + 10.5, oy + 8.5);
            cr.move_to(ox + 5.5, oy + 11.0);
            cr.line_to(ox + 9.0, oy + 11.0);
            let _ = cr.stroke();
        }
        Icon::ChevronDown => {
            cr.move_to(ox + 4.5, oy + 6.5);
            cr.line_to(ox + 8.0, oy + 10.0);
            cr.line_to(ox + 11.5, oy + 6.5);
            let _ = cr.stroke();
        }
        Icon::Check => {
            cr.move_to(ox + 3.5, oy + 8.5);
            cr.line_to(ox + 6.5, oy + 11.5);
            cr.line_to(ox + 12.5, oy + 5.0);
            let _ = cr.stroke();
        }
        Icon::Trash => {
            cr.move_to(ox + 3.0, oy + 4.5);
            cr.line_to(ox + 13.0, oy + 4.5);
            cr.move_to(ox + 6.0, oy + 4.5);
            cr.line_to(ox + 6.5, oy + 2.8);
            cr.line_to(ox + 9.5, oy + 2.8);
            cr.line_to(ox + 10.0, oy + 4.5);
            let _ = cr.stroke();
            cr.move_to(ox + 4.2, oy + 4.5);
            cr.line_to(ox + 4.8, oy + 13.0);
            cr.line_to(ox + 11.2, oy + 13.0);
            cr.line_to(ox + 11.8, oy + 4.5);
            let _ = cr.stroke();
            cr.move_to(ox + 6.8, oy + 7.2);
            cr.line_to(ox + 6.8, oy + 10.8);
            cr.move_to(ox + 9.2, oy + 7.2);
            cr.line_to(ox + 9.2, oy + 10.8);
            let _ = cr.stroke();
        }
        Icon::SplitView => {
            round_rect(cr, ox + 2.0, oy + 3.0, 12.0, 10.0, 1.5);
            let _ = cr.stroke();
            cr.move_to(ox + 8.0, oy + 3.0);
            cr.line_to(ox + 8.0, oy + 13.0);
            let _ = cr.stroke();
        }
        Icon::GridView => {
            for &(dx, dy) in &[(2.5, 2.5), (9.0, 2.5), (2.5, 9.0), (9.0, 9.0)] {
                round_rect(cr, ox + dx, oy + dy, 4.5, 4.5, 1.0);
                let _ = cr.stroke();
            }
        }
        Icon::Plus => {
            cr.move_to(ox + 8.0, oy + 3.5);
            cr.line_to(ox + 8.0, oy + 12.5);
            cr.move_to(ox + 3.5, oy + 8.0);
            cr.line_to(ox + 12.5, oy + 8.0);
            let _ = cr.stroke();
        }
    }
}

fn draw_folder_outline(cr: &Context, ox: f64, oy: f64) {
    cr.move_to(ox + 2.0, oy + 4.5);
    cr.line_to(ox + 6.0, oy + 4.5);
    cr.line_to(ox + 7.4, oy + 6.0);
    cr.line_to(ox + 14.0, oy + 6.0);
    cr.line_to(ox + 14.0, oy + 12.5);
    cr.line_to(ox + 2.0, oy + 12.5);
    cr.close_path();
    let _ = cr.stroke();
}

fn draw_doc_outline(cr: &Context, ox: f64, oy: f64) {
    cr.move_to(ox + 3.5, oy + 2.5);
    cr.line_to(ox + 9.5, oy + 2.5);
    cr.line_to(ox + 12.5, oy + 5.5);
    cr.line_to(ox + 12.5, oy + 13.5);
    cr.line_to(ox + 3.5, oy + 13.5);
    cr.close_path();
    let _ = cr.stroke();
    cr.move_to(ox + 9.5, oy + 2.5);
    cr.line_to(ox + 9.5, oy + 5.5);
    cr.line_to(ox + 12.5, oy + 5.5);
    let _ = cr.stroke();
}
