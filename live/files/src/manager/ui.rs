//! Cairo/Pango renderer and hit-test layout for standalone file manager mode.
//! Every colour, corner radius, and font comes from `Look` (reusing shared widgets from `crate::ui`).

use crate::added;
use crate::draw::{self, Icon, Text, SIZE_BODY, SIZE_NOTE, SIZE_SMALL, SIZE_TITLE};
use crate::fs_list::{format_modified, format_modified_at, format_size, SortColumn, SortOrder};
use crate::look::Look;
use crate::manager::launch::ClipboardMode;
use crate::manager::ops::{ConflictChoice, JobKind, PropertiesInfo};
use crate::manager::search::SearchScope;
use crate::manager::state::{
    ActiveJobState, ContextMenuAction, ContextMenuState, InlineBar, ManagerFocus,
    ManagerPlaceTarget, ManagerState, PaneId, PaneLocation, PaneState, ViewMode,
};
use crate::ui::{
    draw_button, draw_entry_icon, draw_icon_button, draw_place_heading, draw_place_icon,
    draw_place_row_bg, draw_preview_content, draw_text_input_inner, ButtonStyle, CursorKind, Rect,
};
use cairo::Context;
use std::path::PathBuf;

pub const DEFAULT_MGR_W: u32 = 1040;
pub const DEFAULT_MGR_H: u32 = 640;
pub const MIN_MGR_W: u32 = 560;
pub const MIN_MGR_H: u32 = 420;

const TAB_BAR_H: f64 = 38.0;
const TOOLBAR_H: f64 = 44.0;
const PANE_HEAD_H: f64 = 30.0;
const TRASH_BAR_H: f64 = 36.0;
const INLINE_BAR_H: f64 = 42.0;
const CONFLICT_BAR_H: f64 = 52.0;
const COL_HEAD_H: f64 = 28.0;
const ROW_H: f64 = 34.0;
const SUBTITLE_ROW_H: f64 = 44.0;
const PROGRESS_H: f64 = 54.0;
const STATUS_H: f64 = 28.0;
const PREVIEW_W: f64 = 224.0;
const DRIVE_ALERT_THRESHOLD: f64 = 0.90;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagerHit {
    WindowDrag,
    CloseWindow,
    SelectTab(usize),
    CloseTab(usize),
    NewTabBtn,
    BackBtn,
    ForwardBtn,
    UpBtn,
    Breadcrumb(PaneId, PathBuf),
    PathBarEdit(PaneId),
    PathInput,
    SearchInput,
    SearchClear,
    SearchScopeToggle,
    ToggleViewMode,
    ToggleSplit,
    TogglePreview,
    ToggleHidden,
    NewFolderBtn,
    Place(ManagerPlaceTarget),
    FocusPane(PaneId),
    SortCol(PaneId, SortColumn),
    PaneBackground(PaneId),
    FileRow(PaneId, usize),
    TrashRestoreBtn,
    TrashEmptyBtn,
    InlineInput,
    InlineConfirm,
    InlineAlternate,
    InlineCancel,
    ConflictChoice(ConflictChoice),
    ConflictApplyAll,
    JobTogglePause,
    JobCancel,
    UndoBtn,
    ContextBackdrop,
    ContextMenuBg,
    ContextItem(usize, ContextMenuAction),
    PropertiesClose,
    ModalBackdrop,
}

#[derive(Clone, Debug)]
pub struct ManagerHitTarget {
    pub rect: Rect,
    pub action: ManagerHit,
    pub cursor: CursorKind,
}

#[derive(Clone, Debug, Default)]
pub struct ManagerLayoutHits {
    pub targets: Vec<ManagerHitTarget>,
    pub places_rect: Option<Rect>,
    pub places_max_scroll: f64,
    pub left_list_rect: Option<Rect>,
    pub left_max_scroll: f64,
    pub left_row_h: f64,
    pub left_grid_cols: usize,
    pub right_list_rect: Option<Rect>,
    pub right_max_scroll: f64,
    pub right_row_h: f64,
    pub right_grid_cols: usize,
    pub missing_thumbs: Vec<(PathBuf, i64)>,
    pub text_boxes: Vec<(ManagerFocus, Rect, f64, bool)>,
    pub tooltips: Vec<(Rect, &'static str)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridMetrics {
    pub cols: usize,
    pub tile_w: f64,
    pub tile_h: f64,
    pub gap: f64,
    pub pad: f64,
}

pub fn compute_grid_metrics(area_w: f64) -> GridMetrics {
    let pad = 10.0;
    let gap = 8.0;
    let min_tile_w = 112.0;
    let tile_h = 132.0;
    let usable = (area_w - pad * 2.0).max(min_tile_w);
    let cols = (((usable + gap) / (min_tile_w + gap)).floor() as usize).max(1);
    let tile_w = ((usable - gap * (cols.saturating_sub(1)) as f64) / cols as f64)
        .floor()
        .max(80.0);
    GridMetrics {
        cols,
        tile_w,
        tile_h,
        gap,
        pad,
    }
}

pub fn grid_tile_rect(list_r: Rect, m: &GridMetrics, idx: usize, scroll: f64) -> Rect {
    let col = idx % m.cols;
    let row = idx / m.cols;
    let x = list_r.x + m.pad + col as f64 * (m.tile_w + m.gap);
    let y = list_r.y + m.pad + row as f64 * (m.tile_h + m.gap) - scroll;
    Rect::new(x, y, m.tile_w, m.tile_h)
}

impl ManagerLayoutHits {
    fn push(&mut self, rect: Rect, action: ManagerHit, cursor: CursorKind) {
        self.targets.push(ManagerHitTarget {
            rect,
            action,
            cursor,
        });
    }

