//! A table of keyed rows with a cursor.

use std::time::SystemTime;

use ratatui::widgets::TableState;

use crate::dates;

/// One table cell: text plus the status vocabulary's style word, if any.
///
/// A cell may instead hold a moment, worded as "how long ago" at draw time
/// so it stays current between refreshes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CellValue {
    pub(super) text: String,
    pub(super) since: Option<SystemTime>,
    pub(super) style: Option<&'static str>,
}

impl CellValue {
    pub(super) fn plain(text: impl Into<String>) -> CellValue {
        CellValue {
            text: text.into(),
            ..CellValue::default()
        }
    }

    pub(super) fn styled(text: impl Into<String>, style: Option<&'static str>) -> CellValue {
        CellValue {
            text: text.into(),
            style,
            ..CellValue::default()
        }
    }

    pub(super) fn since(at: SystemTime) -> CellValue {
        CellValue {
            since: Some(at),
            ..CellValue::default()
        }
    }

    pub(super) fn text_at(&self, now: SystemTime) -> String {
        match self.since {
            Some(at) => dates::relative_time(at, now),
            None => self.text.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct TableRow {
    pub(super) key: String,
    // Rows of one group are adjacent. Values shared by the group are shown
    // on its first row only.
    pub(super) group: String,
    pub(super) cells: Vec<CellValue>,
    // Painted dimmed, to let rows of current interest stand out.
    pub(super) dim: bool,
}

/// Where a row sits in a group of several rows, for the bracket that ties
/// the group's rows to its first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bracket {
    Top,
    Middle,
    Bottom,
}

/// A panel's table: keyed rows plus a cursor, ratatui-agnostic for tests.
pub(super) struct PanelTable {
    pub(super) headers: Vec<String>,
    // The columns a group's rows share, shown on its first row only.
    pub(super) shared: Vec<usize>,
    // The column naming a group, where a bracket ties the group's rows
    // together.
    pub(super) label: Option<usize>,
    // Columns in the order they give way when the table is too wide.
    pub(super) give_way: Vec<usize>,
    pub(super) rows: Vec<TableRow>,
    pub(super) cursor: usize,
    pub(super) view: TableState,
    // Visible rows at the last render, for page-wise movement.
    pub(super) page: usize,
}

impl PanelTable {
    pub(super) fn new(headers: Vec<String>) -> PanelTable {
        PanelTable {
            headers,
            shared: Vec::new(),
            label: None,
            give_way: Vec::new(),
            rows: Vec::new(),
            cursor: 0,
            view: TableState::default(),
            page: 10,
        }
    }

    pub(super) fn clear(&mut self) {
        self.rows.clear();
        self.cursor = 0;
    }

    pub(super) fn add_row(
        &mut self,
        key: impl Into<String>,
        cells: Vec<CellValue>,
    ) -> &mut TableRow {
        let key = key.into();
        self.rows.push(TableRow {
            group: key.clone(),
            key,
            cells,
            dim: false,
        });
        self.rows.last_mut().expect("just pushed")
    }

    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The first row of the group `row` belongs to.
    pub(super) fn group_start(&self, row: usize) -> usize {
        let mut start = row;
        while start > 0 && self.rows[start - 1].group == self.rows[row].group {
            start -= 1;
        }
        start
    }

    /// Whether any group spans several rows.
    pub(super) fn has_multi_row_groups(&self) -> bool {
        (0..self.rows.len()).any(|row| self.bracket(row).is_some())
    }

    /// The bracket piece of `row`, if its group spans several rows.
    pub(super) fn bracket(&self, row: usize) -> Option<Bracket> {
        let group = &self.rows[row].group;
        let continues = row > 0 && self.rows[row - 1].group == *group;
        let continued = self
            .rows
            .get(row + 1)
            .is_some_and(|next| next.group == *group);
        match (continues, continued) {
            (false, false) => None,
            (false, true) => Some(Bracket::Top),
            (true, true) => Some(Bracket::Middle),
            (true, false) => Some(Bracket::Bottom),
        }
    }

    /// Whether `row` belongs to the group under the cursor.
    pub(super) fn in_cursor_group(&self, row: usize) -> bool {
        self.rows
            .get(self.cursor)
            .is_some_and(|cursor| cursor.group == self.rows[row].group)
    }

    /// Put the cursor on the group that contains `row`. A group is always
    /// selected as a whole.
    pub(super) fn move_cursor(&mut self, row: isize) {
        if self.rows.is_empty() {
            self.cursor = 0;
            return;
        }
        let row = row.clamp(0, self.rows.len() as isize - 1) as usize;
        self.cursor = self.group_start(row);
    }

    /// Move the cursor by `groups` groups, stopping at either end.
    pub(super) fn step(&mut self, groups: isize) {
        for _ in 0..groups.unsigned_abs() {
            let next = if groups > 0 {
                let Some(past) =
                    (self.cursor..self.rows.len()).find(|row| !self.in_cursor_group(*row))
                else {
                    return;
                };
                past
            } else if self.cursor == 0 {
                return;
            } else {
                self.cursor - 1
            };
            self.move_cursor(next as isize);
        }
    }

    /// The key of the group under the cursor. For a row without a group,
    /// this is the row's own key.
    pub(super) fn selected_key(&self) -> Option<&str> {
        self.rows.get(self.cursor).map(|row| row.group.as_str())
    }

    pub(super) fn update_cell(&mut self, key: &str, column: usize, cell: CellValue) {
        update_cell(&mut self.rows, key, column, cell);
    }

    pub(super) fn cursor_to_key(&mut self, key: &str) {
        if let Some(index) = self.rows.iter().position(|row| row.group == key) {
            self.cursor = self.group_start(index);
        }
    }
}

// Narrower than this, a column's text is too short to read.
pub(super) const MIN_COLUMN_WIDTH: usize = 3;

/// Shrink `widths`, with `spacing` between the columns left, to fit in
/// `available`. Columns in `order` give way first to last, each down to
/// nothing before the next. A column narrower than its entry in `minimums`
/// is hidden, which frees its spacing too.
pub(super) fn fit_widths(
    widths: &mut [usize],
    minimums: &[usize],
    available: usize,
    spacing: usize,
    order: &[usize],
) {
    for &column in order {
        let shown = widths.iter().filter(|width| **width > 0).count();
        let used = widths.iter().sum::<usize>() + spacing * shown.saturating_sub(1);
        let excess = used.saturating_sub(available);
        if excess == 0 {
            return;
        }
        let left = widths[column].saturating_sub(excess);
        widths[column] = if left < minimums[column] { 0 } else { left };
    }
}

pub(super) fn update_cell(rows: &mut [TableRow], key: &str, column: usize, cell: CellValue) {
    // The row may have been deleted or archived since the fetch started.
    if let Some(row) = rows.iter_mut().find(|row| row.key == key)
        && let Some(slot) = row.cells.get_mut(column)
    {
        *slot = cell;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bracket_spans_each_group_of_several_rows() {
        let mut table = PanelTable::new(vec!["NAME".to_string()]);
        for (key, group) in [
            ("a", "a"),
            ("b", "b"),
            ("b/x", "b"),
            ("b/y", "b"),
            ("c", "c"),
            ("c/x", "c"),
        ] {
            table.add_row(key, Vec::new()).group = group.to_string();
        }
        let pieces: Vec<_> = (0..table.row_count())
            .map(|row| table.bracket(row))
            .collect();
        use Bracket::*;
        assert_eq!(
            pieces,
            [
                None,
                Some(Top),
                Some(Middle),
                Some(Bottom),
                Some(Top),
                Some(Bottom)
            ]
        );
        assert!(table.has_multi_row_groups());

        table.rows.truncate(2);
        assert!(!table.has_multi_row_groups());
    }

    #[test]
    fn columns_give_way_in_order() {
        let order = [2, 1, 0];
        let fit = |available| {
            let mut widths = [10, 8, 6];
            fit_widths(&mut widths, &[6, 3, 3], available, 2, &order);
            widths
        };
        assert_eq!(fit(28), [10, 8, 6]);
        assert_eq!(fit(25), [10, 8, 3]);
        // Below its minimum, the column is hidden, its spacing with it.
        assert_eq!(fit(24), [10, 8, 0]);
        // What one column can't give, the next does.
        assert_eq!(fit(15), [10, 3, 0]);
        assert_eq!(fit(9), [9, 0, 0]);
        assert_eq!(fit(6), [6, 0, 0]);
        assert_eq!(fit(5), [0, 0, 0]);
    }
}
