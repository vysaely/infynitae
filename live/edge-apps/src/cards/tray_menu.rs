//! A tray app's own menu as a card (`apps/menu=<tray id>`): the entries the app gives over
//! `com.canonical.dbusmenu` (Steam's Library, Store, Friends...), shown with that app's own card
//! when its tray icon is right-clicked (`cards/apps.rs`, the Background card). A left click on the
//! icon stays the app's own action.

use crate::card::{run_sh, Action, Button, Card, Cx, Data, Event, Hits, Rect, Source, Status};
use crate::draw::{self, Text};
use crate::provider::{CardKind, Size};
use crate::ui;
use cairo::Context;
use std::any::Any;
use std::collections::HashMap;

pub const KIND: CardKind = CardKind {
    id: "menu",
    title: "Menu",
    about: "A tray app's own menu (opened from its icon)",
    sizes: &[Size::M],
    default: Size::M,
    half: false,
    sources: &["traymenu"],
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    /// a check or radio item that is on
    pub checked: bool,
    /// a submenu's name: its entries follow it one level deeper; a click on it does nothing
    pub submenu: bool,
    /// how many submenus deep it is
    pub depth: u8,
}

/// One entry of a dbusmenu layout as the app sends it, its submenu's entries in `children`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Node {
    id: i32,
    label: String,
    visible: bool,
    enabled: bool,
    separator: bool,
    checked: bool,
    is_submenu: bool,
    children: Vec<Node>,
}

/// The menu as one list: a submenu's name, then its entries one level deeper. Hidden entries and
/// ones without a label go, and with them an empty submenu.
fn flatten(nodes: &[Node], depth: u8, out: &mut Vec<MenuEntry>) {
    for n in nodes.iter().filter(|n| n.visible) {
        if n.separator {
            out.push(MenuEntry {
                id: n.id,
                separator: true,
                depth,
                ..MenuEntry::default()
            });
            continue;
        }
        if n.label.is_empty() {
            continue;
        }
        let head = out.len();
        out.push(MenuEntry {
            id: n.id,
            label: n.label.clone(),
            enabled: n.enabled,
            separator: false,
            checked: n.checked,
            submenu: !n.children.is_empty(),
            depth,
        });
        if !n.children.is_empty() {
            flatten(&n.children, depth.saturating_add(1), out);
            if out.len() == head + 1 {
                out.pop();
            }
        }
    }
}

/// One tray app's menu and where to send a click.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Menu {
    pub bus: String,
    pub path: String,
    pub entries: Vec<MenuEntry>,
}

/// Every tray app's menu, by its tray id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenusData {
    pub menus: HashMap<String, Menu>,
}

/// A tray id as it may stand in a card word (letters, digits, `_ . -`); "" when nothing is left.
pub fn word_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        .collect()
}

