//! A list of names with checkboxes.

use ratatui::crossterm::event::{KeyCode, KeyEvent};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ChecklistStep {
    Stay,
    Accept,
    Cancel,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChecklistLine {
    Name,
    AtCursor,
    // A line that is not a name: the filter, or the number of names
    // scrolled out of view.
    Note,
}

/// A list of names with checkboxes, and a filter for long lists.
pub(super) struct Checklist<P> {
    pub(super) title: String,
    // What the caller does with the ticked names.
    pub(super) purpose: P,
    pub(super) items: Vec<(String, bool)>,
    // An index into the names that match the filter.
    pub(super) cursor: usize,
    pub(super) filter: String,
    pub(super) filtering: bool,
}

impl<P> Checklist<P> {
    /// A checklist of `names`. The names in `ticked` start ticked, and the
    /// cursor starts on the first ticked name.
    pub(super) fn new(
        title: String,
        purpose: P,
        names: Vec<String>,
        ticked: &[String],
    ) -> Checklist<P> {
        let cursor = names
            .iter()
            .position(|name| ticked.contains(name))
            .unwrap_or(0);
        Checklist {
            title,
            purpose,
            items: names
                .into_iter()
                .map(|name| {
                    let checked = ticked.contains(&name);
                    (name, checked)
                })
                .collect(),
            cursor,
            filter: String::new(),
            filtering: false,
        }
    }

    /// The indices of the items that match the filter.
    pub(super) fn visible(&self) -> Vec<usize> {
        let filter = self.filter.to_lowercase();
        (0..self.items.len())
            .filter(|index| self.items[*index].0.to_lowercase().contains(&filter))
            .collect()
    }

    pub(super) fn checked(self) -> Vec<String> {
        self.items
            .into_iter()
            .filter_map(|(name, checked)| checked.then_some(name))
            .collect()
    }

    /// Change the filter. The cursor stays on its item if the item still
    /// matches.
    pub(super) fn refilter(&mut self, change: impl FnOnce(&mut String)) {
        let item = self.visible().get(self.cursor).copied();
        change(&mut self.filter);
        self.cursor = item
            .and_then(|item| self.visible().iter().position(|index| *index == item))
            .unwrap_or(0);
    }

    pub(super) fn step(&mut self, rows: isize) {
        let count = self.visible().len() as isize;
        if count > 0 {
            self.cursor = (self.cursor as isize + rows).rem_euclid(count) as usize;
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> ChecklistStep {
        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filtering = false;
                    self.refilter(String::clear);
                }
                KeyCode::Enter => self.filtering = false,
                KeyCode::Backspace => self.refilter(|filter| {
                    filter.pop();
                }),
                KeyCode::Down => self.step(1),
                KeyCode::Up => self.step(-1),
                KeyCode::Char(typed) => self.refilter(|filter| filter.push(typed)),
                _ => {}
            }
            return ChecklistStep::Stay;
        }
        match key.code {
            KeyCode::Esc if self.filter.is_empty() => return ChecklistStep::Cancel,
            KeyCode::Esc => self.refilter(String::clear),
            KeyCode::Char('q') => return ChecklistStep::Quit,
            KeyCode::Enter => return ChecklistStep::Accept,
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Char(' ') => {
                if let Some(item) = self.visible().get(self.cursor) {
                    self.items[*item].1 = !self.items[*item].1;
                }
            }
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => self.step(1),
            KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => self.step(-1),
            _ => {}
        }
        ChecklistStep::Stay
    }

    /// The title, followed by the number of ticked names. Ticked names can
    /// be scrolled or filtered out of view.
    pub(super) fn heading(&self) -> String {
        let ticked = self.items.iter().filter(|(_, checked)| *checked).count();
        format!("{} ({ticked})", self.title)
    }

    /// The lines to draw: the filter if one is set, then up to `window`
    /// names around the cursor, with a note above and below giving the
    /// number of names not shown.
    pub(super) fn lines(&self, window: usize) -> Vec<(String, ChecklistLine)> {
        let mut lines = Vec::new();
        if self.filtering || !self.filter.is_empty() {
            lines.push((format!("/{}", self.filter), ChecklistLine::Note));
        }
        let visible = self.visible();
        let first = (self.cursor + 1).saturating_sub(window);
        let last = visible.len().min(first + window);
        if first > 0 {
            lines.push((format!("↑ {first} more"), ChecklistLine::Note));
        }
        for (row, item) in visible.iter().enumerate().take(last).skip(first) {
            let (name, checked) = &self.items[*item];
            let mark = if *checked { "x" } else { " " };
            let kind = if row == self.cursor {
                ChecklistLine::AtCursor
            } else {
                ChecklistLine::Name
            };
            lines.push((format!("[{mark}] {name}"), kind));
        }
        if last < visible.len() {
            lines.push((
                format!("↓ {} more", visible.len() - last),
                ChecklistLine::Note,
            ));
        }
        lines
    }
}
