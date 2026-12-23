//! Editor, page-list, selection, undo/redo, and UI interaction state for `infynitae-calc`.

use crate::engine::{self, LineEval, SheetEval};
use crate::store::{self, Notebook, Page};
use std::time::{Duration, Instant};

const MAX_UNDO: usize = 128;
pub const TOAST_TTL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
struct UndoEntry {
    text: String,
    cursor: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Copy(String),
    Paste,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    ToggleSidebar,
    NewPage,
    Page(usize),
    DeletePage(usize),
    Answer(usize),
    Editor,
    RenameField,
}

pub struct State {
    pub nb: Notebook,
    pub eval: SheetEval,
    pub cursor: usize,
    pub anchor: Option<usize>,
    pub scroll: f64,
    pub sidebar_scroll: f64,
    pub sidebar_open: bool,
    /// Inline page rename buffer: `Some((page_idx, draft_title))`.
    pub renaming: Option<(usize, String)>,
    pub toast: Option<(String, Instant)>,
    pub needs_save: bool,
    pub last_edit: Option<Instant>,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    /// Preferred horizontal column when moving Up/Down across shorter lines.
    preferred_col: Option<usize>,
}

impl State {
    pub fn new(nb: Notebook) -> Self {
        let text = nb.pages[nb.active].text.clone();
        let cursor = text.len();
        let eval = engine::evaluate_sheet(&text);
        Self {
            nb,
            eval,
            cursor,
            anchor: None,
            scroll: 0.0,
            sidebar_scroll: 0.0,
            sidebar_open: true,
            renaming: None,
            toast: None,
            needs_save: false,
            last_edit: None,
            undo: Vec::new(),
            redo: Vec::new(),
            preferred_col: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.nb.pages[self.nb.active].text
    }

    pub fn active_page(&self) -> &Page {
        &self.nb.pages[self.nb.active]
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        if a == self.cursor {
            None
        } else if a < self.cursor {
            Some((a, self.cursor))
        } else {
            Some((self.cursor, a))
        }
    }

    /// Returns `(line_index, byte_offset_within_line)` for `byte_pos`.
    pub fn line_col(&self, byte_pos: usize) -> (usize, usize) {
        let t = self.text();
        let pos = byte_pos.min(t.len());
        let before = &t[..pos];
        let line = before.bytes().filter(|&b| b == b'\n').count();
        let col = match before.rfind('\n') {
            Some(nl) => pos - nl - 1,
            None => pos,
        };
        (line, col)
    }

    /// Returns byte range `(start, end)` of line `idx` (excluding trailing `\n`).
    pub fn line_byte_range(&self, idx: usize) -> (usize, usize) {
        let t = self.text();
        let mut cur_line = 0;
        let mut start = 0;
        for (i, b) in t.bytes().enumerate() {
            if b == b'\n' {
                if cur_line == idx {
                    return (start, i);
                }
                cur_line += 1;
                start = i + 1;
            }
        }
        (start, t.len())
    }

    pub fn line_count(&self) -> usize {
        self.text().bytes().filter(|&b| b == b'\n').count() + 1
    }

    fn push_undo(&mut self) {
        let entry = UndoEntry {
            text: self.text().to_string(),
            cursor: self.cursor,
        };
        if self.undo.last().is_some_and(|e| e.text == entry.text) {
            return;
        }
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(entry);
        self.redo.clear();
    }

    fn mark_edited(&mut self, now: Instant) {
        self.eval = engine::evaluate_sheet(self.text());
        self.needs_save = true;
        self.last_edit = Some(now);
        self.preferred_col = None;
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, now: Instant) {
        self.toast = Some((msg.into(), now));
    }

    pub fn expire_toast(&mut self, now: Instant) -> bool {
        if let Some((_, at)) = &self.toast {
            if now.duration_since(*at) >= TOAST_TTL {
                self.toast = None;
                return true;
            }
        }
        false
    }

    // ---------------------------------------------------------------------------------------------
    // Page operations

    pub fn select_page(&mut self, idx: usize) {
        if idx >= self.nb.pages.len() || idx == self.nb.active {
            self.renaming = None;
            return;
        }
        self.commit_rename();
        self.nb.active = idx;
        self.cursor = self.text().len();
        self.anchor = None;
        self.scroll = 0.0;
        self.undo.clear();
        self.redo.clear();
        self.preferred_col = None;
        self.eval = engine::evaluate_sheet(self.text());
        self.needs_save = true;
    }

    pub fn cycle_page(&mut self, delta: isize) {
        let n = self.nb.pages.len() as isize;
        if n <= 1 {
            return;
        }
        let next = (self.nb.active as isize + delta).rem_euclid(n) as usize;
        self.select_page(next);
    }

    pub fn new_page(&mut self, now: Instant) {
        self.commit_rename();
        let id = store::next_page_id(&self.nb.pages);
        let num = self.nb.pages.len() + 1;
        let title = format!("Note {num}");
        self.nb.pages.push(Page {
            id,
            title: title.clone(),
            text: String::new(),
        });
        let idx = self.nb.pages.len() - 1;
        self.nb.active = idx;
        self.cursor = 0;
        self.anchor = None;
        self.scroll = 0.0;
        self.undo.clear();
        self.redo.clear();
        self.eval = engine::evaluate_sheet("");
        self.renaming = Some((idx, title));
        self.needs_save = true;
        self.last_edit = Some(now);
    }

    pub fn delete_page(&mut self, idx: usize, now: Instant) {
        if idx >= self.nb.pages.len() {
            return;
        }
        self.renaming = None;
        if self.nb.pages.len() == 1 {
            // Keep at least one page: clear its text cleanly.
            self.push_undo();
            self.nb.pages[0].text.clear();
            self.cursor = 0;
            self.anchor = None;
            self.scroll = 0.0;
            self.mark_edited(now);
            return;
        }
        self.nb.pages.remove(idx);
        if self.nb.active >= self.nb.pages.len() {
            self.nb.active = self.nb.pages.len() - 1;
        } else if idx < self.nb.active {
            self.nb.active -= 1;
        }
        self.cursor = self.text().len();
        self.anchor = None;
        self.scroll = 0.0;
        self.undo.clear();
        self.redo.clear();
        self.eval = engine::evaluate_sheet(self.text());
        self.needs_save = true;
        self.last_edit = Some(now);
    }

    pub fn start_rename(&mut self, idx: usize) {
        if let Some(p) = self.nb.pages.get(idx) {
            self.renaming = Some((idx, p.title.clone()));
        }
    }

    pub fn commit_rename(&mut self) {
        if let Some((idx, draft)) = self.renaming.take() {
            let trimmed = draft.trim();
            if !trimmed.is_empty() {
                if let Some(p) = self.nb.pages.get_mut(idx) {
                    if p.title != trimmed {
                        p.title = trimmed.to_string();
                        self.needs_save = true;
                    }
                }
            }
        }
    }

    pub fn cancel_rename(&mut self) {
        self.renaming = None;
    }

    pub fn rename_insert(&mut self, s: &str) {
        if let Some((_, ref mut draft)) = self.renaming {
            for ch in s.chars() {
                if !ch.is_control() && draft.chars().count() < 28 {
                    draft.push(ch);
                }
            }
        }
    }

    pub fn rename_backspace(&mut self) {
        if let Some((_, ref mut draft)) = self.renaming {
            draft.pop();
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Text editing

    pub fn insert_text(&mut self, s: &str, now: Instant) {
        if s.is_empty() {
            return;
        }
        let cleaned: String = s.replace("\r\n", "\n").replace('\r', "\n");
        self.push_undo();
        if let Some((a, b)) = self.selection_range() {
            self.nb.pages[self.nb.active].text.replace_range(a..b, "");
            self.cursor = a;
            self.anchor = None;
        }
        let pos = self.cursor.min(self.text().len());
        self.nb.pages[self.nb.active].text.insert_str(pos, &cleaned);
        self.cursor = pos + cleaned.len();
        self.mark_edited(now);
    }

    pub fn backspace(&mut self, word: bool, now: Instant) {
        if let Some((a, b)) = self.selection_range() {
            self.push_undo();
            self.nb.pages[self.nb.active].text.replace_range(a..b, "");
            self.cursor = a;
            self.anchor = None;
            self.mark_edited(now);
            return;
        }
        if self.cursor == 0 {
            return;
        }
        self.push_undo();
        let target = if word {
            prev_word_boundary(self.text(), self.cursor)
        } else {
            prev_char_boundary(self.text(), self.cursor)
        };
        self.nb.pages[self.nb.active]
            .text
            .replace_range(target..self.cursor, "");
        self.cursor = target;
        self.mark_edited(now);
    }

    pub fn delete(&mut self, word: bool, now: Instant) {
        if let Some((a, b)) = self.selection_range() {
            self.push_undo();
            self.nb.pages[self.nb.active].text.replace_range(a..b, "");
            self.cursor = a;
            self.anchor = None;
            self.mark_edited(now);
            return;
        }
        if self.cursor >= self.text().len() {
            return;
        }
        self.push_undo();
        let target = if word {
            next_word_boundary(self.text(), self.cursor)
        } else {
            next_char_boundary(self.text(), self.cursor)
        };
        self.nb.pages[self.nb.active]
            .text
            .replace_range(self.cursor..target, "");
        self.mark_edited(now);
    }

    pub fn undo(&mut self, now: Instant) {
        let Some(prev) = self.undo.pop() else {
            return;
        };
        self.redo.push(UndoEntry {
            text: self.text().to_string(),
            cursor: self.cursor,
        });
        self.nb.pages[self.nb.active].text = prev.text;
        self.cursor = prev.cursor.min(self.text().len());
        self.anchor = None;
        self.mark_edited(now);
    }

    pub fn redo(&mut self, now: Instant) {
        let Some(next) = self.redo.pop() else {
            return;
        };
        self.undo.push(UndoEntry {
            text: self.text().to_string(),
            cursor: self.cursor,
        });
        self.nb.pages[self.nb.active].text = next.text;
        self.cursor = next.cursor.min(self.text().len());
        self.anchor = None;
        self.mark_edited(now);
    }

    pub fn select_all(&mut self) {
        let len = self.text().len();
        if len > 0 {
            self.anchor = Some(0);
            self.cursor = len;
        }
    }

    pub fn copy(&mut self, now: Instant) -> Option<Effect> {
        if let Some((a, b)) = self.selection_range() {
            let txt = self.text()[a..b].to_string();
            self.set_toast("Copied selection", now);
            return Some(Effect::Copy(txt));
        }
        // No selection: copy the active line's evaluated answer if present.
        let (line, _) = self.line_col(self.cursor);
        self.copy_answer(line, now)
    }

    pub fn cut(&mut self, now: Instant) -> Option<Effect> {
        let (a, b) = self.selection_range()?;
        let txt = self.text()[a..b].to_string();
        self.push_undo();
        self.nb.pages[self.nb.active].text.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = None;
        self.mark_edited(now);
        Some(Effect::Copy(txt))
    }

    pub fn copy_answer(&mut self, line: usize, now: Instant) -> Option<Effect> {
        if let Some(LineEval::Value {
            formatted,
            raw_copy,
            ..
        }) = self.eval.lines.get(line)
        {
            let raw = raw_copy.clone();
            let disp = formatted.clone();
            self.set_toast(format!("Copied {disp}"), now);
            return Some(Effect::Copy(raw));
        }
        None
    }

    // ---------------------------------------------------------------------------------------------
    // Cursor navigation

    fn update_selection(&mut self, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
    }

    pub fn move_left(&mut self, word: bool, extend: bool) {
        if !extend {
            if let Some((a, _)) = self.selection_range() {
                self.cursor = a;
                self.anchor = None;
                self.preferred_col = None;
                return;
            }
        }
        self.update_selection(extend);
        self.cursor = if word {
            prev_word_boundary(self.text(), self.cursor)
        } else {
            prev_char_boundary(self.text(), self.cursor)
        };
        self.preferred_col = None;
    }

    pub fn move_right(&mut self, word: bool, extend: bool) {
        if !extend {
            if let Some((_, b)) = self.selection_range() {
                self.cursor = b;
                self.anchor = None;
                self.preferred_col = None;
                return;
            }
        }
        self.update_selection(extend);
        self.cursor = if word {
            next_word_boundary(self.text(), self.cursor)
        } else {
            next_char_boundary(self.text(), self.cursor)
        };
        self.preferred_col = None;
    }

    pub fn move_home(&mut self, doc: bool, extend: bool) {
        self.update_selection(extend);
        if doc {
            self.cursor = 0;
        } else {
            let (line, _) = self.line_col(self.cursor);
            self.cursor = self.line_byte_range(line).0;
        }
        self.preferred_col = None;
    }

    pub fn move_end(&mut self, doc: bool, extend: bool) {
        self.update_selection(extend);
        if doc {
            self.cursor = self.text().len();
        } else {
            let (line, _) = self.line_col(self.cursor);
            self.cursor = self.line_byte_range(line).1;
        }
        self.preferred_col = None;
    }

    pub fn move_vertical(&mut self, delta: isize, extend: bool) {
        self.update_selection(extend);
        let (cur_line, cur_col_bytes) = self.line_col(self.cursor);
        let (ls, _) = self.line_byte_range(cur_line);
        let cur_chars = self.text()[ls..ls + cur_col_bytes].chars().count();
        let want_chars = self.preferred_col.unwrap_or(cur_chars);
        let total = self.line_count();
        let target_line = (cur_line as isize + delta).clamp(0, total as isize - 1) as usize;
        let (ts, te) = self.line_byte_range(target_line);
        let line_str = &self.text()[ts..te];
        let byte_off = line_str
            .char_indices()
            .nth(want_chars)
            .map_or(line_str.len(), |(i, _)| i);
        self.cursor = ts + byte_off;
        self.preferred_col = Some(want_chars);
    }

    pub fn set_cursor_at(&mut self, byte_pos: usize, extend: bool) {
        self.update_selection(extend);
        self.cursor = byte_pos.min(self.text().len());
        self.preferred_col = None;
    }

    pub fn select_word_at(&mut self, byte_pos: usize) {
        let t = self.text();
        let pos = byte_pos.min(t.len());
        let start = prev_word_boundary(t, pos);
        let end = next_word_boundary(t, pos);
        self.anchor = Some(start);
        self.cursor = end;
        self.preferred_col = None;
    }

    pub fn ensure_cursor_visible(&mut self, row_h: f64, view_h: f64) {
        let pad_y = 10.0;
        let (line, _) = self.line_col(self.cursor);
        let top = line as f64 * row_h;
        let bot = pad_y * 2.0 + (line + 1) as f64 * row_h;
        if top < self.scroll {
            self.scroll = top;
        } else if bot > self.scroll + view_h {
            self.scroll = (bot - view_h).max(0.0);
        }
    }
}

fn prev_char_boundary(s: &str, pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut i = pos.min(s.len()) - 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, pos: usize) -> usize {
    let len = s.len();
    if pos >= len {
        return len;
    }
    let mut i = pos + 1;
    while i < len && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.'
}

fn prev_word_boundary(s: &str, pos: usize) -> usize {
    let mut i = pos.min(s.len());
    if i == 0 {
        return 0;
    }
    // Skip whitespace / punctuation left.
    while i > 0 {
        let p = prev_char_boundary(s, i);
        let ch = s[p..i].chars().next().unwrap();
        if ch == '\n' {
            return if i == pos { p } else { i };
        }
        if is_word_char(ch) {
            break;
        }
        i = p;
    }
    while i > 0 {
        let p = prev_char_boundary(s, i);
        let ch = s[p..i].chars().next().unwrap();
        if !is_word_char(ch) {
            break;
        }
        i = p;
    }
    i
}

fn next_word_boundary(s: &str, pos: usize) -> usize {
    let len = s.len();
    let mut i = pos.min(len);
    if i >= len {
        return len;
    }
    while i < len {
        let n = next_char_boundary(s, i);
        let ch = s[i..n].chars().next().unwrap();
        if ch == '\n' {
            return if i == pos { n } else { i };
        }
        if !is_word_char(ch) {
            break;
        }
        i = n;
    }
    while i < len {
        let n = next_char_boundary(s, i);
        let ch = s[i..n].chars().next().unwrap();
        if ch == '\n' || is_word_char(ch) {
            break;
        }
        i = n;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_undo_redo_and_copy_answer_work() {
        let now = Instant::now();
        let mut st = State::new(Notebook::default());
        st.insert_text("loot = 250k\nloot / 4", now);
        assert_eq!(st.line_count(), 2);
        assert_eq!(st.copy(now), Some(Effect::Copy("62500".into())));

        st.undo(now);
        assert_eq!(st.text(), "");
        st.redo(now);
        assert_eq!(st.text(), "loot = 250k\nloot / 4");
    }

    #[test]
    fn pages_create_rename_switch_and_delete() {
        let now = Instant::now();
        let mut st = State::new(Notebook::default());
        st.new_page(now);
        assert_eq!(st.nb.pages.len(), 2);
        assert_eq!(st.nb.active, 1);
        st.renaming = Some((1, "Arma Mortar".into()));
        st.commit_rename();
        assert_eq!(st.active_page().title, "Arma Mortar");

        st.select_page(0);
        assert_eq!(st.nb.active, 0);
        st.delete_page(1, now);
        assert_eq!(st.nb.pages.len(), 1);
        assert_eq!(st.nb.active, 0);
    }
}