/// Strips the mnemonic underscores of dbusmenu labels (`_Library` -> `Library`, `__` -> `_`).
pub fn clean_label(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut it = src.chars().peekable();
    while let Some(c) = it.next() {
        if c == '_' {
            if it.peek() == Some(&'_') {
                it.next();
                out.push('_');
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn safe_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/'))
}

/// The command that clicks entry `id` of a menu: only for a bus name and path made of safe
/// characters (they come from the app over D-Bus).
pub fn click_command(menu: &Menu, id: i32) -> Option<String> {
    (safe_token(&menu.bus) && safe_token(&menu.path)).then(|| {
        format!(
            "dbus-send --session --type=method_call --dest='{}' '{}' com.canonical.dbusmenu.Event int32:{id} string:clicked variant:int32:0 uint32:0",
            menu.bus, menu.path
        )
    })
}

/// The render fixture's `traymenu`: one line per entry, `tray id<TAB>bus<TAB>path<TAB>entry id<TAB>label`
/// (`-` as the label: a separator).
pub fn parse_fixture(text: &str) -> MenusData {
    let mut d = MenusData::default();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 5 {
            continue;
        }
        let Ok(id) = f[3].trim().parse() else {
            continue;
        };
        let m = d.menus.entry(word_id(f[0])).or_insert_with(|| Menu {
            bus: f[1].into(),
            path: f[2].into(),
            entries: Vec::new(),
        });
        m.entries.push(MenuEntry {
            id,
            label: if f[4] == "-" {
                String::new()
            } else {
                clean_label(f[4])
            },
            enabled: true,
            separator: f[4] == "-",
            ..MenuEntry::default()
        });
    }
    d
}

type Layout = (
    u32,
    (
        i32,
        HashMap<String, zbus::OwnedVariant>,
        Vec<zbus::OwnedVariant>,
    ),
);
type Item = (
    i32,
    HashMap<String, zbus::OwnedVariant>,
    Vec<zbus::OwnedVariant>,
);

/// One layout entry and its submenu's entries, read from the variants of `GetLayout`.
fn node(v: zbus::OwnedVariant) -> Option<Node> {
    let (id, p, children) = Item::try_from(v).ok()?;
    let text = |k: &str| {
        p.get(k)
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .to_string()
    };
    let flag = |k: &str| {
        p.get(k)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(true)
    };
    let toggle_on = p.get("toggle-state").and_then(|v| i32::try_from(v).ok()) == Some(1);
    Some(Node {
        id,
        label: clean_label(&text("label")),
        visible: flag("visible"),
        enabled: flag("enabled"),
        separator: text("type") == "separator",
        checked: !text("toggle-type").is_empty() && toggle_on,
        is_submenu: text("children-display") == "submenu",
        children: children.into_iter().filter_map(node).collect(),
    })
}

async fn populate_submenus(proxy: &zbus::Proxy<'_>, props: &[&str], nodes: &mut [Node], depth: u8) {
    if depth >= 4 {
        return;
    }
    for n in nodes {
        if !n.visible || (!n.is_submenu && n.children.is_empty()) {
            continue;
        }
        let _ = proxy
            .call::<&str, (i32,), bool>("AboutToShow", &(n.id,))
            .await;
        if n.children.is_empty() {
            if let Ok((_, (_, _, sub))) = proxy
                .call::<_, _, Layout>("GetLayout", &(n.id, 1i32, props))
                .await
            {
                n.children = sub.into_iter().filter_map(node).collect();
            }
        }
        if !n.children.is_empty() {
            Box::pin(populate_submenus(proxy, props, &mut n.children, depth + 1)).await;
        }
    }
}

fn fetch_menu(conn: &zbus::Connection, bus: &str, path: &str) -> Vec<MenuEntry> {
    zbus::block_on(async {
        let Ok(proxy) = zbus::Proxy::new(conn, bus, path, "com.canonical.dbusmenu").await else {
            return Vec::new();
        };
        let _ = proxy.call::<&str, (i32,), bool>("AboutToShow", &(0,)).await;
        let props = [
            "label",
            "visible",
            "enabled",
            "type",
            "toggle-type",
            "toggle-state",
            "children-display",
        ];
        // depth -1: the submenus' entries too
        let Ok((_, (_, _, children))) = proxy
            .call::<_, _, Layout>("GetLayout", &(0i32, -1i32, &props[..]))
            .await
        else {
            return Vec::new();
        };
        let mut nodes: Vec<Node> = children.into_iter().filter_map(node).collect();
        // Lazy dbusmenu submenus populate only after AboutToShow(submenu_id).
        populate_submenus(&proxy, &props, &mut nodes, 0).await;
        let mut out = Vec::new();
        flatten(&nodes, 0, &mut out);
        out
    })
}

/// Every tray app's menu, read over D-Bus off the UI thread (the fixture's `traymenu` in a render).
#[derive(Default)]
pub struct MenusSource;

impl Source for MenusSource {
    fn fetch(&mut self) -> Data {
        if std::env::var_os("INFYNITAE_EDGE_RENDER_DATA").is_some_and(|p| !p.is_empty()) {
            return Box::new(parse_fixture(&run_sh("traymenu", "")));
        }
        let mut d = MenusData::default();
        let Ok(conn) = crate::dbus::session() else {
            return Box::new(d);
        };
        let (items, _) = super::apps::fetch_dbus_tray_on(&conn);
        for it in items {
            if it.menu_path.is_empty() || !safe_token(&it.bus_name) || !safe_token(&it.menu_path) {
                continue;
            }
            let entries = fetch_menu(&conn, &it.bus_name, &it.menu_path);
            d.menus.insert(
                word_id(&it.id),
                Menu {
                    bus: it.bus_name.clone(),
                    path: it.menu_path.clone(),
                    entries,
                },
            );
        }
        Box::new(d)
    }
}

const ENTRY: u32 = 10;

pub struct MenuCard {
    pub id: String,
    menu: Option<Menu>,
    loaded: bool,
}

impl MenuCard {
    pub fn new(id: &str) -> MenuCard {
        MenuCard {
            id: word_id(id),
            menu: None,
            loaded: false,
        }
    }
    fn rows(&self) -> Vec<(usize, &MenuEntry)> {
        self.menu
            .as_ref()
            .map(|m| m.entries.iter().enumerate().collect())
            .unwrap_or_default()
    }
}

const SEP_H: f64 = 9.0;
/// How far a submenu's entries stand in from its name.
const SUB_INDENT: f64 = 12.0;

/// Draws one small-menu row (tray menu or window menu), with a check mark when `checked`.
#[allow(clippy::too_many_arguments)]
pub fn draw_menu_row(
    cr: &Context,
    cx: &Cx,
    hits: &mut Hits,
    id: u32,
    r: Rect,
    label: &str,
    enabled: bool,
    checked: bool,
) {
    draw_menu_row_styled(cr, cx, hits, id, r, label, enabled, checked, false);
}

/// Draws one menu row with optional destructive (`danger`) styling.
#[allow(clippy::too_many_arguments)]
pub fn draw_menu_row_styled(
    cr: &Context,
    cx: &Cx,
    hits: &mut Hits,
    id: u32,
    r: Rect,
    label: &str,
    enabled: bool,
    checked: bool,
    danger: bool,
) {
    if enabled && !danger {
        ui::list_row(
            cr,
            cx,
            hits,
            id,
            r,
            label,
            "",
            checked,
            checked.then_some(ui::Icon::Check),
        );
    } else if enabled && danger {
        let hot = hits.add(id, r);
        let sel = hits.selected(id);
        if hot || sel {
            ui::light(cr, cx, r);
        }
        draw::text_max(
            cr,
            r.0 + 10.0,
            r.1 + (r.3 - 15.0) / 2.0,
            (r.2 - 20.0).max(0.0),
            &Text {
                size: 13.0,
                bold: false,
                color: cx.theme.alert,
                text: label,
            },
        );
    } else {
        let right_pad = if checked { 28.0 } else { 10.0 };
        draw::text_max(
            cr,
            r.0 + 10.0,
            r.1 + (r.3 - 15.0) / 2.0,
            (r.2 - 10.0 - right_pad).max(0.0),
            &Text {
                size: 13.0,
                bold: false,
                color: cx.theme.muted,
                text: label,
            },
        );
        if checked {
            ui::icon(
                cr,
                ui::Icon::Check,
                r.0 + r.2 - 10.0 - 16.0,
                r.1 + (r.3 - 16.0) / 2.0,
                cx.theme.muted,
            );
        }
    }
}

impl Card for MenuCard {
    fn menu_entries(&self) -> Option<Vec<(u32, String)>> {
        let entries = self
            .rows()
            .into_iter()
            .filter(|(_, e)| !e.separator && e.enabled && !e.submenu)
            .map(|(i, e)| (ENTRY + i as u32, e.label.clone()))
            .collect();
        Some(entries)
    }
    fn apply(&mut self, key: &str, data: &dyn Any) -> bool {
        let (true, Some(d)) = (key == "traymenu", data.downcast_ref::<MenusData>()) else {
            return false;
        };
        let m = d.menus.get(&self.id).cloned();
        let changed = !self.loaded || m != self.menu;
        self.menu = m;
        self.loaded = true;
        changed
    }
    /// The app's name ("Steam"), not "Menu".
    fn title(&self, cx: &Cx) -> Option<String> {
        cx.apps
            .iter()
            .find(|a| {
                a.id.eq_ignore_ascii_case(&self.id)
                    || a.wm_class
                        .as_deref()
                        .is_some_and(|w| w.eq_ignore_ascii_case(&self.id))
                    || a.name.eq_ignore_ascii_case(&self.id)
            })
            .map(|a| a.name.clone())
            .or_else(|| Some(self.id.clone()))
    }
    fn status(&self, _: &Cx) -> Status {
        if !self.loaded {
            return Status::Loading;
        }
        match &self.menu {
            Some(m) if m.entries.iter().any(|e| !e.separator) => Status::Ready,
            _ => Status::Missing("This app gives no menu".into()),
        }
    }
    fn height(&self, _: &Cx, _: f64) -> f64 {
        self.rows()
            .iter()
            .map(|(_, e)| if e.separator { SEP_H } else { ui::LIST_ROW_H })
            .sum()
    }
    fn draw(&self, cr: &Context, cx: &Cx, body: Rect, hits: &mut Hits) {
        let mut y = body.1;
        for (i, e) in self.rows() {
            if e.separator {
                draw::set(cr, cx.theme.edge);
                cr.rectangle(body.0 + 8.0, y + SEP_H / 2.0, body.2 - 16.0, 1.0);
                let _ = cr.fill();
                y += SEP_H;
                continue;
            }
            let indent = f64::from(e.depth) * SUB_INDENT;
            let r = (body.0 + indent, y, body.2 - indent, ui::LIST_ROW_H);
            draw_menu_row(
                cr,
                cx,
                hits,
                ENTRY + i as u32,
                r,
                &e.label,
                e.enabled && !e.submenu,
                e.checked,
            );
            if e.submenu {
                // Chevron aligned in the right icon column so submenu headers stay distinct from disabled leaves.
                draw::set(cr, cx.theme.muted);
                cr.set_line_width(1.3);
                let cx_i = r.0 + r.2 - 18.0;
                let cy_i = r.1 + r.3 / 2.0;
                cr.move_to(cx_i - 3.0, cy_i - 2.0);
                cr.line_to(cx_i, cy_i + 1.5);
                cr.line_to(cx_i + 3.0, cy_i - 2.0);
                let _ = cr.stroke();
            }
            y += ui::LIST_ROW_H;
        }
    }
    fn event(&mut self, ev: &Event, _: &Cx, out: &mut Vec<Action>) -> bool {
        let Event::Press {
            hit,
            button: Button::Left,
            ..
        } = ev
        else {
            return false;
        };
        let Some(m) = &self.menu else { return false };
        let Some(e) = hit
            .checked_sub(ENTRY)
            .and_then(|i| m.entries.get(i as usize))
            .filter(|e| e.enabled && !e.separator && !e.submenu)
        else {
            return false;
        };
        let Some(cmd) = click_command(m, e.id) else {
            return false;
        };
        out.push(Action::Run(cmd));
        out.push(Action::ClosePanel);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::settings::tests::test_cx;
    use crate::theme::Theme;

    #[test]
    fn labels_lose_their_mnemonics_and_ids_their_odd_characters() {
        assert_eq!(clean_label("_Library"), "Library");
        assert_eq!(clean_label("a__b"), "a_b");
        assert_eq!(word_id("chrome_status/icon 1;x"), "chrome_statusicon1x");
    }

    fn leaf(id: i32, label: &str) -> Node {
        Node {
            id,
            label: label.into(),
            visible: true,
            enabled: true,
            ..Node::default()
        }
    }

    #[test]
    fn submenus_list_their_entries_under_their_name_and_checks_show() {
        let nodes = vec![
            Node {
                checked: true,
                ..leaf(1, "Show window")
            },
            Node {
                children: vec![leaf(3, "Low"), leaf(4, "High")],
                ..leaf(2, "Quality")
            },
            Node {
                children: vec![Node {
                    visible: false,
                    ..leaf(6, "Hidden")
                }],
                ..leaf(5, "Empty")
            },
            leaf(7, "Quit"),
        ];
        let mut out = Vec::new();
        flatten(&nodes, 0, &mut out);
        let got: Vec<(i32, bool, bool, u8)> = out
            .iter()
            .map(|e| (e.id, e.checked, e.submenu, e.depth))
            .collect();
        assert_eq!(
            got,
            [
                (1, true, false, 0),
                (2, false, true, 0),
                (3, false, false, 1),
                (4, false, false, 1),
                (7, false, false, 0)
            ]
        );

        // a click on the submenu's name sends nothing; one on its entry sends that entry
        let th = Theme::from_config(&crate::config::Config::from_text(""));
        let cx = test_cx(&th);
        let mut c = MenuCard::new("app");
        let mut d = MenusData::default();
        d.menus.insert(
            "app".into(),
            Menu {
                bus: ":1.3".into(),
                path: "/Menu".into(),
                entries: out,
            },
        );
        c.apply("traymenu", &d as &dyn Any);
        let press = |hit| Event::Press {
            hit,
            button: Button::Left,
            at: (0.0, 0.0),
        };
        let mut acts = Vec::new();
        assert!(!c.event(&press(ENTRY + 1), &cx, &mut acts));
        assert!(acts.is_empty());
        assert!(c.event(&press(ENTRY + 2), &cx, &mut acts));
        assert!(matches!(&acts[0], Action::Run(s) if s.contains("int32:3 ")));
    }

    #[test]
    fn a_click_sends_the_entry_and_unsafe_names_send_nothing() {
        let m = Menu {
            bus: ":1.42".into(),
            path: "/MenuBar".into(),
            entries: vec![],
        };
        assert_eq!(
            click_command(&m, 7).unwrap(),
            "dbus-send --session --type=method_call --dest=':1.42' '/MenuBar' com.canonical.dbusmenu.Event int32:7 string:clicked variant:int32:0 uint32:0"
        );
        let bad = Menu {
            bus: ":1.42'; rm -rf ~; '".into(),
            ..m
        };
        assert!(click_command(&bad, 7).is_none());
    }

    #[test]
    fn the_card_lists_its_apps_entries_and_a_click_runs_one() {
        let th = Theme::from_config(&crate::config::Config::from_text(""));
        let cx = test_cx(&th);
        let d = parse_fixture(
            "steam\t:1.9\t/MenuBar\t1\t_Library\nsteam\t:1.9\t/MenuBar\t2\t-\nsteam\t:1.9\t/MenuBar\t3\tStore\nother\t:1.5\t/M\t1\tQuit\n",
        );
        let mut c = MenuCard::new("steam");
        assert_eq!(c.status(&cx), Status::Loading);
        c.apply("traymenu", &d as &dyn Any);
        assert_eq!(c.status(&cx), Status::Ready);
        assert_eq!(c.height(&cx, 300.0), 2.0 * ui::LIST_ROW_H + SEP_H);
        let mut out = Vec::new();
        assert!(c.event(
            &Event::Press {
                hit: ENTRY,
                button: Button::Left,
                at: (0.0, 0.0)
            },
            &cx,
            &mut out
        ));
        assert!(matches!(&out[0], Action::Run(s) if s.contains("int32:1 ")));
        assert_eq!(out[1], Action::ClosePanel);
        // the separator is no entry
        out.clear();
        assert!(!c.event(
            &Event::Press {
                hit: ENTRY + 1,
                button: Button::Left,
                at: (0.0, 0.0)
            },
            &cx,
            &mut out
        ));
        let mut none = MenuCard::new("nothing");
        none.apply("traymenu", &d as &dyn Any);
        assert!(matches!(none.status(&cx), Status::Missing(_)));
    }
}