    pub fn hit_test(&self, px: f64, py: f64) -> Option<&ManagerHitTarget> {
        self.targets.iter().rev().find(|t| t.rect.contains(px, py))
    }
}

pub fn render(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    w: f64,
    h: f64,
    hover_pos: Option<(f64, f64)>,
    dnd_hover: Option<Rect>,
) -> ManagerLayoutHits {
    let mut hits = ManagerLayoutHits::default();

    draw::with_font(&look.font, || {
        // Opaque window background painted with Operator::Source so stale SHM pixels are
        // overwritten in one pass without a separate full-buffer zeroing memset.
        let _ = cr.save();
        cr.set_operator(cairo::Operator::Source);
        draw::set(cr, look.window_bg());
        let _ = cr.paint();
        let _ = cr.restore();

        // 1. Tab strip / header
        draw_tab_bar(cr, look, state, w, hover_pos, &mut hits);
        draw::hline(cr, 0.0, TAB_BAR_H - 1.0, w, look.edge);

        // 2. Toolbar
        let tb_y = TAB_BAR_H;
        draw_toolbar(cr, look, state, w, tb_y, hover_pos, &mut hits);
        draw::hline(cr, 0.0, tb_y + TOOLBAR_H - 1.0, w, look.edge);

        // 3. Reserve bottom sections (status bar + optional progress panel)
        let mut bottom_y = h - STATUS_H;
        let status_r = Rect::new(0.0, bottom_y, w, STATUS_H);

        let progress_r = if state.active_job.is_some() {
            bottom_y -= PROGRESS_H;
            Some(Rect::new(0.0, bottom_y, w, PROGRESS_H))
        } else {
            None
        };

        // 4. Body: Places | Main (1 or 2 panes) | Optional Preview
        let body_y = tb_y + TOOLBAR_H;
        let body_h = (bottom_y - body_y).max(60.0);
        let places_w = if w < 720.0 { 148.0 } else { 184.0 };
        let preview_min_w = if state.is_split() { 940.0 } else { 700.0 };
        let show_preview = state.preview_open && w >= preview_min_w;
        let preview_w = if show_preview { PREVIEW_W } else { 0.0 };
        let main_w = (w - places_w - preview_w).max(200.0);

        let places_r = Rect::new(0.0, body_y, places_w, body_h);
        draw_places(cr, look, state, places_r, hover_pos, &mut hits);
        draw::vline(cr, places_w - 1.0, body_y, body_h, look.edge);

        let main_r = Rect::new(places_w, body_y, main_w, body_h);
        draw_main_area(cr, look, state, main_r, hover_pos, &mut hits);

        if show_preview {
            let prev_r = Rect::new(places_w + main_w, body_y, preview_w, body_h);
            draw::vline(cr, prev_r.x, body_y, body_h, look.edge);
            draw_preview_content(cr, look, &state.preview, prev_r);
        }

        // 5. Bottom progress panel and status bar
        if let (Some(r), Some(ref job)) = (progress_r, &state.active_job) {
            draw::hline(cr, 0.0, r.y, w, look.edge);
            draw_progress_panel(cr, look, job, r, hover_pos, &mut hits);
        }
        draw::hline(cr, 0.0, status_r.y, w, look.edge);
        draw_status_bar(cr, look, state, status_r, hover_pos, &mut hits);

        // 5b. Drag-and-drop hover outline
        if let Some(r) = dnd_hover {
            draw_dnd_highlight(cr, look, r);
        }

        // 6. Overlays (Properties card, Right-click Context Menu)
        if let Some(ref props) = state.properties {
            draw_properties_card(cr, look, props, w, h, hover_pos, &mut hits);
        }
        if let Some(ref menu) = state.context_menu {
            draw_context_menu(cr, look, menu, w, h, hover_pos, &mut hits);
        }
    });

    hits
}

fn draw_dnd_highlight(cr: &Context, look: &Look, r: Rect) {
    let inset = 1.0;
    let x = r.x.round() + inset;
    let y = r.y.round() + inset;
    let w = (r.w.round() - inset * 2.0).max(0.0);
    let h = (r.h.round() - inset * 2.0).max(0.0);
    draw::round_rect(cr, x, y, w, h, look.small_radius);
    draw::set(cr, look.accent);
    cr.set_line_width(2.0);
    let _ = cr.stroke();
}

fn draw_tab_bar(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    w: f64,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    let head_r = Rect::new(0.0, 0.0, w, TAB_BAR_H);
    hits.push(head_r, ManagerHit::WindowDrag, CursorKind::Default);

    // Window close button on the right
    let close_r = Rect::new(w - 10.0 - 26.0, (TAB_BAR_H - 26.0) * 0.5, 26.0, 26.0);
    let close_hov = hover_pos.is_some_and(|(px, py)| close_r.contains(px, py));
    if close_hov {
        draw::fill_round_rect(
            cr,
            close_r.x,
            close_r.y,
            close_r.w,
            close_r.h,
            look.small_radius,
            look.hover_fill(),
        );
    }
    draw::icon(
        cr,
        Icon::Close,
        close_r.x + 5.0,
        close_r.y + 5.0,
        if close_hov { look.text } else { look.muted },
    );
    hits.push(close_r, ManagerHit::CloseWindow, CursorKind::Pointer);
    hits.tooltips.push((close_r, "Close"));

    // Tabs + New Tab button on the left
    let avail_w = (close_r.x - 44.0).max(80.0);
    let tab_count = state.tabs.len().max(1);
    let tab_w = (avail_w / tab_count as f64).clamp(76.0, 176.0);
    let mut x = 8.0;
    let tab_y = 5.0;
    let tab_h = TAB_BAR_H - 9.0;

    for (i, tab) in state.tabs.iter().enumerate() {
        if x + 40.0 > close_r.x - 32.0 {
            break;
        }
        let tw = tab_w.min(close_r.x - 32.0 - x);
        let tr = Rect::new(x, tab_y, tw, tab_h);
        let active = i == state.active_tab;
        let hov = hover_pos.is_some_and(|(px, py)| tr.contains(px, py));

        if active {
            draw::fill_round_rect(
                cr,
                tr.x,
                tr.y,
                tr.w,
                tr.h,
                look.small_radius,
                look.chosen_fill(),
            );
            // Accent underline marking active tab
            draw::set(cr, look.accent);
            cr.rectangle(tr.x + 6.0, TAB_BAR_H - 3.0, (tr.w - 12.0).max(4.0), 2.0);
            let _ = cr.fill();
        } else if hov {
            draw::fill_round_rect(
                cr,
                tr.x,
                tr.y,
                tr.w,
                tr.h,
                look.small_radius,
                look.hover_fill(),
            );
        }

        let show_close = state.tabs.len() > 1;
        let title = tab.title(state.home.as_deref());
        let text_max_w = (tr.w - 16.0 - if show_close { 20.0 } else { 0.0 }).max(16.0);
        draw::text_max(
            cr,
            tr.x + 10.0,
            tr.y + (tr.h - 15.0) * 0.5,
            text_max_w,
            &Text {
                size: SIZE_SMALL,
                bold: active,
                color: if active { look.accent_text } else { look.text },
                text: &title,
            },
        );
        hits.push(tr, ManagerHit::SelectTab(i), CursorKind::Pointer);

        if show_close {
            let cx = Rect::new(tr.x + tr.w - 22.0, tr.y + (tr.h - 20.0) * 0.5, 20.0, 20.0);
            let chov = hover_pos.is_some_and(|(px, py)| cx.contains(px, py));
            if chov {
                draw::fill_round_rect(
                    cr,
                    cx.x,
                    cx.y,
                    cx.w,
                    cx.h,
                    look.small_radius,
                    look.hover_fill(),
                );
            }
            draw::icon(
                cr,
                Icon::Close,
                cx.x + 2.0,
                cx.y + 2.0,
                if chov { look.text } else { look.muted },
            );
            hits.push(cx, ManagerHit::CloseTab(i), CursorKind::Pointer);
        }

        x += tw + 4.0;
    }

    let plus_r = Rect::new(x, (TAB_BAR_H - 26.0) * 0.5, 26.0, 26.0);
    if plus_r.x + plus_r.w < close_r.x - 4.0 {
        let phov = hover_pos.is_some_and(|(px, py)| plus_r.contains(px, py));
        if phov {
            draw::fill_round_rect(
                cr,
                plus_r.x,
                plus_r.y,
                plus_r.w,
                plus_r.h,
                look.small_radius,
                look.hover_fill(),
            );
        }
        draw::icon(
            cr,
            Icon::Plus,
            plus_r.x + 5.0,
            plus_r.y + 5.0,
            if phov { look.text } else { look.muted },
        );
        hits.push(plus_r, ManagerHit::NewTabBtn, CursorKind::Pointer);
        hits.tooltips.push((plus_r, "New tab"));
    }
}

fn draw_toolbar(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    w: f64,
    y: f64,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    let active_pane = state.active_pane();
    let active_id = state.current_tab().active_pane;
    let btn_y = y + (TOOLBAR_H - 28.0) * 0.5;
    let field_y = y + (TOOLBAR_H - 30.0) * 0.5;
    let mut x = 12.0;

    let nav_items = [
        (
            Icon::Back,
            active_pane.can_go_back(),
            ManagerHit::BackBtn,
            "Back",
        ),
        (
            Icon::Forward,
            active_pane.can_go_forward(),
            ManagerHit::ForwardBtn,
            "Forward",
        ),
        (Icon::Up, active_pane.can_go_up(), ManagerHit::UpBtn, "Up"),
    ];
    for (ic, enabled, action, tip) in nav_items {
        let r = Rect::new(x, btn_y, 28.0, 28.0);
        draw_icon_button(cr, look, r, ic, enabled, false, hover_pos);
        hits.tooltips.push((r, tip));
        if enabled {
            hits.push(r, action, CursorKind::Pointer);
        }
        x += 30.0;
    }
    x += 6.0;

    // Right-side tools: Grid/List View, Split View, Preview, Hidden, New folder
    let tools_w = 5.0 * 30.0;
    let tools_x = w - 12.0 - tools_w + 2.0;
    let in_dir = matches!(active_pane.location, PaneLocation::Dir(_));
    let view_tip = if active_pane.view_mode == ViewMode::Grid {
        "List view"
    } else {
        "Grid view"
    };
    let tool_items = [
        (
            Icon::GridView,
            true,
            active_pane.view_mode == ViewMode::Grid,
            ManagerHit::ToggleViewMode,
            view_tip,
        ),
        (
            Icon::SplitView,
            true,
            state.is_split(),
            ManagerHit::ToggleSplit,
            "Split view",
        ),
        (
            Icon::Preview,
            true,
            state.preview_open,
            ManagerHit::TogglePreview,
            "Preview",
        ),
        (
            Icon::Hidden,
            !active_pane.in_trash(),
            active_pane.show_hidden,
            ManagerHit::ToggleHidden,
            "Show hidden files",
        ),
        (
            Icon::NewFolder,
            in_dir,
            matches!(state.inline_bar, Some(InlineBar::NewFolder(_))),
            ManagerHit::NewFolderBtn,
            "New folder",
        ),
    ];
    for (i, (ic, enabled, pressed, action, tip)) in tool_items.into_iter().enumerate() {
        let r = Rect::new(tools_x + i as f64 * 30.0, btn_y, 28.0, 28.0);
        draw_icon_button(cr, look, r, ic, enabled, pressed, hover_pos);
        hits.tooltips.push((r, tip));
        if enabled {
            hits.push(r, action, CursorKind::Pointer);
        }
    }

    // Search field with "All" global search scope toggle
    let search_w = if w < 720.0 { 164.0 } else { 232.0 };
    let search_x = tools_x - 8.0 - search_w;
    let search_r = Rect::new(search_x, field_y, search_w, 30.0);
    let search_focused = state.focus == ManagerFocus::Search;
    let is_all_scope = active_pane.search_scope == SearchScope::All;
    draw::fill_round_rect(
        cr,
        search_r.x,
        search_r.y,
        search_r.w,
        search_r.h,
        look.small_radius,
        look.box_fill(),
    );
    draw::stroke_round_rect(
        cr,
        search_r.x,
        search_r.y,
        search_r.w,
        search_r.h,
        look.small_radius,
        if search_focused || is_all_scope {
            look.accent
        } else {
            look.edge
        },
    );
    draw::icon(
        cr,
        Icon::Search,
        search_r.x + 7.0,
        search_r.y + 7.0,
        if is_all_scope {
            look.accent_text
        } else {
            look.muted
        },
    );
    let scope_w = 28.0;
    let clear_w = if active_pane.search_input.is_empty() {
        0.0
    } else {
        22.0
    };
    let right_controls_w = scope_w + clear_w + 8.0;
    let search_text_r = Rect::new(
        search_r.x + 26.0,
        search_r.y,
        (search_r.w - 26.0 - right_controls_w).max(20.0),
        search_r.h,
    );
    draw_text_input_inner(
        cr,
        look,
        &active_pane.search_input,
        search_text_r,
        SIZE_SMALL,
        search_focused,
        if is_all_scope {
            "Search all files"
        } else {
            "Filter folder"
        },
        false,
    );
    hits.push(search_r, ManagerHit::SearchInput, CursorKind::Text);
    hits.text_boxes
        .push((ManagerFocus::Search, search_text_r, SIZE_SMALL, false));

    let scope_x = search_r.x + search_r.w - 4.0 - clear_w - scope_w;
    let scope_r = Rect::new(scope_x, search_r.y + 4.0, scope_w, 22.0);
    let scope_hov = hover_pos.is_some_and(|(px, py)| scope_r.contains(px, py));
    if is_all_scope {
        draw::fill_round_rect(
            cr,
            scope_r.x,
            scope_r.y,
            scope_r.w,
            scope_r.h,
            look.small_radius,
            look.chosen_fill(),
        );
    } else if scope_hov {
        draw::fill_round_rect(
            cr,
            scope_r.x,
            scope_r.y,
            scope_r.w,
            scope_r.h,
            look.small_radius,
            look.hover_fill(),
        );
    }
    draw::stroke_round_rect(
        cr,
        scope_r.x,
        scope_r.y,
        scope_r.w,
        scope_r.h,
        look.small_radius,
        if is_all_scope { look.accent } else { look.edge },
    );
    draw::text_center(
        cr,
        scope_r.x + scope_r.w * 0.5,
        scope_r.y + 4.0,
        &Text {
            size: SIZE_NOTE,
            bold: is_all_scope,
            color: if is_all_scope {
                look.accent_text
            } else if scope_hov {
                look.text
            } else {
                look.muted
            },
            text: "All",
        },
    );
    hits.push(scope_r, ManagerHit::SearchScopeToggle, CursorKind::Pointer);

    if !active_pane.search_input.is_empty() {
        let cr_btn = Rect::new(search_r.x + search_r.w - 24.0, search_r.y + 3.0, 22.0, 24.0);
        if hover_pos.is_some_and(|(px, py)| cr_btn.contains(px, py)) {
            draw::fill_round_rect(
                cr,
                cr_btn.x,
                cr_btn.y,
                cr_btn.w,
                cr_btn.h,
                look.small_radius,
                look.hover_fill(),
            );
        }
        draw::icon(cr, Icon::Close, cr_btn.x + 3.0, cr_btn.y + 4.0, look.muted);
        hits.push(cr_btn, ManagerHit::SearchClear, CursorKind::Pointer);
    }

    // Path bar (breadcrumbs or Ctrl+L edit)
    let path_w = (search_x - 8.0 - x).max(120.0);
    let path_r = Rect::new(x, field_y, path_w, 30.0);
    draw_path_bar(
        cr,
        look,
        state,
        active_id,
        active_pane,
        path_r,
        true,
        hover_pos,
        hits,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_path_bar(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    pane_id: PaneId,
    pane: &PaneState,
    path_r: Rect,
    allow_edit: bool,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    let is_editing = allow_edit && pane.path_editing;
    let is_active_pane = state.current_tab().active_pane == pane_id;
    let border = if is_editing || (!allow_edit && is_active_pane) {
        look.accent
    } else {
        look.edge
    };
    draw::fill_round_rect(
        cr,
        path_r.x,
        path_r.y,
        path_r.w,
        path_r.h,
        look.small_radius,
        look.box_fill(),
    );
    draw::stroke_round_rect(
        cr,
        path_r.x,
        path_r.y,
        path_r.w,
        path_r.h,
        look.small_radius,
        border,
    );

    if is_editing {
        let inner = Rect::new(path_r.x + 8.0, path_r.y, path_r.w - 16.0, path_r.h);
        draw_text_input_inner(
            cr,
            look,
            &pane.path_input,
            inner,
            SIZE_SMALL,
            state.focus == ManagerFocus::PathEdit,
            "/path/to/folder",
            true,
        );
        hits.push(path_r, ManagerHit::PathInput, CursorKind::Text);
        hits.text_boxes
            .push((ManagerFocus::PathEdit, inner, SIZE_SMALL, true));
        return;
    }

    hits.push(
        path_r,
        if allow_edit {
            ManagerHit::PathBarEdit(pane_id)
        } else {
            ManagerHit::FocusPane(pane_id)
        },
        if allow_edit {
            CursorKind::Text
        } else {
            CursorKind::Pointer
        },
    );

    let crumbs = pane.breadcrumbs(state.home.as_deref(), &state.places);
    let _ = cr.save();
    cr.rectangle(
        path_r.x + 4.0,
        path_r.y + 1.0,
        (path_r.w - 8.0).max(0.0),
        (path_r.h - 2.0).max(0.0),
    );
    cr.clip();

    let mut widths = Vec::with_capacity(crumbs.len());
    for (i, (label, _)) in crumbs.iter().enumerate() {
        let t = Text {
            size: SIZE_SMALL,
            bold: i + 1 == crumbs.len(),
            color: look.text,
            text: label,
        };
        widths.push(draw::measure(cr, &t).0 + 12.0);
    }
    let sep_w = 12.0;
    let max_inner = path_r.w - 16.0;
    let mut start = 0usize;
    let total_w = |s: usize| -> f64 {
        let count = crumbs.len() - s;
        widths[s..].iter().sum::<f64>() + count.saturating_sub(1) as f64 * sep_w
    };
    while start + 1 < crumbs.len() && total_w(start) > max_inner {
        start += 1;
    }

    let mut cx = path_r.x + 6.0;
    let btn_h = (path_r.h - 6.0).max(18.0);
    let btn_y = path_r.y + (path_r.h - btn_h) * 0.5;
    for i in start..crumbs.len() {
        let (ref label, ref path) = crumbs[i];
        let is_last = i + 1 == crumbs.len();
        if i > start {
            draw::text(
                cr,
                cx + 3.0,
                path_r.y + (path_r.h - 14.0) * 0.5,
                &Text {
                    size: SIZE_NOTE,
                    bold: false,
                    color: look.muted,
                    text: "/",
                },
            );
            cx += sep_w;
        }
        let bw = widths[i].min((path_r.x + path_r.w - 6.0 - cx).max(24.0));
        let br = Rect::new(cx, btn_y, bw, btn_h);
        let hov = hover_pos.is_some_and(|(px, py)| br.contains(px, py));
        if hov && !path.as_os_str().is_empty() {
            draw::fill_round_rect(
                cr,
                br.x,
                br.y,
                br.w,
                br.h,
                look.small_radius,
                look.hover_fill(),
            );
        }
        draw::text_max(
            cr,
            br.x + 6.0,
            br.y + (br.h - 15.0) * 0.5,
            (br.w - 12.0).max(8.0),
            &Text {
                size: SIZE_SMALL,
                bold: is_last,
                color: if is_last || hov {
                    look.text
                } else {
                    look.muted
                },
                text: label,
            },
        );
        if !path.as_os_str().is_empty() {
            hits.push(
                br,
                ManagerHit::Breadcrumb(pane_id, path.clone()),
                CursorKind::Pointer,
            );
        }
        cx += bw;
    }
    let _ = cr.restore();
}

fn clip_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn draw_places(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    r: Rect,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    hits.places_rect = Some(r);
    let _ = cr.save();
    cr.rectangle(r.x, r.y, r.w - 1.0, r.h);
    cr.clip();

    let active_pane = state.active_pane();
    let pad = 8.0;
    let item_w = r.w - pad * 2.0 - 1.0;
    let mut y = r.y + 8.0 - state.places_scroll;
    let start_y = y;
    let mut item_idx = 0usize;

    // 1. Recent
    draw_place_heading(cr, look, r.x + pad + 8.0, y, "Recent");
    y += 22.0;
    {
        let row_r = Rect::new(r.x + pad, y, item_w, 30.0);
        let active = active_pane.in_recent();
        let kbd = state.focus == ManagerFocus::Places && state.place_cursor == item_idx;
        let hov = hover_pos.is_some_and(|(px, py)| row_r.contains(px, py) && r.contains(px, py));
        draw_place_row_bg(cr, look, row_r, active, hov, kbd);
        draw::icon(
            cr,
            Icon::Clock,
            row_r.x + 8.0,
            row_r.y + 7.0,
            if active { look.accent_text } else { look.muted },
        );
        draw::text_max(
            cr,
            row_r.x + 30.0,
            row_r.y + 6.0,
            item_w - 36.0,
            &Text {
                size: SIZE_BODY,
                bold: active,
                color: if active { look.accent_text } else { look.text },
                text: "Recent",
            },
        );
        if let Some(hit_r) = clip_rect(row_r, r) {
            hits.push(
                hit_r,
                ManagerHit::Place(ManagerPlaceTarget::Recent),
                CursorKind::Pointer,
            );
        }
        y += 32.0;
        item_idx += 1;
    }

    // 2. Folders
    if !state.places.folders.is_empty() {
        y += 6.0;
        draw_place_heading(cr, look, r.x + pad + 8.0, y, "Folders");
        y += 22.0;
        for (fi, folder) in state.places.folders.iter().enumerate() {
            let row_r = Rect::new(r.x + pad, y, item_w, 30.0);
            let active = active_pane.location == PaneLocation::Dir(folder.path.clone());
            let kbd = state.focus == ManagerFocus::Places && state.place_cursor == item_idx;
            let hov =
                hover_pos.is_some_and(|(px, py)| row_r.contains(px, py) && r.contains(px, py));
            draw_place_row_bg(cr, look, row_r, active, hov, kbd);
            let ic = if folder.is_home {
                Icon::Home
            } else {
                Icon::Folder
            };
            draw_place_icon(
                cr,
                infynitae_ui::icons::place_folder_icon_names(&folder.name, folder.is_home),
                ic,
                row_r.x + 7.0,
                row_r.y + 6.0,
                18.0,
                if active { look.accent_text } else { look.muted },
            );
            draw::text_max(
                cr,
                row_r.x + 30.0,
                row_r.y + 6.0,
                item_w - 36.0,
                &Text {
                    size: SIZE_BODY,
                    bold: active,
                    color: if active { look.accent_text } else { look.text },
                    text: &folder.name,
                },
            );
            if let Some(hit_r) = clip_rect(row_r, r) {
                hits.push(
                    hit_r,
                    ManagerHit::Place(ManagerPlaceTarget::Folder(fi)),
                    CursorKind::Pointer,
                );
            }
            y += 32.0;
            item_idx += 1;
        }
    }

    // 3. Trash
    y += 4.0;
    {
        let row_r = Rect::new(r.x + pad, y, item_w, 30.0);
        let active = active_pane.in_trash();
        let kbd = state.focus == ManagerFocus::Places && state.place_cursor == item_idx;
        let hov = hover_pos.is_some_and(|(px, py)| row_r.contains(px, py) && r.contains(px, py));
        draw_place_row_bg(cr, look, row_r, active, hov, kbd);
        draw_place_icon(
            cr,
            &["user-trash", "user-trash-full"],
            Icon::Trash,
            row_r.x + 7.0,
            row_r.y + 6.0,
            18.0,
            if active { look.accent_text } else { look.muted },
        );
        draw::text_max(
            cr,
            row_r.x + 30.0,
            row_r.y + 6.0,
            item_w - 36.0,
            &Text {
                size: SIZE_BODY,
                bold: active,
                color: if active { look.accent_text } else { look.text },
                text: "Trash",
            },
        );
        if let Some(hit_r) = clip_rect(row_r, r) {
            hits.push(
                hit_r,
                ManagerHit::Place(ManagerPlaceTarget::Trash),
                CursorKind::Pointer,
            );
        }
        y += 32.0;
        item_idx += 1;
    }

    // 4. Drives
    if !state.places.drives.is_empty() {
        y += 6.0;
        draw_place_heading(cr, look, r.x + pad + 8.0, y, "Drives");
        y += 22.0;
        for (di, drive) in state.places.drives.iter().enumerate() {
            let row_h = if drive.mounted && drive.total_bytes > 0 {
                40.0
            } else {
                30.0
            };
            let row_r = Rect::new(r.x + pad, y, item_w, row_h);
            let active = drive.mounted
                && active_pane.location == PaneLocation::Dir(drive.mount_point.clone());
            let kbd = state.focus == ManagerFocus::Places && state.place_cursor == item_idx;
            let hov =
                hover_pos.is_some_and(|(px, py)| row_r.contains(px, py) && r.contains(px, py));
            draw_place_row_bg(cr, look, row_r, active, hov, kbd);

            let ic = if drive.removable {
                Icon::Usb
            } else {
                Icon::Drive
            };
            let drive_names: &[&str] = if drive.removable {
                &[
                    "drive-removable-media-usb",
                    "drive-removable-media",
                    "media-flash",
                ]
            } else {
                &["drive-harddisk", "drive-harddisk-solidstate"]
            };
            draw_place_icon(
                cr,
                drive_names,
                ic,
                row_r.x + 7.0,
                row_r.y + 6.0,
                18.0,
                if active { look.accent_text } else { look.muted },
            );

            let right_label = if drive.mounted {
                drive.free_short()
            } else if drive.total_bytes > 0 {
                format_size(drive.total_bytes)
            } else {
                "Unmounted".to_string()
            };
            let free_w = if !right_label.is_empty() {
                draw::text_right(
                    cr,
                    row_r.x + row_r.w - 8.0,
                    row_r.y + 8.0,
                    &Text {
                        size: SIZE_NOTE,
                        bold: false,
                        color: look.muted,
                        text: &right_label,
                    },
                ) + 6.0
            } else {
                0.0
            };

            let name_color = if active {
                look.accent_text
            } else if drive.mounted {
                look.text
            } else {
                look.muted
            };
            draw::text_max(
                cr,
                row_r.x + 30.0,
                row_r.y + 6.0,
                (item_w - 38.0 - free_w).max(20.0),
                &Text {
                    size: SIZE_BODY,
                    bold: active,
                    color: name_color,
                    text: &drive.name,
                },
            );

            if drive.mounted && drive.total_bytes > 0 {
                let used = drive.used_fraction();
                let bar_col = if used >= DRIVE_ALERT_THRESHOLD {
                    look.alert
                } else {
                    look.accent
                };
                draw::bar(
                    cr,
                    look,
                    row_r.x + 30.0,
                    row_r.y + 29.0,
                    (item_w - 38.0).max(20.0),
                    used,
                    bar_col,
                );
            }

            if let Some(hit_r) = clip_rect(row_r, r) {
                hits.push(
                    hit_r,
                    ManagerHit::Place(ManagerPlaceTarget::Drive(di)),
                    CursorKind::Pointer,
                );
            }
            y += row_h + 2.0;
            item_idx += 1;
        }
    }

    let content_h = (y - start_y) + 16.0;
    hits.places_max_scroll = (content_h - r.h).max(0.0);
    let _ = infynitae_ui::controls::draw_scrollbar(
        cr,
        r.x + r.w,
        r.y,
        r.h,
        state.places_scroll,
        hits.places_max_scroll,
        r.h,
        look.muted,
        hover_pos.is_some_and(|(px, py)| r.contains(px, py)),
    );
    let _ = cr.restore();
}

fn draw_main_area(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    r: Rect,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    let mut y = r.y;

    // Inline action / confirmation bar (New Folder, New File, Rename, Permanent Delete, Empty Trash)
    if let Some(ref bar) = state.inline_bar {
        let bar_r = Rect::new(r.x, y, r.w, INLINE_BAR_H);
        draw_inline_bar(cr, look, state, bar, bar_r, hover_pos, hits);
        y += INLINE_BAR_H;
        draw::hline(cr, r.x, y - 1.0, r.w, look.edge);
    }

    // Inline conflict resolution bar when a background transfer pauses on a name collision
    if let Some(ref job) = state.active_job {
        if let Some(ref conflict) = job.conflict {
            let c_r = Rect::new(r.x, y, r.w, CONFLICT_BAR_H);
            draw_conflict_bar(
                cr,
                look,
                &conflict.info,
                conflict.apply_to_all,
                c_r,
                hover_pos,
                hits,
            );
            y += CONFLICT_BAR_H;
            draw::hline(cr, r.x, y - 1.0, r.w, look.alert);
        }
    }

    let panes_r = Rect::new(r.x, y, r.w, (r.y + r.h - y).max(40.0));
    let tab = state.current_tab();
    if let Some(ref right) = tab.right {
        let left_w = (panes_r.w * 0.5).floor();
        let right_w = (panes_r.w - left_w - 1.0).max(80.0);
        let left_r = Rect::new(panes_r.x, panes_r.y, left_w, panes_r.h);
        let right_r = Rect::new(panes_r.x + left_w + 1.0, panes_r.y, right_w, panes_r.h);

        draw_pane(
            cr,
            look,
            state,
            PaneId::Left,
            &tab.left,
            left_r,
            true,
            hover_pos,
            hits,
        );
        draw::vline(cr, panes_r.x + left_w, panes_r.y, panes_r.h, look.edge);
        draw_pane(
            cr,
            look,
            state,
            PaneId::Right,
            right,
            right_r,
            true,
            hover_pos,
            hits,
        );
    } else {
        draw_pane(
            cr,
            look,
            state,
            PaneId::Left,
            &tab.left,
            panes_r,
            false,
            hover_pos,
            hits,
        );
    }
}

fn draw_inline_bar(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    bar: &InlineBar,
    r: Rect,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    match bar {
        InlineBar::NewFolder(ti) | InlineBar::NewFile(ti) | InlineBar::Rename { input: ti, .. } => {
            let (label, placeholder, confirm_label) = match bar {
                InlineBar::NewFolder(_) => ("New folder", "Folder name", "Create"),
                InlineBar::NewFile(_) => ("New file", "File name", "Create"),
                InlineBar::Rename { .. } => ("Rename", "New name", "Rename"),
                _ => unreachable!(),
            };
            draw::set(cr, look.box_fill());
            cr.rectangle(r.x, r.y, r.w, r.h);
            let _ = cr.fill();

            let lbl_w = draw::text(
                cr,
                r.x + 12.0,
                r.y + 13.0,
                &Text {
                    size: SIZE_SMALL,
                    bold: false,
                    color: look.muted,
                    text: label,
                },
            );
            let cancel_r = Rect::new(r.x + r.w - 12.0 - 64.0, r.y + 7.0, 64.0, 28.0);
            let ok_r = Rect::new(cancel_r.x - 8.0 - 72.0, r.y + 7.0, 72.0, 28.0);
            let inp_x = r.x + 12.0 + lbl_w + 10.0;
            let inp_r = Rect::new(inp_x, r.y + 7.0, (ok_r.x - 10.0 - inp_x).max(60.0), 28.0);

            draw::fill_round_rect(
                cr,
                inp_r.x,
                inp_r.y,
                inp_r.w,
                inp_r.h,
                look.small_radius,
                look.window_bg(),
            );
            draw::stroke_round_rect(
                cr,
                inp_r.x,
                inp_r.y,
                inp_r.w,
                inp_r.h,
                look.small_radius,
                look.accent,
            );
            let inner = Rect::new(inp_r.x + 8.0, inp_r.y, inp_r.w - 16.0, inp_r.h);
            draw_text_input_inner(
                cr,
                look,
                ti,
                inner,
                SIZE_SMALL,
                state.focus == ManagerFocus::InlineInput,
                placeholder,
                false,
            );
            hits.push(inp_r, ManagerHit::InlineInput, CursorKind::Text);
            hits.text_boxes
                .push((ManagerFocus::InlineInput, inner, SIZE_SMALL, false));

            draw_button(
                cr,
                look,
                ok_r,
                confirm_label,
                ButtonStyle::Primary,
                !ti.as_str().trim().is_empty(),
                false,
                hover_pos,
            );
            hits.push(ok_r, ManagerHit::InlineConfirm, CursorKind::Pointer);
            draw_button(
                cr,
                look,
                cancel_r,
                "Cancel",
                ButtonStyle::Secondary,
                true,
                false,
                hover_pos,
            );
            hits.push(cancel_r, ManagerHit::InlineCancel, CursorKind::Pointer);
        }
        InlineBar::ConfirmPermanentDelete { paths } => {
            let msg = if paths.len() == 1 {
                let name = paths[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("Delete \"{name}\" permanently? This cannot be undone.")
            } else {
                format!(
                    "Delete {} items permanently? This cannot be undone.",
                    paths.len()
                )
            };
            draw_danger_confirm_bar(cr, look, r, &msg, "Delete", hover_pos, hits);
        }
        InlineBar::ConfirmPermanentDeleteTrash { entries } => {
            let msg = if entries.len() == 1 {
                format!(
                    "Remove \"{}\" permanently from Trash?",
                    entries[0].entry_name
                )
            } else {
                format!("Remove {} items permanently from Trash?", entries.len())
            };
            draw_danger_confirm_bar(cr, look, r, &msg, "Delete", hover_pos, hits);
        }
        InlineBar::ConfirmEmptyTrash { count, total_bytes } => {
            let msg = format!(
                "Empty Trash ({count} {}, {})? This cannot be undone.",
                if *count == 1 { "item" } else { "items" },
                format_size(*total_bytes)
            );
            draw_danger_confirm_bar(cr, look, r, &msg, "Empty trash", hover_pos, hits);
        }
        InlineBar::AddAppImage { file } => {
            let msg = format!(
                "Add \"{}\" to apps. Move and add puts it in ~/Applications.",
                added::name_of(file)
            );
            let buttons = [("Add", 56.0), ("Move and add", 112.0)];
            draw_choice_bar(cr, look, r, &msg, buttons, hover_pos, hits);
        }
        InlineBar::RunOrAdd { file } => {
            let msg = format!("Run \"{}\", or add it to apps?", added::name_of(file));
            let buttons = [("Run", 56.0), ("Add to apps", 104.0)];
            draw_choice_bar(cr, look, r, &msg, buttons, hover_pos, hits);
        }
    }
}

/// A question with two answers and Cancel; the first answer is what Enter does.
fn draw_choice_bar(
    cr: &Context,
    look: &Look,
    r: Rect,
    msg: &str,
    [(confirm, confirm_w), (other, other_w)]: [(&str, f64); 2],
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    draw::set(cr, look.box_fill());
    cr.rectangle(r.x, r.y, r.w, r.h);
    let _ = cr.fill();

    let btn_y = r.y + (r.h - 28.0) * 0.5;
    let cancel_r = Rect::new(r.x + r.w - 12.0 - 68.0, btn_y, 68.0, 28.0);
    let other_r = Rect::new(cancel_r.x - 8.0 - other_w, btn_y, other_w, 28.0);
    let ok_r = Rect::new(other_r.x - 8.0 - confirm_w, btn_y, confirm_w, 28.0);
    for (rect, label, style, hit) in [
        (
            ok_r,
            confirm,
            ButtonStyle::Primary,
            ManagerHit::InlineConfirm,
        ),
        (
            other_r,
            other,
            ButtonStyle::Secondary,
            ManagerHit::InlineAlternate,
        ),
        (
            cancel_r,
            "Cancel",
            ButtonStyle::Secondary,
            ManagerHit::InlineCancel,
        ),
    ] {
        draw_button(cr, look, rect, label, style, true, false, hover_pos);
        hits.push(rect, hit, CursorKind::Pointer);
    }

    let l = choice_bar_text(cr, look, msg, (ok_r.x - 12.0 - (r.x + 12.0)).max(40.0));
    let h = l.pixel_size().1 as f64;
    draw::set(cr, look.text);
    cr.move_to((r.x + 12.0).round(), (r.y + (r.h - h) * 0.5).round());
    pangocairo::functions::show_layout(cr, &l);
}

/// Two lines: three buttons leave the text about 340 px in a Files window on a 1280 px screen.
fn choice_bar_text(cr: &Context, look: &Look, msg: &str, max_w: f64) -> pango::Layout {
    draw::wrapped(
        cr,
        max_w,
        2,
        &Text {
            size: SIZE_SMALL,
            bold: false,
            color: look.text,
            text: msg,
        },
    )
}

fn draw_danger_confirm_bar(
    cr: &Context,
    look: &Look,
    r: Rect,
    msg: &str,
    confirm_label: &str,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    draw::set(cr, look.alert_fill());
    cr.rectangle(r.x, r.y, r.w, r.h);
    let _ = cr.fill();

    let btn_y = r.y + (r.h - 28.0) * 0.5;
    let ok_w = if confirm_label.len() > 7 { 94.0 } else { 72.0 };
    let ok_r = Rect::new(r.x + r.w - 12.0 - ok_w, btn_y, ok_w, 28.0);
    let cancel_r = Rect::new(ok_r.x - 8.0 - 68.0, btn_y, 68.0, 28.0);

    draw_button(
        cr,
        look,
        cancel_r,
        "Cancel",
        ButtonStyle::Secondary,
        true,
        false,
        hover_pos,
    );
    hits.push(cancel_r, ManagerHit::InlineCancel, CursorKind::Pointer);
    draw_button(
        cr,
        look,
        ok_r,
        confirm_label,
        ButtonStyle::Danger,
        true,
        false,
        hover_pos,
    );
    hits.push(ok_r, ManagerHit::InlineConfirm, CursorKind::Pointer);

    draw::text_max(
        cr,
        r.x + 12.0,
        r.y + (r.h - 15.0) * 0.5,
        (cancel_r.x - 12.0 - (r.x + 12.0)).max(40.0),
        &Text {
            size: SIZE_SMALL,
            bold: false,
            color: look.alert,
            text: msg,
        },
    );
}

fn draw_conflict_bar(
    cr: &Context,
    look: &Look,
    info: &crate::manager::ops::ConflictInfo,
    apply_to_all: bool,
    r: Rect,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    draw::set(cr, look.alert_fill());
    cr.rectangle(r.x, r.y, r.w, r.h);
    let _ = cr.fill();

    let name = info
        .destination
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = if info.source_is_dir && info.dest_is_dir {
        format!("Folder \"{name}\" already exists")
    } else {
        format!(
            "\"{name}\" exists ({} existing, {} incoming)",
            format_size(info.dest_size),
            format_size(info.source_size)
        )
    };

    let btn_y = r.y + (r.h - 26.0) * 0.5;
    let mut rx = r.x + r.w - 10.0;

    let cancel_r = Rect::new(rx - 58.0, btn_y, 58.0, 26.0);
    draw_button(
        cr,
        look,
        cancel_r,
        "Cancel",
        ButtonStyle::Secondary,
        true,
        false,
        hover_pos,
    );
    hits.push(
        cancel_r,
        ManagerHit::ConflictChoice(ConflictChoice::Cancel),
        CursorKind::Pointer,
    );
    rx = cancel_r.x - 6.0;

    let skip_r = Rect::new(rx - 52.0, btn_y, 52.0, 26.0);
    draw_button(
        cr,
        look,
        skip_r,
        "Skip",
        ButtonStyle::Secondary,
        true,
        false,
        hover_pos,
    );
    hits.push(
        skip_r,
        ManagerHit::ConflictChoice(ConflictChoice::Skip),
        CursorKind::Pointer,
    );
    rx = skip_r.x - 6.0;

    let both_r = Rect::new(rx - 78.0, btn_y, 78.0, 26.0);
    draw_button(
        cr,
        look,
        both_r,
        "Keep both",
        ButtonStyle::Secondary,
        true,
        false,
        hover_pos,
    );
    hits.push(
        both_r,
        ManagerHit::ConflictChoice(ConflictChoice::KeepBoth),
        CursorKind::Pointer,
    );
    rx = both_r.x - 6.0;

    let over_label = if info.source_is_dir && info.dest_is_dir {
        "Merge"
    } else {
        "Replace"
    };
    let over_r = Rect::new(rx - 68.0, btn_y, 68.0, 26.0);
    draw_button(
        cr,
        look,
        over_r,
        over_label,
        ButtonStyle::Danger,
        true,
        false,
        hover_pos,
    );
    hits.push(
        over_r,
        ManagerHit::ConflictChoice(ConflictChoice::Overwrite),
        CursorKind::Pointer,
    );
    rx = over_r.x - 10.0;

    // Apply to all toggle
    let all_r = Rect::new(rx - 76.0, btn_y, 76.0, 26.0);
    if apply_to_all {
        draw::fill_round_rect(
            cr,
            all_r.x,
            all_r.y,
            all_r.w,
            all_r.h,
            look.small_radius,
            look.chosen_fill(),
        );
    }
    draw::stroke_round_rect(
        cr,
        all_r.x,
        all_r.y,
        all_r.w,
        all_r.h,
        look.small_radius,
        if apply_to_all { look.accent } else { look.edge },
    );
    draw::text_center(
        cr,
        all_r.x + all_r.w * 0.5,
        all_r.y + 5.0,
        &Text {
            size: SIZE_NOTE,
            bold: apply_to_all,
            color: if apply_to_all {
                look.accent_text
            } else {
                look.text
            },
            text: "Apply all",
        },
    );
    hits.push(all_r, ManagerHit::ConflictApplyAll, CursorKind::Pointer);

    draw::text_max(
        cr,
        r.x + 12.0,
        r.y + (r.h - 15.0) * 0.5,
        (all_r.x - 10.0 - (r.x + 12.0)).max(36.0),
        &Text {
            size: SIZE_SMALL,
            bold: false,
            color: look.alert,
            text: &title,
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_pane(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    pane_id: PaneId,
    pane: &PaneState,
    r: Rect,
    in_split: bool,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    let mut y = r.y;
    let is_active_pane = state.current_tab().active_pane == pane_id;

    // In split view, each pane shows its own path strip with accent border on the active pane.
    if in_split {
        let strip_r = Rect::new(
            r.x + 6.0,
            y + 3.0,
            (r.w - 12.0).max(40.0),
            PANE_HEAD_H - 6.0,
        );
        draw_path_bar(
            cr, look, state, pane_id, pane, strip_r, false, hover_pos, hits,
        );
        y += PANE_HEAD_H;
        draw::hline(cr, r.x, y - 1.0, r.w, look.edge);
    }

    // Trash action header bar
    if pane.in_trash() {
        let tr = Rect::new(r.x, y, r.w, TRASH_BAR_H);
        draw::set(cr, look.box_fill());
        cr.rectangle(tr.x, tr.y, tr.w, tr.h);
        let _ = cr.fill();

        let btn_y = tr.y + (tr.h - 26.0) * 0.5;
        let empty_r = Rect::new(tr.x + tr.w - 12.0 - 88.0, btn_y, 88.0, 26.0);
        let has_items = !pane.trash_entries.is_empty();
        draw_button(
            cr,
            look,
            empty_r,
            "Empty trash",
            if has_items {
                ButtonStyle::Danger
            } else {
                ButtonStyle::Secondary
            },
            has_items,
            false,
            hover_pos,
        );
        if has_items {
            hits.push(empty_r, ManagerHit::TrashEmptyBtn, CursorKind::Pointer);
        }

        let restore_r = Rect::new(empty_r.x - 8.0 - 72.0, btn_y, 72.0, 26.0);
        let can_restore = !pane.selected_trash_entries().is_empty();
        draw_button(
            cr,
            look,
            restore_r,
            "Restore",
            ButtonStyle::Primary,
            can_restore,
            false,
            hover_pos,
        );
        if can_restore {
            hits.push(restore_r, ManagerHit::TrashRestoreBtn, CursorKind::Pointer);
        }

        let summary = if pane.trash_entries.is_empty() {
            "Trash is empty".to_string()
        } else if pane.trash_entries.len() == 1 {
            "1 item in Trash".to_string()
        } else {
            format!("{} items in Trash", pane.trash_entries.len())
        };
        draw::text_max(
            cr,
            tr.x + 12.0,
            tr.y + (tr.h - 15.0) * 0.5,
            (restore_r.x - 10.0 - (tr.x + 12.0)).max(30.0),
            &Text {
                size: SIZE_SMALL,
                bold: false,
                color: look.muted,
                text: &summary,
            },
        );
        y += TRASH_BAR_H;
        draw::hline(cr, r.x, y - 1.0, r.w, look.edge);
    }

    // Pane error notice (unreadable directory or global search error)
    let banner_err = if pane.is_global_search_active() {
        pane.global_search_error.as_deref()
    } else {
        pane.error_msg.as_deref()
    };
    if let Some(err) = banner_err {
        let er = Rect::new(r.x, y, r.w, 32.0);
        draw::set(cr, look.alert_fill());
        cr.rectangle(er.x, er.y, er.w, er.h);
        let _ = cr.fill();
        draw::text_max(
            cr,
            er.x + 12.0,
            er.y + 8.0,
            (er.w - 24.0).max(20.0),
            &Text {
                size: SIZE_SMALL,
                bold: false,
                color: look.alert,
                text: err,
            },
        );
        y += 32.0;
        draw::hline(cr, r.x, y - 1.0, r.w, look.alert);
    }

    // Column headers (List view only)
    let is_grid = pane.view_mode == ViewMode::Grid;
    let show_mod = r.w >= 340.0;
    let size_w = 72.0;
    let mod_w = if show_mod { 112.0 } else { 0.0 };
    let name_w = (r.w - 28.0 - size_w - mod_w - if show_mod { 16.0 } else { 8.0 }).max(70.0);
    let col_name_x = r.x + 14.0;
    let col_mod_x = col_name_x + name_w + 8.0;
    let col_size_right = r.x + r.w - 14.0;

    if !is_grid {
        let head_r = Rect::new(r.x, y, r.w, COL_HEAD_H);
        let sort_arrow = |col: SortColumn| -> &'static str {
            if pane.sort_col != col {
                ""
            } else if pane.sort_order == SortOrder::Asc {
                " ↑"
            } else {
                " ↓"
            }
        };

        let name_hdr = format!("Name{}", sort_arrow(SortColumn::Name));
        draw::text(
            cr,
            col_name_x,
            head_r.y + 7.0,
            &Text {
                size: SIZE_NOTE,
                bold: false,
                color: if pane.sort_col == SortColumn::Name {
                    look.accent_text
                } else {
                    look.muted
                },
                text: &name_hdr,
            },
        );
        hits.push(
            Rect::new(col_name_x, head_r.y, name_w, COL_HEAD_H),
            ManagerHit::SortCol(pane_id, SortColumn::Name),
            CursorKind::Pointer,
        );

        if show_mod {
            let mod_hdr = format!("Modified{}", sort_arrow(SortColumn::Modified));
            draw::text(
                cr,
                col_mod_x,
                head_r.y + 7.0,
                &Text {
                    size: SIZE_NOTE,
                    bold: false,
                    color: if pane.sort_col == SortColumn::Modified {
                        look.accent_text
                    } else {
                        look.muted
                    },
                    text: &mod_hdr,
                },
            );
            hits.push(
                Rect::new(col_mod_x, head_r.y, mod_w, COL_HEAD_H),
                ManagerHit::SortCol(pane_id, SortColumn::Modified),
                CursorKind::Pointer,
            );
        }

        let size_hdr = format!("Size{}", sort_arrow(SortColumn::Size));
        draw::text_right(
            cr,
            col_size_right,
            head_r.y + 7.0,
            &Text {
                size: SIZE_NOTE,
                bold: false,
                color: if pane.sort_col == SortColumn::Size {
                    look.accent_text
                } else {
                    look.muted
                },
                text: &size_hdr,
            },
        );
        hits.push(
            Rect::new(col_size_right - size_w, head_r.y, size_w, COL_HEAD_H),
            ManagerHit::SortCol(pane_id, SortColumn::Size),
            CursorKind::Pointer,
        );

        y += COL_HEAD_H;
        draw::hline(cr, r.x, y - 1.0, r.w, look.edge);
    }

    // Scrollable file list / grid
    let list_r = Rect::new(r.x, y, r.w, (r.y + r.h - y).max(20.0));
    let global_active = pane.is_global_search_active();
    let grid_metrics = compute_grid_metrics(list_r.w);
    let row_h = if is_grid {
        grid_metrics.tile_h + grid_metrics.gap
    } else if pane.in_recent() || pane.in_trash() || global_active {
        SUBTITLE_ROW_H
    } else {
        ROW_H
    };
    let grid_cols = if is_grid { grid_metrics.cols } else { 1 };
    hits.push(
        list_r,
        ManagerHit::PaneBackground(pane_id),
        CursorKind::Default,
    );

    let _ = cr.save();
    cr.rectangle(list_r.x, list_r.y, list_r.w, list_r.h);
    cr.clip();

    let mut max_scroll = 0.0;
    if (global_active && pane.global_search_loading) || (!global_active && pane.loading) {
        draw::text_center(
            cr,
            list_r.x + list_r.w * 0.5,
            list_r.y + 36.0,
            &Text {
                size: SIZE_SMALL,
                bold: false,
                color: look.muted,
                text: if global_active {
                    "Searching"
                } else {
                    "Loading"
                },
            },
        );
    } else if pane.visible.is_empty() {
        let msg = if global_active {
            if pane.global_search_error.is_some() {
                ""
            } else {
                "No matching files"
            }
        } else if pane.in_trash() {
            "Trash is empty"
        } else if pane.in_recent() {
            "No recent files"
        } else if !pane.search_input.is_empty() && !pane.raw_entries.is_empty() {
            "No files match this filter"
        } else {
            "Empty folder"
        };
        if !msg.is_empty() {
            draw::text_center(
                cr,
                list_r.x + list_r.w * 0.5,
                list_r.y + 36.0,
                &Text {
                    size: SIZE_SMALL,
                    bold: false,
                    color: look.muted,
                    text: msg,
                },
            );
        }
    } else if is_grid {
        let m = &grid_metrics;
        let total_rows = pane.visible.len().div_ceil(m.cols);
        let total_h = m.pad * 2.0
            + total_rows as f64 * m.tile_h
            + total_rows.saturating_sub(1) as f64 * m.gap;
        max_scroll = (total_h - list_r.h).max(0.0);
        let list_scroll = pane.list_scroll.clamp(0.0, max_scroll);

        let stride_y = m.tile_h + m.gap;
        let first_row = ((list_scroll - m.pad).max(0.0) / stride_y).floor() as usize;
        let vis_rows = (list_r.h / stride_y).ceil() as usize + 2;
        let end_row = (first_row + vis_rows).min(total_rows);
        let first_idx = first_row * m.cols;
        let end_idx = (end_row * m.cols).min(pane.visible.len());

        for vi in first_idx..end_idx {
            let Some(entry) = pane.visible_entry(vi) else {
                continue;
            };
            let tile_r = grid_tile_rect(list_r, m, vi, list_scroll);
            let is_sel = pane.selected.contains(&vi);
            let is_cur =
                is_active_pane && pane.cursor == Some(vi) && state.focus == ManagerFocus::FileList;
            let hov = hover_pos
                .is_some_and(|(px, py)| tile_r.contains(px, py) && list_r.contains(px, py));
            let dimmed = state.is_cut_path(&entry.path);
            let mut row_alpha = if dimmed { 0.48 } else { 1.0 };
            if entry.is_hidden {
                row_alpha *= 0.68;
            }

            if is_sel {
                draw::fill_round_rect(
                    cr,
                    tile_r.x,
                    tile_r.y,
                    tile_r.w,
                    tile_r.h,
                    look.small_radius,
                    look.chosen_fill(),
                );
            } else if hov {
                draw::fill_round_rect(
                    cr,
                    tile_r.x,
                    tile_r.y,
                    tile_r.w,
                    tile_r.h,
                    look.small_radius,
                    look.hover_fill(),
                );
            }
            if is_cur {
                draw::stroke_round_rect(
                    cr,
                    tile_r.x,
                    tile_r.y,
                    tile_r.w,
                    tile_r.h,
                    look.small_radius,
                    look.accent,
                );
            }

            let thumb_box_w = (tile_r.w - 16.0).max(32.0);
            let thumb_box_h = 76.0;
            let thumb_box_x = tile_r.x + 8.0;
            let thumb_box_y = tile_r.y + 8.0;

            let mut drew_thumb = false;
            if !entry.is_dir && state.mime_db.is_previewable_image(&entry.mime) {
                let mtime = entry.modified_secs.unwrap_or(0);
                match state.thumbs.peek(&entry.path, mtime) {
                    Some(Some(thumb))
                        if thumb.width > 0
                            && thumb.height > 0
                            && thumb.bgra.len()
                                >= (thumb.width as usize) * (thumb.height as usize) * 4 =>
                    {
                        let stride = (thumb.width as i32) * 4;
                        // SAFETY: `thumb.bgra` stays borrowed and immutable for the lifetime of `surf`,
                        // and Cairo only reads from `surf` as a paint source before `surf` is dropped.
                        if let Ok(surf) = unsafe {
                            cairo::ImageSurface::create_for_data_unsafe(
                                thumb.bgra.as_ptr() as *mut u8,
                                cairo::Format::ARgb32,
                                thumb.width as i32,
                                thumb.height as i32,
                                stride,
                            )
                        } {
                            let scale = (thumb_box_w / thumb.width as f64)
                                .min(thumb_box_h / thumb.height as f64)
                                .min(1.0);
                            let dw = thumb.width as f64 * scale;
                            let dh = thumb.height as f64 * scale;
                            let ix = thumb_box_x + (thumb_box_w - dw) * 0.5;
                            let iy = thumb_box_y + (thumb_box_h - dh) * 0.5;
                            let _ = cr.save();
                            draw::round_rect(cr, ix, iy, dw, dh, look.small_radius.min(4.0));
                            cr.clip();
                            cr.translate(ix, iy);
                            cr.scale(scale, scale);
                            let _ = cr.set_source_surface(&surf, 0.0, 0.0);
                            let _ = cr.paint_with_alpha(row_alpha);
                            let _ = cr.restore();
                            drop(surf);
                            drew_thumb = true;
                        }
                    }
                    None => {
                        hits.missing_thumbs.push((entry.path.clone(), mtime));
                    }
                    _ => {}
                }
            }

            if !drew_thumb {
                let icon_size = 48.0;
                let cx = thumb_box_x + (thumb_box_w - icon_size) * 0.5;
                let cy = thumb_box_y + (thumb_box_h - icon_size) * 0.5;
                draw_entry_icon(
                    cr,
                    look,
                    entry,
                    &state.mime_db,
                    cx,
                    cy,
                    icon_size,
                    is_sel,
                    row_alpha,
                );
            }

            let name_col =
                (if is_sel { look.accent_text } else { look.text }).alpha(look.text.3 * row_alpha);
            infynitae_ui::draw::text_center_wrap_lines(
                cr,
                tile_r.x + 6.0,
                tile_r.y + 88.0,
                (tile_r.w - 12.0).max(20.0),
                2,
                &Text {
                    size: SIZE_SMALL,
                    bold: is_sel,
                    color: name_col,
                    text: &entry.display_name,
                },
            );

            if let Some(hit_r) = clip_rect(tile_r, list_r) {
                hits.push(hit_r, ManagerHit::FileRow(pane_id, vi), CursorKind::Pointer);
            }
        }
    } else {
        let pad_top = 4.0;
        let total_h = pad_top * 2.0 + pane.visible.len() as f64 * row_h;
        max_scroll = (total_h - list_r.h).max(0.0);
        let list_scroll = pane.list_scroll.clamp(0.0, max_scroll);

        let first_idx = ((list_scroll - pad_top).max(0.0) / row_h).floor() as usize;
        let max_vis = (list_r.h / row_h).ceil() as usize + 2;
        let end_idx = (first_idx + max_vis).min(pane.visible.len());
        let now = show_mod.then(chrono::Local::now);

        for vi in first_idx..end_idx {
            let Some(entry) = pane.visible_entry(vi) else {
                continue;
            };
            let ry = list_r.y + pad_top + vi as f64 * row_h - list_scroll;
            let row_r = Rect::new(list_r.x + 6.0, ry, list_r.w - 12.0, row_h);
            let is_sel = pane.selected.contains(&vi);
            let is_cur =
                is_active_pane && pane.cursor == Some(vi) && state.focus == ManagerFocus::FileList;
            let hov =
                hover_pos.is_some_and(|(px, py)| row_r.contains(px, py) && list_r.contains(px, py));
            let dimmed = state.is_cut_path(&entry.path);
            let mut row_alpha = if dimmed { 0.48 } else { 1.0 };
            if entry.is_hidden {
                row_alpha *= 0.68;
            }

            if is_sel {
                draw::fill_round_rect(
                    cr,
                    row_r.x,
                    row_r.y,
                    row_r.w,
                    row_r.h,
                    look.small_radius,
                    look.chosen_fill(),
                );
            } else if hov {
                draw::fill_round_rect(
                    cr,
                    row_r.x,
                    row_r.y,
                    row_r.w,
                    row_r.h,
                    look.small_radius,
                    look.hover_fill(),
                );
            }
            if is_cur {
                draw::stroke_round_rect(
                    cr,
                    row_r.x,
                    row_r.y,
                    row_r.w,
                    row_r.h,
                    look.small_radius,
                    look.accent,
                );
            }

            draw_entry_icon(
                cr,
                look,
                entry,
                &state.mime_db,
                col_name_x - 1.0,
                row_r.y + (row_h - 20.0) * 0.5,
                20.0,
                is_sel,
                row_alpha,
            );

            let text_x = col_name_x + 25.0;
            let text_w = (name_w - 25.0).max(30.0);
            let name_col =
                (if is_sel { look.accent_text } else { look.text }).alpha(look.text.3 * row_alpha);
            let muted_col = look.muted.alpha(look.muted.3 * row_alpha);

            if let Some(ref sub) = entry.subtitle {
                draw::text_max(
                    cr,
                    text_x,
                    row_r.y + 5.0,
                    text_w,
                    &Text {
                        size: SIZE_BODY,
                        bold: is_sel,
                        color: name_col,
                        text: &entry.display_name,
                    },
                );
                draw::text_max(
                    cr,
                    text_x,
                    row_r.y + 23.0,
                    text_w,
                    &Text {
                        size: SIZE_NOTE,
                        bold: false,
                        color: muted_col,
                        text: sub,
                    },
                );
            } else {
                draw::text_max(
                    cr,
                    text_x,
                    row_r.y + (row_h - 17.0) * 0.5,
                    text_w,
                    &Text {
                        size: SIZE_BODY,
                        bold: is_sel,
                        color: name_col,
                        text: &entry.display_name,
                    },
                );
            }

            if let Some(ref now) = now {
                let m = format_modified_at(entry.modified_secs, now);
                draw::text_max(
                    cr,
                    col_mod_x,
                    row_r.y + (row_h - 15.0) * 0.5,
                    mod_w,
                    &Text {
                        size: SIZE_SMALL,
                        bold: false,
                        color: muted_col,
                        text: &m,
                    },
                );
            }

            if !entry.is_dir {
                let sz = format_size(entry.size);
                draw::text_right(
                    cr,
                    col_size_right,
                    row_r.y + (row_h - 15.0) * 0.5,
                    &Text {
                        size: SIZE_SMALL,
                        bold: false,
                        color: muted_col,
                        text: &sz,
                    },
                );
            }

            if let Some(hit_r) = clip_rect(row_r, list_r) {
                hits.push(hit_r, ManagerHit::FileRow(pane_id, vi), CursorKind::Pointer);
            }
        }
    }

    let _ = infynitae_ui::controls::draw_scrollbar(
        cr,
        list_r.x + list_r.w,
        list_r.y,
        list_r.h,
        pane.list_scroll.clamp(0.0, max_scroll),
        max_scroll,
        list_r.h,
        look.muted,
        hover_pos.is_some_and(|(px, py)| list_r.contains(px, py)),
    );
    let _ = cr.restore();

    match pane_id {
        PaneId::Left => {
            hits.left_list_rect = Some(list_r);
            hits.left_max_scroll = max_scroll;
            hits.left_row_h = row_h;
            hits.left_grid_cols = grid_cols;
        }
        PaneId::Right => {
            hits.right_list_rect = Some(list_r);
            hits.right_max_scroll = max_scroll;
            hits.right_row_h = row_h;
            hits.right_grid_cols = grid_cols;
        }
    }
}

fn draw_progress_panel(
    cr: &Context,
    look: &Look,
    job: &ActiveJobState,
    r: Rect,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    draw::set(cr, look.box_fill());
    cr.rectangle(r.x, r.y + 1.0, r.w, r.h - 1.0);
    let _ = cr.fill();

    let btn_y = r.y + (r.h - 28.0) * 0.5;
    let cancel_r = Rect::new(r.x + r.w - 14.0 - 68.0, btn_y, 68.0, 28.0);
    let pause_r = Rect::new(cancel_r.x - 8.0 - 72.0, btn_y, 72.0, 28.0);

    draw_button(
        cr,
        look,
        pause_r,
        if job.paused { "Resume" } else { "Pause" },
        ButtonStyle::Secondary,
        true,
        false,
        hover_pos,
    );
    hits.push(pause_r, ManagerHit::JobTogglePause, CursorKind::Pointer);
    draw_button(
        cr,
        look,
        cancel_r,
        "Cancel",
        ButtonStyle::Secondary,
        true,
        false,
        hover_pos,
    );
    hits.push(cancel_r, ManagerHit::JobCancel, CursorKind::Pointer);

    let bar_w = (pause_r.x - 16.0 - (r.x + 14.0)).max(80.0);
    let verb = match job.kind {
        JobKind::Copy => "Copying",
        JobKind::Move => "Moving",
    };
    let dest_name = job
        .dest_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| job.dest_dir.display().to_string());
    let title = if job.progress.current_item.is_empty() {
        format!("{verb} to {dest_name}")
    } else {
        format!("{verb} {} to {dest_name}", job.progress.current_item)
    };
    draw::text_max(
        cr,
        r.x + 14.0,
        r.y + 8.0,
        bar_w - 140.0,
        &Text {
            size: SIZE_SMALL,
            bold: false,
            color: look.text,
            text: &title,
        },
    );

    let counts = if job.progress.bytes_total > 0 {
        format!(
            "{} / {} ({}/{})",
            format_size(job.progress.bytes_done),
            format_size(job.progress.bytes_total),
            job.progress.files_done,
            job.progress.files_total
        )
    } else {
        format!(
            "{}/{} items",
            job.progress.files_done, job.progress.files_total
        )
    };
    draw::text_right(
        cr,
        r.x + 14.0 + bar_w,
        r.y + 8.0,
        &Text {
            size: SIZE_NOTE,
            bold: false,
            color: look.muted,
            text: &counts,
        },
    );

    let frac = if job.progress.bytes_total > 0 {
        (job.progress.bytes_done as f64 / job.progress.bytes_total as f64).clamp(0.0, 1.0)
    } else if job.progress.files_total > 0 {
        (job.progress.files_done as f64 / job.progress.files_total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    draw::bar(cr, look, r.x + 14.0, r.y + 34.0, bar_w, frac, look.accent);
}

fn draw_status_bar(
    cr: &Context,
    look: &Look,
    state: &ManagerState,
    r: Rect,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    let mut right_edge = r.x + r.w - 14.0;
    if let Some(ref cb) = state.clipboard {
        let mode_str = match cb.mode {
            ClipboardMode::Copy => "copied",
            ClipboardMode::Cut => "cut",
        };
        let txt = if cb.paths.len() == 1 {
            format!("1 item {mode_str}")
        } else {
            format!("{} items {mode_str}", cb.paths.len())
        };
        let tw = draw::text_right(
            cr,
            right_edge,
            r.y + 7.0,
            &Text {
                size: SIZE_NOTE,
                bold: false,
                color: look.muted,
                text: &txt,
            },
        );
        right_edge -= tw + 14.0;
    }

    if let Some(ref notice) = state.notice {
        let col = if notice.is_error {
            look.alert
        } else {
            look.text
        };
        let undo_reserve = if notice.can_undo { 64.0 } else { 0.0 };
        let max_w = (right_edge - (r.x + 14.0) - undo_reserve).max(40.0);
        let tw = draw::text_max(
            cr,
            r.x + 14.0,
            r.y + 7.0,
            max_w,
            &Text {
                size: SIZE_NOTE,
                bold: false,
                color: col,
                text: &notice.message,
            },
        );
        if notice.can_undo {
            let ur = Rect::new(r.x + 14.0 + tw + 10.0, r.y + 3.0, 50.0, 22.0);
            let hov = hover_pos.is_some_and(|(px, py)| ur.contains(px, py));
            if hov {
                draw::fill_round_rect(
                    cr,
                    ur.x,
                    ur.y,
                    ur.w,
                    ur.h,
                    look.small_radius,
                    look.hover_fill(),
                );
            }
            draw::text_center(
                cr,
                ur.x + ur.w * 0.5,
                ur.y + 4.0,
                &Text {
                    size: SIZE_NOTE,
                    bold: true,
                    color: look.accent_text,
                    text: "Undo",
                },
            );
            hits.push(ur, ManagerHit::UndoBtn, CursorKind::Pointer);
        }
    } else {
        let summary = state.status_summary();
        draw::text_max(
            cr,
            r.x + 14.0,
            r.y + 7.0,
            (right_edge - (r.x + 14.0)).max(40.0),
            &Text {
                size: SIZE_NOTE,
                bold: false,
                color: look.muted,
                text: &summary,
            },
        );
    }
}

/// Item height and inner padding, the edge's menus' numbers (`ui::LIST_ROW_H`, `menu::PAD` in
/// live/edge-apps), so every menu on the desktop has the same rows.
const MENU_ITEM_H: f64 = 32.0;
const MENU_PAD: f64 = 6.0;
const MENU_MIN_W: f64 = 180.0;
const MENU_MAX_W: f64 = 280.0;
/// How far a menu stays from the window's edges.
const MENU_MARGIN: f64 = 4.0;

/// Where a `size` menu opens for a click at `at` in a `win` window: right of and below the
/// point, flipped to its left or above it where it would leave the window (so it never lands
/// under the pointer), then kept inside. The same rule as live/edge-apps `menu::place`.
fn place_menu(at: (f64, f64), size: (f64, f64), win: (f64, f64)) -> Rect {
    let axis = |p: f64, len: f64, room: f64| {
        let p = if p + len > room - MENU_MARGIN && p - len >= MENU_MARGIN {
            p - len
        } else {
            p
        };
        p.min(room - len - MENU_MARGIN).max(MENU_MARGIN)
    };
    Rect::new(
        axis(at.0, size.0, win.0),
        axis(at.1, size.1, win.1),
        size.0,
        size.1,
    )
}

fn draw_context_menu(
    cr: &Context,
    look: &Look,
    menu: &ContextMenuState,
    win_w: f64,
    win_h: f64,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    if menu.items.is_empty() {
        return;
    }
    const SEP_H: f64 = 9.0;
    let text = |label, color| Text {
        size: SIZE_BODY,
        bold: false,
        color,
        text: label,
    };
    let sep_count = menu
        .items
        .iter()
        .enumerate()
        .filter(|(i, it)| *i > 0 && it.separator_before)
        .count();
    let menu_h = menu.items.len() as f64 * MENU_ITEM_H + sep_count as f64 * SEP_H + MENU_PAD * 2.0;
    let mut menu_w = MENU_MIN_W;
    for item in &menu.items {
        let tw = draw::measure(cr, &text(&item.label, look.text)).0;
        menu_w = menu_w.max((tw + 2.0 * MENU_PAD + 20.0).min(MENU_MAX_W));
    }
    let mr = place_menu(menu.pos, (menu_w, menu_h), (win_w, win_h));

    // Full-window backdrop catches outside clicks; menu box catches padding/disabled rows so
    // clicks never bleed through to file rows underneath.
    hits.push(
        Rect::new(0.0, 0.0, win_w, win_h),
        ManagerHit::ContextBackdrop,
        CursorKind::Default,
    );
    hits.push(mr, ManagerHit::ContextMenuBg, CursorKind::Default);

    draw::fill_round_rect(cr, mr.x, mr.y, mr.w, mr.h, look.corners, look.window_bg());
    draw::stroke_round_rect(cr, mr.x, mr.y, mr.w, mr.h, look.corners, look.edge);

    let mut y = mr.y + MENU_PAD;
    for (i, item) in menu.items.iter().enumerate() {
        if i > 0 && item.separator_before {
            draw::hline(
                cr,
                mr.x + MENU_PAD + 4.0,
                (y + SEP_H * 0.5).floor(),
                mr.w - MENU_PAD * 2.0 - 8.0,
                look.edge,
            );
            y += SEP_H;
        }
        let ir = Rect::new(mr.x + MENU_PAD, y, mr.w - MENU_PAD * 2.0, MENU_ITEM_H);
        // a keyboard choice is the one lit until the pointer moves
        let lit = item.enabled
            && match menu.selected {
                Some(s) => s == i,
                None => hover_pos.is_some_and(|(px, py)| ir.contains(px, py)),
            };
        if lit {
            draw::fill_round_rect(
                cr,
                ir.x,
                ir.y,
                ir.w,
                ir.h,
                look.small_radius,
                look.hover_fill(),
            );
        }
        let col = if !item.enabled {
            look.muted
        } else if item.danger {
            look.alert
        } else {
            look.text
        };
        let t = text(&item.label, col);
        let th = draw::measure(cr, &t).1;
        draw::text_max(cr, ir.x + 10.0, ir.y + (ir.h - th) / 2.0, ir.w - 20.0, &t);
        if item.enabled {
            hits.push(
                ir,
                ManagerHit::ContextItem(i, item.action),
                CursorKind::Pointer,
            );
        }
        y += MENU_ITEM_H;
    }
}

fn draw_properties_card(
    cr: &Context,
    look: &Look,
    info: &PropertiesInfo,
    win_w: f64,
    win_h: f64,
    hover_pos: Option<(f64, f64)>,
    hits: &mut ManagerLayoutHits,
) {
    // Dimmed modal backdrop; clicking outside closes the card.
    draw::set(cr, look.card.alpha(0.45));
    cr.rectangle(0.0, 0.0, win_w, win_h);
    let _ = cr.fill();
    hits.push(
        Rect::new(0.0, 0.0, win_w, win_h),
        ManagerHit::ModalBackdrop,
        CursorKind::Default,
    );

    let card_w = (win_w - 48.0).clamp(280.0, 400.0);
    let rows_extra = if info.symlink_target.is_some() { 1 } else { 0 }
        + if info.item_count.is_some() { 1 } else { 0 };
    let card_h = 216.0 + rows_extra as f64 * 24.0;
    let cx = ((win_w - card_w) * 0.5).round();
    let cy = ((win_h - card_h) * 0.5).round();
    let card_r = Rect::new(cx, cy, card_w, card_h);

    draw::fill_round_rect(
        cr,
        card_r.x,
        card_r.y,
        card_r.w,
        card_r.h,
        look.corners,
        look.window_bg(),
    );
    draw::stroke_round_rect(
        cr,
        card_r.x,
        card_r.y,
        card_r.w,
        card_r.h,
        look.corners,
        look.edge,
    );
    // Swallow clicks inside the card body so they don't dismiss it.
    hits.push(card_r, ManagerHit::WindowDrag, CursorKind::Default);

    draw::text_max(
        cr,
        card_r.x + 16.0,
        card_r.y + 14.0,
        card_r.w - 32.0,
        &Text {
            size: SIZE_TITLE,
            bold: true,
            color: look.text,
            text: &info.name,
        },
    );
    draw::hline(cr, card_r.x, card_r.y + 42.0, card_r.w, look.edge);

    let mut y = card_r.y + 54.0;
    let sz_str = format_size(info.size_bytes);
    let mod_str = format_modified(info.modified_secs);
    let mut kv: Vec<(&str, String)> = vec![
        ("Type", info.type_label.clone()),
        ("Location", info.parent.clone()),
        ("Size", sz_str),
    ];
    if let Some((count, capped)) = info.item_count {
        kv.push((
            "Contents",
            if capped {
                format!("{count}+ items")
            } else if count == 1 {
                "1 item".to_string()
            } else {
                format!("{count} items")
            },
        ));
    }
    if !mod_str.is_empty() {
        kv.push(("Modified", mod_str));
    }
    kv.push(("Permissions", info.permissions_text.clone()));
    if let Some(ref target) = info.symlink_target {
        kv.push(("Target", target.display().to_string()));
    }

    for (k, v) in kv {
        draw::text(
            cr,
            card_r.x + 16.0,
            y,
            &Text {
                size: SIZE_SMALL,
                bold: false,
                color: look.muted,
                text: k,
            },
        );
        draw::text_max(
            cr,
            card_r.x + 112.0,
            y,
            card_r.w - 128.0,
            &Text {
                size: SIZE_SMALL,
                bold: false,
                color: look.text,
                text: &v,
            },
        );
        y += 24.0;
    }

    let close_r = Rect::new(
        card_r.x + card_r.w - 16.0 - 72.0,
        card_r.y + card_r.h - 14.0 - 28.0,
        72.0,
        28.0,
    );
    draw_button(
        cr,
        look,
        close_r,
        "Close",
        ButtonStyle::Primary,
        true,
        false,
        hover_pos,
    );
    hits.push(close_r, ManagerHit::PropertiesClose, CursorKind::Pointer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::{LookWatcher, Rgba};
    use crate::mime::MimeDb;
    use crate::places::Places;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    #[test]
    fn a_context_menu_flips_at_the_window_edges_and_stays_inside() {
        let win = (1000.0, 600.0);
        assert_eq!(
            place_menu((100.0, 100.0), (180.0, 300.0), win),
            Rect::new(100.0, 100.0, 180.0, 300.0)
        );
        // near the bottom right corner: left of and above the pointer, not under it
        assert_eq!(
            place_menu((950.0, 500.0), (180.0, 300.0), win),
            Rect::new(770.0, 200.0, 180.0, 300.0)
        );
        // no room either side: kept inside
        assert_eq!(
            place_menu((100.0, 300.0), (180.0, 500.0), win),
            Rect::new(100.0, 96.0, 180.0, 500.0)
        );
    }

    #[test]
    fn the_add_bar_text_is_not_cut_at_1280_px() {
        // 632 px is the bar's width in a Files window on a 1280 px screen (VM screenshot)
        let r = Rect::new(0.0, 0.0, 632.0, INLINE_BAR_H);
        let text_w = r.w - 12.0 - 68.0 - 8.0 - 112.0 - 8.0 - 56.0 - 12.0 - 12.0;
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 632, 42).unwrap();
        let cr = Context::new(&surf).unwrap();
        let msg = "Add \"osu.AppImage\" to apps. Move and add puts it in ~/Applications.";
        let l = choice_bar_text(&cr, &Look::default(), msg, text_w);
        assert!(!l.is_ellipsized(), "cut at {text_w} px: {msg}");
        assert!(l.pixel_size().1 as f64 <= INLINE_BAR_H - 8.0);
    }

    #[test]
    fn renders_tabs_split_view_trash_and_live_theme_reload() {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("infynitae-files-mgrui-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let data_home = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data_home).unwrap();
        fs::write(home.join("readme.md"), b"hello").unwrap();

        let look_file = root.join("look");
        fs::write(&look_file, "LOOK_ACCENT=\"#336699\"\nLOOK_CORNERS=\"8\"\n").unwrap();
        let mut look = Look::load_from(&look_file);
        assert_eq!(look.accent, Rgba::rgb8(0x33, 0x66, 0x99));
        let watcher = LookWatcher::watch(look_file.clone()).expect("inotify watcher");

        let (mut state, _) = ManagerState::new(
            home.clone(),
            Places::default(),
            Arc::new(MimeDb::default()),
            Some(home.clone()),
            Vec::new(),
            Some(data_home),
        );
        let entries = crate::fs_list::list_directory_sync(&home, &state.mime_db);
        let _ = state.apply_dir_loaded(0, PaneId::Left, home.clone(), entries);
        let _ = state.new_tab(None);
        let _ = state.toggle_split_view();

        let surf = cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            DEFAULT_MGR_W as i32,
            DEFAULT_MGR_H as i32,
        )
        .unwrap();
        let cr = cairo::Context::new(&surf).unwrap();

        let hits = render(
            &cr,
            &look,
            &state,
            DEFAULT_MGR_W as f64,
            DEFAULT_MGR_H as f64,
            None,
            None,
        );
        assert!(hits.left_list_rect.is_some());
        assert!(hits.right_list_rect.is_some());
        assert!(hits
            .targets
            .iter()
            .any(|t| t.action == ManagerHit::ToggleSplit));
        assert!(hits
            .targets
            .iter()
            .any(|t| t.action == ManagerHit::SearchScopeToggle));
        assert!(hits
            .targets
            .iter()
            .any(|t| t.action == ManagerHit::Place(ManagerPlaceTarget::Trash)));

        // Simulate live theme file replacement and verify LookWatcher reloads immediately.
        let tmp = root.join("look.tmp");
        fs::write(&tmp, "LOOK_ACCENT=\"#dd4488\"\nLOOK_CORNERS=\"12\"\n").unwrap();
        fs::rename(&tmp, &look_file).unwrap();
        look = watcher.poll_changed().expect("live theme reload");
        assert_eq!(look.accent, Rgba::rgb8(0xdd, 0x44, 0x88));
        assert_eq!(look.corners, 12.0);

        // Render Trash view and Properties card with reloaded theme.
        let _ = state.open_place(ManagerPlaceTarget::Trash);
        state.open_properties(Some(home.join("readme.md")));
        let hits2 = render(
            &cr,
            &look,
            &state,
            DEFAULT_MGR_W as f64,
            DEFAULT_MGR_H as f64,
            None,
            Some(Rect::new(200.0, 100.0, 300.0, 34.0)),
        );
        assert!(hits2
            .targets
            .iter()
            .any(|t| t.action == ManagerHit::PropertiesClose));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn grid_view_layout_hit_testing_and_missing_thumb_requests() {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "infynitae-files-gridui-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let data_home = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data_home).unwrap();

        fs::write(home.join("a-doc.txt"), b"hello").unwrap();
        let img = image::RgbaImage::from_fn(20, 20, |_, _| image::Rgba([20, 80, 160, 255]));
        img.save(home.join("b-photo.png")).unwrap();
        fs::create_dir_all(home.join("c-folder")).unwrap();

        let (mut state, _) = ManagerState::new(
            home.clone(),
            Places::default(),
            Arc::new(MimeDb::default()),
            Some(home.clone()),
            Vec::new(),
            Some(data_home),
        );
        let entries = crate::fs_list::list_directory_sync(&home, &state.mime_db);
        let _ = state.apply_dir_loaded(0, PaneId::Left, home.clone(), entries);
        let _ = state.set_view_mode(ViewMode::Grid);

        let surf = cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            DEFAULT_MGR_W as i32,
            DEFAULT_MGR_H as i32,
        )
        .unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        let hits = render(
            &cr,
            &Look::default(),
            &state,
            DEFAULT_MGR_W as f64,
            DEFAULT_MGR_H as f64,
            None,
            None,
        );

        assert!(hits
            .targets
            .iter()
            .any(|t| t.action == ManagerHit::ToggleViewMode));
        assert!(hits.left_grid_cols >= 3);
        // Column headers are hidden in Grid view.
        assert!(!hits
            .targets
            .iter()
            .any(|t| matches!(t.action, ManagerHit::SortCol(_, _))));

        // Hit-testing tile 0 and tile 1 lands on FileRow(Left, 0) and FileRow(Left, 1).
        let list_r = hits.left_list_rect.expect("grid list rect");
        let m = compute_grid_metrics(list_r.w);
        assert_eq!(m.cols, hits.left_grid_cols);
        let r0 = grid_tile_rect(list_r, &m, 0, 0.0);
        let r1 = grid_tile_rect(list_r, &m, 1, 0.0);
        assert!(r1.x > r0.x);
        assert_eq!(
            hits.hit_test(r0.x + r0.w * 0.5, r0.y + r0.h * 0.5)
                .map(|h| h.action.clone()),
            Some(ManagerHit::FileRow(PaneId::Left, 0))
        );
        assert_eq!(
            hits.hit_test(r1.x + r1.w * 0.5, r1.y + r1.h * 0.5)
                .map(|h| h.action.clone()),
            Some(ManagerHit::FileRow(PaneId::Left, 1))
        );

        // Uncached image entry is queued in missing_thumbs.
        assert_eq!(hits.missing_thumbs.len(), 1);
        assert!(hits.missing_thumbs[0].0.ends_with("b-photo.png"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn context_menu_backdrop_blocks_clicks_on_disabled_rows_and_outside() {
        let root =
            std::env::temp_dir().join(format!("infynitae-files-mgr-ctx-bg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let data_home = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data_home).unwrap();
        fs::write(home.join("doc.txt"), b"hello").unwrap();

        let (mut state, _) = ManagerState::new(
            home.clone(),
            Places::default(),
            Arc::new(MimeDb::default()),
            Some(home.clone()),
            Vec::new(),
            Some(data_home),
        );
        let entries = crate::fs_list::list_directory_sync(&home, &state.mime_db);
        let _ = state.apply_dir_loaded(0, PaneId::Left, home.clone(), entries);
        let _ = state.open_context_menu(PaneId::Left, Some(0), (300.0, 200.0));

        let surf = cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            DEFAULT_MGR_W as i32,
            DEFAULT_MGR_H as i32,
        )
        .unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        let hits = render(
            &cr,
            &Look::default(),
            &state,
            DEFAULT_MGR_W as f64,
            DEFAULT_MGR_H as f64,
            None,
            None,
        );

        // Clicking outside the menu lands on ContextBackdrop (never on underlying FileRow).
        assert_eq!(
            hits.hit_test(10.0, 10.0).map(|h| h.action.clone()),
            Some(ManagerHit::ContextBackdrop)
        );
        // Clicking the menu's padding / disabled Paste row lands on ContextMenuBg (not FileRow).
        let menu_bg = hits
            .targets
            .iter()
            .find(|t| t.action == ManagerHit::ContextMenuBg)
            .expect("ContextMenuBg target");
        assert_eq!(
            hits.hit_test(menu_bg.rect.x + 2.0, menu_bg.rect.y + 2.0)
                .map(|h| h.action.clone()),
            Some(ManagerHit::ContextMenuBg)
        );
        // Toolbar icon buttons record tooltips.
        assert!(hits.tooltips.iter().any(|(_, l)| *l == "Back"));
        assert!(hits.tooltips.iter().any(|(_, l)| *l == "New folder"));

        let _ = fs::remove_dir_all(&root);
    }
}
