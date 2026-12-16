//! Interactive manager for contexts and repos, lazygit-style.
//!
//! One thread owns all state: the event loop below receives key input,
//! timer ticks, and worker results over a channel and mutates the app in
//! response. Anything subprocess-heavy (creates, archives, status probes)
//! runs on worker threads that only ever report back as events.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Cell as TableCell, Clear, Paragraph, Row, Table, TableState, Wrap,
};
use tui_input::Input;
use tui_input::backend::crossterm::EventHandler;

use crate::config::Config;
use crate::contexts::{self, Checkout, Context};
use crate::dates;
use crate::errors::{CtxError, Result as CtxResult};
use crate::git::{carry_env, git_quiet, new_command};
use crate::multiplexer::Multiplexer;
use crate::{checkout, forge, repos, status};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open {
        name: String,
    },
    New {
        repos: Vec<contexts::RepoSpec>,
        name: String,
    },
}

const SPINNER_FRAMES: [char; 4] = ['|', '/', '-', '\\'];

const STATUS_POLL_SECONDS: f64 = 2.0;

// Where the contexts panel's STATUS column sits; the configured status
// columns follow it.
const STATUS_COLUMN: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Panel {
    Contexts,
    Repos,
    Archived,
}

impl Panel {
    const ALL: [Panel; 3] = [Panel::Contexts, Panel::Repos, Panel::Archived];

    fn title(self) -> &'static str {
        match self {
            Panel::Contexts => "[1] Contexts",
            Panel::Repos => "[2] Repos",
            Panel::Archived => "[3] Archived",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Panel::Contexts => "contexts",
            Panel::Repos => "repos",
            Panel::Archived => "archived",
        }
    }

    fn cycle(self, step: isize) -> Panel {
        let index = Panel::ALL
            .iter()
            .position(|p| *p == self)
            .expect("panel listed") as isize;
        let next = (index + step).rem_euclid(Panel::ALL.len() as isize);
        Panel::ALL[next as usize]
    }
}

/// One table cell: text plus the status vocabulary's style word, if any.
///
/// A cell may instead hold a moment, worded as "how long ago" at draw time
/// so it stays current between refreshes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CellValue {
    text: String,
    since: Option<SystemTime>,
    style: Option<&'static str>,
}

impl CellValue {
    fn plain(text: impl Into<String>) -> CellValue {
        CellValue {
            text: text.into(),
            ..CellValue::default()
        }
    }

    fn styled(text: impl Into<String>, style: Option<&'static str>) -> CellValue {
        CellValue {
            text: text.into(),
            style,
            ..CellValue::default()
        }
    }

    fn since(at: SystemTime) -> CellValue {
        CellValue {
            since: Some(at),
            ..CellValue::default()
        }
    }

    fn text_at(&self, now: SystemTime) -> String {
        match self.since {
            Some(at) => dates::relative_time(at, now),
            None => self.text.clone(),
        }
    }
}

#[derive(Debug, Clone)]
struct TableRow {
    key: String,
    // Rows of one group are adjacent. Values shared by the group are shown
    // on its first row only.
    group: String,
    cells: Vec<CellValue>,
    // Painted dimmed, to let rows of current interest stand out.
    dim: bool,
}

/// A panel's table: keyed rows plus a cursor, ratatui-agnostic for tests.
struct PanelTable {
    headers: Vec<String>,
    // The columns a group's rows share, shown on its first row only.
    shared: Vec<usize>,
    rows: Vec<TableRow>,
    cursor: usize,
    view: TableState,
    // Visible rows at the last render, for page-wise movement.
    page: usize,
}

impl PanelTable {
    fn new(headers: Vec<String>) -> PanelTable {
        PanelTable {
            headers,
            shared: Vec::new(),
            rows: Vec::new(),
            cursor: 0,
            view: TableState::default(),
            page: 10,
        }
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.cursor = 0;
    }

    fn add_row(&mut self, key: impl Into<String>, cells: Vec<CellValue>) -> &mut TableRow {
        let key = key.into();
        self.rows.push(TableRow {
            group: key.clone(),
            key,
            cells,
            dim: false,
        });
        self.rows.last_mut().expect("just pushed")
    }

    fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The first row of the group `row` belongs to.
    fn group_start(&self, row: usize) -> usize {
        let mut start = row;
        while start > 0 && self.rows[start - 1].group == self.rows[row].group {
            start -= 1;
        }
        start
    }

    /// Whether `row` belongs to the group under the cursor.
    fn in_cursor_group(&self, row: usize) -> bool {
        self.rows
            .get(self.cursor)
            .is_some_and(|cursor| cursor.group == self.rows[row].group)
    }

    /// Put the cursor on the group that contains `row`. A group is always
    /// selected as a whole.
    fn move_cursor(&mut self, row: isize) {
        if self.rows.is_empty() {
            self.cursor = 0;
            return;
        }
        let row = row.clamp(0, self.rows.len() as isize - 1) as usize;
        self.cursor = self.group_start(row);
    }

    /// Move the cursor by `groups` groups, stopping at either end.
    fn step(&mut self, groups: isize) {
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
    fn selected_key(&self) -> Option<&str> {
        self.rows.get(self.cursor).map(|row| row.group.as_str())
    }

    fn update_cell(&mut self, key: &str, column: usize, cell: CellValue) {
        update_cell(&mut self.rows, key, column, cell);
    }

    fn cursor_to_key(&mut self, key: &str) {
        if let Some(index) = self.rows.iter().position(|row| row.group == key) {
            self.cursor = self.group_start(index);
        }
    }
}

// A one-line summary lists at most this many repos by name.
const SUMMARY_REPOS: usize = 3;

/// A context's repos on one line. Up to `SUMMARY_REPOS` are all listed.
/// With more, the first ones are listed, followed by the count of the rest.
fn repo_summary(ctx: &Context) -> String {
    let repos: Vec<&str> = ctx.checkouts.iter().map(|c| c.repo.as_str()).collect();
    if repos.len() <= SUMMARY_REPOS {
        return repos.join(", ");
    }
    format!(
        "{} +{}",
        repos[..SUMMARY_REPOS - 1].join(", "),
        repos.len() - (SUMMARY_REPOS - 1)
    )
}

/// The key of a contexts-panel row. Status updates for a checkout use it
/// to find the row. It is the context's name for the context's first row,
/// and `<name>/<repo>` for its other rows.
fn row_key(ctx: &Context, index: usize, checkout: Option<&Checkout>) -> String {
    match checkout {
        Some(checkout) if index > 0 => format!("{}/{}", ctx.name, checkout.repo),
        _ => ctx.name.clone(),
    }
}

fn update_cell(rows: &mut [TableRow], key: &str, column: usize, cell: CellValue) {
    // The row may have been deleted or archived since the fetch started.
    if let Some(row) = rows.iter_mut().find(|row| row.key == key)
        && let Some(slot) = row.cells.get_mut(column)
    {
        *slot = cell;
    }
}

enum PromptKind {
    NewName { repos: Vec<String> },
    NewBase { repo: String, name: String },
    AddRepo,
    AddRepoName { url: String },
    // The clone of `url` (which names the user) needs a password.
    RepoPassword { url: String, name: String },
    Rename { ctx: Context },
}

enum ConfirmKind {
    DeleteLive(Context),
    DeleteArchived(Context),
    RemoveRepo(String),
    EmptyArchive,
    Prune,
    ArchiveStale(Vec<Context>),
    Overwrite {
        existing: Context,
        specs: Vec<contexts::RepoSpec>,
        name: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum ChecklistStep {
    Stay,
    Accept,
    Cancel,
    Quit,
}

/// What happens with the ticked repos when the checklist is accepted.
enum ChecklistPurpose {
    NewContext,
    AddTo(Context),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChecklistLine {
    Name,
    AtCursor,
    // A line that is not a name: the filter, or the number of names
    // scrolled out of view.
    Note,
}

/// A list of names with checkboxes, and a filter for long lists.
struct Checklist {
    title: String,
    purpose: ChecklistPurpose,
    items: Vec<(String, bool)>,
    // An index into the names that match the filter.
    cursor: usize,
    filter: String,
    filtering: bool,
}

impl Checklist {
    /// A checklist of `names`. The names in `ticked` start ticked, and the
    /// cursor starts on the first ticked name.
    fn new(
        title: String,
        purpose: ChecklistPurpose,
        names: Vec<String>,
        ticked: &[String],
    ) -> Checklist {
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
    fn visible(&self) -> Vec<usize> {
        let filter = self.filter.to_lowercase();
        (0..self.items.len())
            .filter(|index| self.items[*index].0.to_lowercase().contains(&filter))
            .collect()
    }

    fn checked(self) -> Vec<String> {
        self.items
            .into_iter()
            .filter_map(|(name, checked)| checked.then_some(name))
            .collect()
    }

    /// Change the filter. The cursor stays on its item if the item still
    /// matches.
    fn refilter(&mut self, change: impl FnOnce(&mut String)) {
        let item = self.visible().get(self.cursor).copied();
        change(&mut self.filter);
        self.cursor = item
            .and_then(|item| self.visible().iter().position(|index| *index == item))
            .unwrap_or(0);
    }

    fn step(&mut self, rows: isize) {
        let count = self.visible().len() as isize;
        if count > 0 {
            self.cursor = (self.cursor as isize + rows).rem_euclid(count) as usize;
        }
    }

    fn key(&mut self, key: KeyEvent) -> ChecklistStep {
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
    fn heading(&self) -> String {
        let ticked = self.items.iter().filter(|(_, checked)| *checked).count();
        format!("{} ({ticked})", self.title)
    }

    /// The lines to draw: the filter if one is set, then up to `window`
    /// names around the cursor, with a note above and below giving the
    /// number of names not shown.
    fn lines(&self, window: usize) -> Vec<(String, ChecklistLine)> {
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

enum Modal {
    Prompt {
        title: String,
        placeholder: &'static str,
        input: Input,
        // A pre-filled value is replaced by the first keystroke, like a
        // selected-on-focus input.
        replace_on_type: bool,
        kind: PromptKind,
    },
    Alert {
        message: String,
    },
    Help {
        panel: Panel,
    },
    Checklist(Checklist),
    Confirm {
        message: String,
        confirm_label: &'static str,
        selected: usize,
        kind: ConfirmKind,
    },
}

struct Filter {
    target: Panel,
    query: Input,
    rows: Vec<TableRow>,
    /// Keys go to the query; once submitted, the filtered panel is browsed
    /// like any other.
    editing: bool,
}

/// A worker's report back to the event loop.
#[derive(Debug, Default)]
pub struct WorkerDone {
    reload: bool,
    finish_busy: bool,
    alert: Option<String>,
    /// A repo add that failed for want of credentials, by clone URL and name.
    ask_credentials: Option<(String, String)>,
    exit: bool,
    /// The worker's last report; decrements the outstanding-worker count.
    finished: bool,
}

pub enum Event {
    Key(KeyEvent),
    Mouse(ratatui::crossterm::event::MouseEvent),
    Tick,
    Cell {
        key: String,
        column: usize,
        cell: CellValue,
    },
    ColumnDone(usize),
    Worker(WorkerDone),
    /// A newer release than this build exists, by version.
    Update(String),
    Redraw,
}

pub struct CtxTui {
    cfg: Config,
    mux: Arc<dyn Multiplexer>,
    exit_on_open: bool,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    panel: Panel,
    contexts: PanelTable,
    repos: PanelTable,
    archived: PanelTable,
    busy: HashSet<Panel>,
    spinner_frame: usize,
    fetching: HashSet<usize>,
    poll_at: Vec<Instant>,
    filter: Option<Filter>,
    modal: Option<Modal>,
    // Alerts that arrived while a prompt or confirm was open; shown once
    // the popup closes (Textual stacked screens instead).
    pending_alerts: Vec<String>,
    // Mirror refreshes started when a new-context checklist was accepted,
    // keyed by repo.
    prefetch: contexts::Refreshes,
    /// Registered repos, in the order the repos panel lists them.
    repo_order: Vec<String>,
    workers: usize,
    // The newer release the version line points at, once one is known.
    update: Option<String>,
    outcome: Option<Request>,
    quit: bool,
    // Panel rectangles from the last render, for mouse hit-testing.
    areas: HashMap<Panel, Rect>,
    button_areas: Vec<Rect>,
}

fn spawn_worker<F: FnOnce() + Send + 'static>(f: F) {
    #[cfg(test)]
    let f = crate::testutil::propagate_env(f);
    std::thread::spawn(f);
}

/// Report a removal done as soon as the checkouts are renamed away, then
/// delete them without holding the busy state. An early quit leaves the
/// rest to the startup sweep.
fn report_staged(tx: &Sender<Event>, staged: CtxResult<Vec<PathBuf>>) {
    let alert = staged.as_ref().err().map(|err| err.to_string());
    let _ = tx.send(Event::Worker(WorkerDone {
        reload: true,
        finish_busy: true,
        alert,
        finished: true,
        ..WorkerDone::default()
    }));
    for doomed in staged.unwrap_or_default() {
        spawn_worker(move || {
            let _ = contexts::finish_removal(&doomed);
        });
    }
}

impl CtxTui {
    pub fn new(cfg: Config, mux: Arc<dyn Multiplexer>, exit_on_open: bool) -> CtxTui {
        let (tx, rx) = std::sync::mpsc::channel();
        let status_names: Vec<String> = cfg.status.iter().map(|s| s.name.to_uppercase()).collect();
        let mut contexts_headers = vec![
            "NAME".to_string(),
            "REPO".to_string(),
            "BRANCH".to_string(),
            "STATUS".to_string(),
        ];
        contexts_headers.extend(status_names);
        let mut contexts = PanelTable::new(contexts_headers);
        contexts.shared = std::iter::once(0)
            .chain(
                cfg.status
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| status::context_scoped(column))
                    .map(|(index, _)| STATUS_COLUMN + 1 + index),
            )
            .collect();
        let now = Instant::now();
        let intervals = 1 + cfg.status.len();
        CtxTui {
            cfg,
            mux,
            exit_on_open,
            tx,
            rx,
            panel: Panel::Contexts,
            contexts,
            repos: PanelTable::new(vec!["NAME".to_string(), "URL".to_string()]),
            archived: PanelTable::new(vec![
                "NAME".to_string(),
                "REPO".to_string(),
                "ARCHIVED".to_string(),
            ]),
            busy: HashSet::new(),
            spinner_frame: 0,
            fetching: HashSet::new(),
            poll_at: vec![now; intervals],
            filter: None,
            modal: None,
            pending_alerts: Vec::new(),
            prefetch: contexts::Refreshes::new(),
            repo_order: Vec::new(),
            workers: 0,
            update: None,
            outcome: None,
            quit: false,
            areas: HashMap::new(),
            button_areas: Vec::new(),
        }
    }

    /// Each status column's poll cadence: its provider's refresh interval.
    ///
    /// The STATUS column and columns without an interval ride the base tick;
    /// nothing polls faster than it.
    fn poll_intervals(&self) -> Vec<Duration> {
        let mut intervals = vec![Duration::from_secs_f64(STATUS_POLL_SECONDS)];
        intervals.extend(self.cfg.status.iter().map(|col| {
            Duration::from_secs_f64(status::refresh_interval(col).max(STATUS_POLL_SECONDS))
        }));
        intervals
    }

    /// Startup work: populate the panels and sweep interrupted deletions.
    pub fn mount(&mut self) {
        self.reload();
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        self.workers += 1;
        spawn_worker(move || {
            // Finish any context deletions a previous run left half-done.
            contexts::sweep_deleting(&cfg);
            let _ = tx.send(Event::Worker(WorkerDone {
                finished: true,
                ..WorkerDone::default()
            }));
        });
        let intervals = self.poll_intervals();
        let now = Instant::now();
        self.poll_at = intervals.iter().map(|interval| now + *interval).collect();
    }

    /// Find out off the event loop whether a newer release exists; the
    /// version line marks it once known. Not a counted worker: quitting
    /// must not wait on the network.
    pub fn check_for_update(&self) {
        let tx = self.tx.clone();
        spawn_worker(move || {
            if let Some(version) = crate::update::available_update() {
                let _ = tx.send(Event::Update(version));
            }
        });
    }

    /// Repaint the panels from what is cheap to read; statuses fill in after.
    ///
    /// A status provider may take seconds per context (the GitHub built-ins
    /// shell out to `gh`), which is more than the panels can wait for and far
    /// more than the interface can stop responding for.
    fn reload(&mut self) {
        let filter = self.filter.take();
        let selected = filter
            .as_ref()
            .and_then(|filter| self.table(filter.target).selected_key())
            .map(str::to_string);
        let blanks = 1 + self.cfg.status.len();
        let now = SystemTime::now();
        self.contexts.clear();
        let mut ctxs = contexts::list_contexts(&self.cfg);
        // Pin the attached context on top: switching sessions with the
        // multiplexer's own keys leaves no mark, so recency alone may miss it.
        let current = ctxs.iter().position(|c| self.mux.is_current(c));
        if let Some(index) = current {
            let ctx = ctxs.remove(index);
            ctxs.insert(0, ctx);
        }
        for (index, ctx) in ctxs.iter().enumerate() {
            let attached = current.is_some() && index == 0;
            let name_style = attached.then_some("bold bright_green");
            let dim = !attached && contexts::is_stale(ctx, now);
            for (row, checkout) in ctx.rows().into_iter().enumerate() {
                let mut cells = vec![
                    CellValue::styled(&ctx.name, name_style),
                    CellValue::plain(checkout.map(|c| c.repo.as_str()).unwrap_or_default()),
                    CellValue::plain(
                        checkout
                            .map(|c| checkout::current_branch(&c.path))
                            .unwrap_or_default(),
                    ),
                ];
                cells.extend(std::iter::repeat_with(CellValue::default).take(blanks));
                let added = self.contexts.add_row(row_key(ctx, row, checkout), cells);
                added.group = ctx.name.clone();
                added.dim = dim;
            }
        }
        // Land the cursor on the most recent other context: the common reason
        // to open the TUI is switching away, not reopening the same session.
        if current.is_some() && ctxs.len() > 1 {
            self.contexts.move_cursor(ctxs[0].rows().len() as isize);
        }
        self.repos.clear();
        let defaults = repos::default_repos(&self.cfg);
        let archived = contexts::list_archived(&self.cfg);
        // Repos by their most recently touched context, archived ones too.
        let mut latest: HashMap<&str, SystemTime> = HashMap::new();
        for ctx in ctxs.iter().chain(&archived) {
            let Some(at) = contexts::last_touched(ctx) else {
                continue;
            };
            for checkout in &ctx.checkouts {
                let entry = latest.entry(checkout.repo.as_str()).or_insert(at);
                *entry = (*entry).max(at);
            }
        }
        let mut names = repos::repo_names(&self.cfg);
        names.sort_by_key(|name| {
            (
                !defaults.contains(name),
                std::cmp::Reverse(latest.get(name.as_str()).copied()),
                name.clone(),
            )
        });
        self.repo_order = names.clone();
        for name in names {
            let label = if defaults.contains(&name) {
                format!("{name} *")
            } else {
                name.clone()
            };
            let url = repos::repo_url(&self.cfg, &name).unwrap_or_default();
            self.repos.add_row(
                &name,
                vec![
                    CellValue::plain(label),
                    CellValue::plain(repos::display_url(&url)),
                ],
            );
        }
        self.archived.clear();
        for ctx in archived {
            self.archived.add_row(
                &ctx.name,
                vec![
                    CellValue::plain(&ctx.name),
                    CellValue::plain(repo_summary(&ctx)),
                    // Blank for archives predating the stamp.
                    contexts::archived_at(&ctx)
                        .map(CellValue::since)
                        .unwrap_or_default(),
                ],
            );
        }
        if let Some(filter) = filter {
            self.refilter(filter, selected);
        }
        self.refresh_statuses();
    }

    /// Re-apply a filter over its panel's fresh rows.
    fn refilter(&mut self, mut filter: Filter, selected: Option<String>) {
        let target = filter.target;
        filter.rows = self.table(target).rows.clone();
        let editing = filter.editing;
        self.filter = Some(filter);
        self.apply_filter();
        if !editing && self.table(target).row_count() == 0 {
            self.dismiss_filter();
        } else if let Some(key) = selected {
            self.table_mut(target).cursor_to_key(&key);
        }
    }

    fn refresh_statuses(&mut self) {
        for index in 0..=self.cfg.status.len() {
            self.refresh_column(index);
        }
    }

    /// Fetch one column's cells concurrently, painting each as it lands.
    fn refresh_column(&mut self, index: usize) {
        if self.fetching.contains(&index) {
            return;
        }
        self.fetching.insert(index);
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        spawn_worker(move || {
            // ColumnDone must go out even if a fetch thread panics (the
            // scope re-panics on join), or the column stays marked
            // in-flight and never refreshes again.
            struct Done {
                tx: Sender<Event>,
                index: usize,
            }
            impl Drop for Done {
                fn drop(&mut self) {
                    let _ = self.tx.send(Event::ColumnDone(self.index));
                }
            }
            let _done = Done {
                tx: tx.clone(),
                index,
            };
            let ctxs = contexts::list_contexts(&cfg);
            std::thread::scope(|scope| {
                // A context-scoped column is fetched once per context.
                // A checkout-scoped column is fetched once per row.
                let shared = index > 0 && status::context_scoped(&cfg.status[index - 1]);
                for ctx in &ctxs {
                    let rows: Vec<(String, Option<&Checkout>)> = ctx
                        .rows()
                        .into_iter()
                        .enumerate()
                        .map(|(row, checkout)| (row_key(ctx, row, checkout), checkout))
                        .collect();
                    let fetches: Vec<(Vec<String>, Option<&Checkout>)> = if shared {
                        vec![(rows.into_iter().map(|(key, _)| key).collect(), None)]
                    } else {
                        rows.into_iter()
                            .map(|(key, checkout)| (vec![key], checkout))
                            .collect()
                    };
                    for (keys, checkout) in fetches {
                        let tx = tx.clone();
                        let cfg = &cfg;
                        scope.spawn(carry_env(move || {
                            let cell = fetch_cell(cfg, ctx, checkout, index);
                            for key in keys {
                                let _ = tx.send(Event::Cell {
                                    key,
                                    column: index,
                                    cell: cell.clone(),
                                });
                            }
                        }));
                    }
                }
            });
        });
    }

    /// Keep one status column live without a full (cursor-resetting) reload.
    fn poll_column(&mut self, index: usize) {
        if self.busy.is_empty() {
            self.refresh_column(index);
        }
    }

    fn start_busy(&mut self, panel: Panel) {
        self.busy.insert(panel);
    }

    fn finish_busy(&mut self) {
        self.busy.clear();
    }

    fn table(&self, panel: Panel) -> &PanelTable {
        match panel {
            Panel::Contexts => &self.contexts,
            Panel::Repos => &self.repos,
            Panel::Archived => &self.archived,
        }
    }

    fn table_mut(&mut self, panel: Panel) -> &mut PanelTable {
        match panel {
            Panel::Contexts => &mut self.contexts,
            Panel::Repos => &mut self.repos,
            Panel::Archived => &mut self.archived,
        }
    }

    /// Centrally disable mutating actions while a worker runs or a popup is open.
    fn allow_mutation(&self) -> bool {
        self.busy.is_empty() && self.modal.is_none()
    }

    /// Resolve the cursor's context from disk; reloads and yields None if stale.
    fn selected_context(&mut self) -> Option<Context> {
        let key = self.contexts.selected_key()?.to_string();
        match contexts::find_context(&self.cfg, &key) {
            Ok(ctx) => Some(ctx),
            Err(_) => {
                // The row went stale, e.g. the context was deleted externally.
                self.reload();
                None
            }
        }
    }

    /// Resolve the archived panel's cursor from disk; reloads and yields None if stale.
    fn selected_archived(&mut self) -> Option<Context> {
        let key = self.archived.selected_key()?.to_string();
        match contexts::find_archived(&self.cfg, &key) {
            Ok(ctx) => Some(ctx),
            Err(_) => {
                self.reload();
                None
            }
        }
    }

    fn alert(&mut self, message: impl Into<String>) {
        if self.modal.is_some() {
            self.pending_alerts.push(message.into());
            return;
        }
        self.modal = Some(Modal::Alert {
            message: message.into(),
        });
    }

    /// Show the next queued alert once the current popup is gone.
    fn show_pending_alert(&mut self) {
        if self.modal.is_none() && !self.pending_alerts.is_empty() {
            let message = self.pending_alerts.remove(0);
            self.modal = Some(Modal::Alert { message });
        }
    }

    // ------------------------------------------------------------------
    // Event handling

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Tick => self.handle_tick(),
            Event::Cell { key, column, cell } => {
                // The unfiltered rows come back on dismiss, so they need it too.
                if let Some(filter) = &mut self.filter
                    && filter.target == Panel::Contexts
                {
                    update_cell(&mut filter.rows, &key, STATUS_COLUMN + column, cell.clone());
                }
                self.contexts
                    .update_cell(&key, STATUS_COLUMN + column, cell);
            }
            Event::ColumnDone(index) => {
                self.fetching.remove(&index);
            }
            Event::Worker(done) => self.handle_worker(done),
            Event::Update(version) => self.update = Some(version),
            Event::Redraw => {}
        }
    }

    fn handle_worker(&mut self, done: WorkerDone) {
        if done.finished {
            self.workers = self.workers.saturating_sub(1);
        }
        if done.reload {
            self.reload();
        }
        if done.finish_busy {
            self.finish_busy();
        }
        if let Some(message) = done.alert {
            self.alert(message);
        }
        if let Some((url, name)) = done.ask_credentials {
            self.password_prompt(url, name);
        }
        if done.exit {
            self.quit = true;
        }
    }

    fn handle_tick(&mut self) {
        if !self.busy.is_empty() {
            self.spinner_frame += 1;
        }
        // Background polling only runs with status columns configured,
        // like the original; a bare listing refreshes on demand.
        if self.cfg.status.is_empty() {
            return;
        }
        let intervals = self.poll_intervals();
        let now = Instant::now();
        for (index, interval) in intervals.iter().enumerate() {
            if now >= self.poll_at[index] {
                self.poll_at[index] = now + *interval;
                self.poll_column(index);
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if self.modal.is_some() {
            self.handle_modal_key(key);
            return;
        }
        if self.filter_editing() {
            self.handle_filter_key(key);
            return;
        }
        if self.filter.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.dismiss_filter();
                    return;
                }
                KeyCode::Char('/') => {
                    if let Some(filter) = &mut self.filter {
                        filter.editing = true;
                    }
                    return;
                }
                _ => {}
            }
        }
        self.handle_browse_key(key);
        self.drop_filter_off_target();
    }

    fn handle_browse_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('1') => self.panel = Panel::Contexts,
            KeyCode::Char('2') => self.panel = Panel::Repos,
            KeyCode::Char('3') => self.panel = Panel::Archived,
            KeyCode::Char('h') | KeyCode::Left | KeyCode::BackTab => {
                self.panel = self.panel.cycle(-1)
            }
            KeyCode::Tab => self.panel = self.panel.cycle(1),
            KeyCode::Char('l') | KeyCode::Right => self.panel = self.panel.cycle(1),
            KeyCode::Char('j') | KeyCode::Down => {
                self.table_mut(self.panel).step(1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.table_mut(self.panel).step(-1);
            }
            KeyCode::Char('g') | KeyCode::Home => self.table_mut(self.panel).move_cursor(0),
            KeyCode::Char('G') | KeyCode::End => {
                let table = self.table_mut(self.panel);
                table.move_cursor(table.row_count() as isize - 1);
            }
            KeyCode::PageDown => {
                let table = self.table_mut(self.panel);
                table.move_cursor(table.cursor as isize + table.page.max(1) as isize);
            }
            KeyCode::PageUp => {
                let table = self.table_mut(self.panel);
                table.move_cursor(table.cursor as isize - table.page.max(1) as isize);
            }
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('R') => self.reload(),
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help { panel: self.panel });
            }
            KeyCode::Char('/') => self.action_filter(),
            KeyCode::Char('n') if self.allow_mutation() => self.action_new(),
            KeyCode::Char('N') if self.allow_mutation() => self.action_new_from_base(),
            KeyCode::Enter => self.action_select(),
            _ => self.handle_panel_key(key),
        }
    }

    /// Enter on a panel row: the panel's primary action, mutation-gated.
    fn action_select(&mut self) {
        if !self.allow_mutation() {
            return;
        }
        match self.panel {
            Panel::Contexts => self.action_open(),
            Panel::Repos => self.action_new(),
            Panel::Archived => self.open_archived(),
        }
    }

    fn handle_panel_key(&mut self, key: KeyEvent) {
        let gated = self.allow_mutation();
        match (self.panel, key.code) {
            (Panel::Contexts, KeyCode::Char(' ')) if gated => self.action_open(),
            (Panel::Archived, KeyCode::Char(' ')) if gated => self.open_archived(),
            (Panel::Contexts, KeyCode::Char('o')) => self.action_open_pr(),
            (Panel::Contexts, KeyCode::Char('a')) if gated => self.action_add_repos(),
            (Panel::Contexts, KeyCode::Char('d')) if gated => self.action_archive(),
            (Panel::Contexts, KeyCode::Char('D')) if gated => self.action_delete(),
            (Panel::Contexts, KeyCode::Char('p')) if gated => self.action_archive_stale(),
            (Panel::Contexts | Panel::Archived, KeyCode::Char('r')) if gated => {
                self.action_rename()
            }
            (Panel::Repos, KeyCode::Char('a')) if gated => self.action_add_repo(),
            (Panel::Repos, KeyCode::Char('*')) if gated => self.action_set_default_repo(),
            (Panel::Repos, KeyCode::Char('d')) if gated => self.action_delete(),
            (Panel::Archived, KeyCode::Char('u')) if gated => self.action_unarchive(),
            (Panel::Archived, KeyCode::Char('d') | KeyCode::Char('D')) if gated => {
                self.action_delete()
            }
            (Panel::Archived, KeyCode::Char('e')) if gated => self.action_empty_archive(),
            (Panel::Archived, KeyCode::Char('p')) if gated => self.action_prune(),
            _ => {}
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        match modal {
            // q and R stay live under popups, like the app-level bindings
            // that kept firing beneath Textual's modal screens.
            Modal::Alert { message } => match key.code {
                KeyCode::Esc | KeyCode::Enter => {}
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Char('R') => {
                    self.reload();
                    self.modal = Some(Modal::Alert { message });
                }
                _ => self.modal = Some(Modal::Alert { message }),
            },
            Modal::Help { panel } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') => {}
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Char('R') => {
                    self.reload();
                    self.modal = Some(Modal::Help { panel });
                }
                _ => self.modal = Some(Modal::Help { panel }),
            },
            Modal::Checklist(mut list) => match list.key(key) {
                ChecklistStep::Stay => self.modal = Some(Modal::Checklist(list)),
                ChecklistStep::Accept => {
                    match std::mem::replace(&mut list.purpose, ChecklistPurpose::NewContext) {
                        ChecklistPurpose::NewContext => self.new_with(list.checked()),
                        ChecklistPurpose::AddTo(ctx) => self.add_repos(ctx, list.checked()),
                    }
                }
                ChecklistStep::Cancel => {}
                ChecklistStep::Quit => self.quit = true,
            },
            Modal::Prompt {
                title,
                placeholder,
                mut input,
                mut replace_on_type,
                kind,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let value = input.value().trim().to_string();
                    if value.is_empty() {
                        self.modal = Some(Modal::Prompt {
                            title,
                            placeholder,
                            input,
                            replace_on_type,
                            kind,
                        });
                    } else {
                        self.submit_prompt(kind, value);
                    }
                }
                code => {
                    // The pre-fill acts selected: plain typing replaces it,
                    // backspace/delete removes it whole, anything else (a
                    // chord, a cursor move) just deselects.
                    let mut consumed = false;
                    if replace_on_type {
                        replace_on_type = false;
                        let plain = !key.modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                        );
                        match code {
                            KeyCode::Char(_) if plain => input = Input::default(),
                            KeyCode::Backspace | KeyCode::Delete => {
                                input = Input::default();
                                consumed = true;
                            }
                            _ => {}
                        }
                    }
                    if !consumed {
                        input.handle_event(&ratatui::crossterm::event::Event::Key(key));
                    }
                    self.modal = Some(Modal::Prompt {
                        title,
                        placeholder,
                        input,
                        replace_on_type,
                        kind,
                    });
                }
            },
            Modal::Confirm {
                message,
                confirm_label,
                mut selected,
                kind,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Char('R') => {
                    self.reload();
                    self.modal = Some(Modal::Confirm {
                        message,
                        confirm_label,
                        selected,
                        kind,
                    });
                }
                KeyCode::Enter => {
                    if selected == 0 {
                        self.confirm(kind);
                    }
                }
                KeyCode::Char('j' | 'l') | KeyCode::Down | KeyCode::Right | KeyCode::Tab => {
                    selected = (selected + 1) % 2;
                    self.modal = Some(Modal::Confirm {
                        message,
                        confirm_label,
                        selected,
                        kind,
                    });
                }
                KeyCode::Char('k' | 'h') | KeyCode::Up | KeyCode::Left | KeyCode::BackTab => {
                    selected = (selected + 1) % 2;
                    self.modal = Some(Modal::Confirm {
                        message,
                        confirm_label,
                        selected,
                        kind,
                    });
                }
                _ => {
                    self.modal = Some(Modal::Confirm {
                        message,
                        confirm_label,
                        selected,
                        kind,
                    });
                }
            },
        }
        self.show_pending_alert();
    }

    fn handle_filter_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.dismiss_filter(),
            KeyCode::Down => self.filter_cursor(1),
            KeyCode::Up => self.filter_cursor(-1),
            KeyCode::Enter => self.submit_filter(),
            _ => {
                if let Some(filter) = &mut self.filter {
                    filter
                        .query
                        .handle_event(&ratatui::crossterm::event::Event::Key(key));
                    self.apply_filter();
                }
            }
        }
    }

    fn handle_mouse(&mut self, mouse: ratatui::crossterm::event::MouseEvent) {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.modal.is_some() {
                    self.click_modal(mouse.column, mouse.row);
                    return;
                }
                let mut submit = false;
                for panel in Panel::ALL {
                    if let Some(area) = self.areas.get(&panel)
                        && area.contains((mouse.column, mouse.row).into())
                    {
                        if self.filter_editing() && self.panel == panel {
                            submit = true;
                        }
                        self.panel = panel;
                        // Rows start below the border and header; clicks on
                        // blank space past the last row only focus the panel.
                        let first_row = area.y + 2;
                        if mouse.row >= first_row {
                            let index =
                                (mouse.row - first_row) as usize + self.table(panel).view.offset();
                            if index < self.table(panel).row_count() {
                                self.table_mut(panel).move_cursor(index as isize);
                            }
                        }
                    }
                }
                self.drop_filter_off_target();
                if submit {
                    self.submit_filter();
                }
            }
            MouseEventKind::ScrollDown if self.modal.is_none() && !self.filter_editing() => {
                self.table_mut(self.panel).step(1);
            }
            MouseEventKind::ScrollUp if self.modal.is_none() && !self.filter_editing() => {
                self.table_mut(self.panel).step(-1);
            }
            _ => {}
        }
    }

    fn click_modal(&mut self, column: u16, row: u16) {
        let hit = self
            .button_areas
            .iter()
            .position(|area| area.contains((column, row).into()));
        if let Some(Modal::Confirm { .. }) = &self.modal
            && let Some(index) = hit
        {
            let Some(Modal::Confirm { kind, .. }) = self.modal.take() else {
                return;
            };
            if index == 0 {
                self.confirm(kind);
            }
            self.show_pending_alert();
        }
    }

    // ------------------------------------------------------------------
    // Actions

    fn action_open(&mut self) {
        let Some(ctx) = self.selected_context() else {
            return;
        };
        if !self.mux.can_open_in_place() {
            self.outcome = Some(Request::Open { name: ctx.name });
            self.quit = true;
            return;
        }
        if let Err(err) = self.mux.open(&ctx, None) {
            self.alert(err.to_string());
            return;
        }
        if self.exit_on_open {
            self.quit = true;
        }
    }

    /// The repos a new context most likely wants: the hovered repo on the
    /// repos panel, else the defaults.
    ///
    /// With no defaults set, fall back to the hovered row's repo.
    fn repos_for_new(&mut self) -> Vec<String> {
        let hovered_repo = |app: &Self| app.repos.selected_key().map(str::to_string);
        if self.panel == Panel::Repos {
            return hovered_repo(self).into_iter().collect();
        }
        let defaults = repos::default_repos(&self.cfg);
        if !defaults.is_empty() {
            return defaults;
        }
        let hovered = match self.panel {
            Panel::Contexts => self.selected_context(),
            _ => self.selected_archived(),
        };
        if let Some(checkout) = hovered.and_then(|ctx| ctx.checkouts.into_iter().next()) {
            return vec![checkout.repo];
        }
        hovered_repo(self).into_iter().collect()
    }

    fn name_prompt(&mut self, repos: Vec<String>) {
        let value = contexts::random_name(&self.cfg).unwrap_or_default();
        let title = if repos.is_empty() {
            "New context".to_string()
        } else {
            format!("New context for {}", repos.join(", "))
        };
        self.modal = Some(Modal::Prompt {
            title,
            placeholder: "name",
            input: Input::new(value),
            replace_on_type: true,
            kind: PromptKind::NewName { repos },
        });
    }

    fn action_new(&mut self) {
        let likely = self.repos_for_new();
        let names = self.repo_order.clone();
        if names.is_empty() {
            // No repos are registered, so the context is created without repos.
            return self.name_prompt(Vec::new());
        }
        self.modal = Some(Modal::Checklist(Checklist::new(
            "Repos for the new context".to_string(),
            ChecklistPurpose::NewContext,
            names,
            &likely,
        )));
    }

    fn action_add_repos(&mut self) {
        let Some(ctx) = self.selected_context() else {
            return;
        };
        let names: Vec<String> = self
            .repo_order
            .iter()
            .filter(|name| ctx.checkouts.iter().all(|checkout| checkout.repo != **name))
            .cloned()
            .collect();
        if names.is_empty() {
            self.alert(format!("{} already has every registered repo", ctx.name));
            return;
        }
        self.modal = Some(Modal::Checklist(Checklist::new(
            format!("Repos to add to {}", ctx.name),
            ChecklistPurpose::AddTo(ctx),
            names,
            &[],
        )));
    }

    /// Check out `repos` in `ctx` in the background. Its session keeps
    /// running.
    fn add_repos(&mut self, ctx: Context, repos: Vec<String>) {
        if repos.is_empty() {
            return;
        }
        let specs: Vec<contexts::RepoSpec> = repos
            .into_iter()
            .map(|repo| contexts::RepoSpec { repo, base: None })
            .collect();
        self.start_busy(Panel::Contexts);
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        self.workers += 1;
        spawn_worker(move || {
            let added = contexts::add_checkouts(&cfg, &ctx, &specs, &contexts::Refreshes::new());
            let _ = tx.send(Event::Worker(WorkerDone {
                reload: true,
                finish_busy: true,
                alert: added.err().map(|err| err.to_string()),
                finished: true,
                ..WorkerDone::default()
            }));
        });
    }

    /// The new-context checklist was accepted with `repos` ticked.
    fn new_with(&mut self, repos: Vec<String>) {
        // Only a create that runs in this process can use the refreshes.
        // A create that exits to the CLI fetches on its own.
        if self.mux.can_open_in_place() {
            for repo in &repos {
                self.prefetch(repo);
            }
        }
        self.name_prompt(repos);
    }

    /// Refresh the mirror while the name is typed, so the fetch overlaps the
    /// typing instead of following it. A refresh still running is reused:
    /// two fetches into one mirror would trip over each other's ref locks.
    fn prefetch(&mut self, repo: &str) {
        if self
            .prefetch
            .get(repo)
            .is_some_and(|refresh| refresh.is_pending())
        {
            return;
        }
        let refresh = repos::Refresh::default();
        self.prefetch.insert(repo.to_string(), refresh.clone());
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let repo = repo.to_string();
        self.workers += 1;
        spawn_worker(move || {
            refresh.finish(repos::update_repo(&cfg, &repo));
            let _ = tx.send(Event::Worker(WorkerDone {
                finished: true,
                ..WorkerDone::default()
            }));
        });
    }

    fn action_new_from_base(&mut self) {
        // The base prompt follows once the name is submitted.
        // A base is one repo's: of several likely ones, the first.
        let Some(repo) = self.repos_for_new().into_iter().next() else {
            return self.alert("no repos registered; press a to add one");
        };
        self.name_prompt(vec![repo.clone()]);
        if let Some(Modal::Prompt { kind, .. }) = &mut self.modal {
            *kind = PromptKind::NewBase {
                repo,
                name: String::new(),
            };
        }
    }

    fn submit_prompt(&mut self, kind: PromptKind, value: String) {
        match kind {
            PromptKind::NewName { repos } => {
                let specs = repos
                    .into_iter()
                    .map(|repo| contexts::RepoSpec { repo, base: None })
                    .collect();
                self.create(specs, value)
            }
            PromptKind::NewBase { repo, name } if name.is_empty() => {
                // The first prompt of the from-base flow gathered the name;
                // now ask for the base branch.
                self.modal = Some(Modal::Prompt {
                    title: format!("Base branch for {value}"),
                    placeholder: "branch",
                    input: Input::default(),
                    replace_on_type: false,
                    kind: PromptKind::NewBase { repo, name: value },
                });
            }
            PromptKind::NewBase { repo, name } => {
                let spec = contexts::RepoSpec {
                    repo,
                    base: Some(value),
                };
                self.create(vec![spec], name)
            }
            PromptKind::Rename { ctx } => {
                // Accepting the old name unchanged is a cancel.
                if value == ctx.name {
                    return;
                }
                let panel = if contexts::is_archived(&self.cfg, &ctx) {
                    Panel::Archived
                } else {
                    Panel::Contexts
                };
                self.start_busy(panel);
                self.teardown_worker(ctx, Teardown::Rename(value));
            }
            PromptKind::AddRepo => {
                // The derived name acts selected, like a generated context name.
                self.modal = Some(Modal::Prompt {
                    title: "Repo name".to_string(),
                    placeholder: "name",
                    input: Input::new(repos::name_from_url(&value)),
                    replace_on_type: true,
                    kind: PromptKind::AddRepoName { url: value },
                });
            }
            PromptKind::AddRepoName { url } => self.add_repo_worker(url, value),
            PromptKind::RepoPassword { url, name } => {
                let username = repos::url_username(&url).unwrap_or_default();
                self.add_repo_worker(repos::with_credentials(&url, username, &value), name);
            }
        }
    }

    fn add_repo_worker(&mut self, url: String, name: String) {
        self.start_busy(Panel::Repos);
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        self.workers += 1;
        spawn_worker(move || {
            let (alert, ask_credentials) = match repos::add_repo(&cfg, &url, Some(&name)) {
                Ok(_) => (None, None),
                // Only a password is asked for; a URL without a user shows git's error.
                Err(err)
                    if repos::needs_credentials(&err) && repos::url_username(&url).is_some() =>
                {
                    (None, Some((url, name)))
                }
                Err(err) => (Some(err.to_string()), None),
            };
            let _ = tx.send(Event::Worker(WorkerDone {
                reload: true,
                finish_busy: true,
                alert,
                ask_credentials,
                finished: true,
                ..WorkerDone::default()
            }));
        });
    }

    fn password_prompt(&mut self, url: String, name: String) {
        self.modal = Some(Modal::Prompt {
            title: format!("Password for {}", repos::display_url(&url)),
            placeholder: "",
            input: Input::default(),
            replace_on_type: false,
            kind: PromptKind::RepoPassword { url, name },
        });
    }

    /// Ask before a new context takes a name that is still in use.
    fn create(&mut self, specs: Vec<contexts::RepoSpec>, name: String) {
        let Ok(existing) = contexts::find_any(&self.cfg, &name) else {
            self.create_over(None, specs, name);
            return;
        };
        let archived = contexts::is_archived(&self.cfg, &existing);
        self.modal = Some(Modal::Confirm {
            message: format!(
                "'{name}' is already used{}. Overwrite it?",
                if archived {
                    " by an archived context"
                } else {
                    ""
                }
            ),
            confirm_label: "Overwrite",
            selected: 0,
            kind: ConfirmKind::Overwrite {
                existing,
                specs,
                name,
            },
        });
    }

    /// Create in the background if we can stay running, else exit to the CLI.
    /// `replace` is deleted first so the new context can take its name.
    fn create_over(
        &mut self,
        replace: Option<Context>,
        specs: Vec<contexts::RepoSpec>,
        name: String,
    ) {
        if !self.mux.can_open_in_place() {
            if let Some(existing) = replace
                && let Err(err) =
                    teardown(&self.cfg, self.mux.as_ref(), &existing, Teardown::Delete)
            {
                self.alert(err.to_string());
                return;
            }
            self.outcome = Some(Request::New { repos: specs, name });
            self.quit = true;
            return;
        }
        let refreshes = self.prefetch.clone();
        self.start_busy(Panel::Contexts);
        let cfg = self.cfg.clone();
        let mux = self.mux.clone();
        let tx = self.tx.clone();
        let exit_on_open = self.exit_on_open;
        self.workers += 1;
        spawn_worker(move || {
            if let Some(existing) = replace
                && let Err(err) = teardown(&cfg, mux.as_ref(), &existing, Teardown::Delete)
            {
                let _ = tx.send(Event::Worker(WorkerDone {
                    reload: true,
                    finish_busy: true,
                    alert: Some(err.to_string()),
                    finished: true,
                    ..WorkerDone::default()
                }));
                return;
            }
            let ctx = match contexts::create(&cfg, &specs, &name, &refreshes) {
                Err(err) => {
                    let _ = tx.send(Event::Worker(WorkerDone {
                        finish_busy: true,
                        alert: Some(err.to_string()),
                        finished: true,
                        ..WorkerDone::default()
                    }));
                    return;
                }
                Ok(ctx) => ctx,
            };
            let _ = tx.send(Event::Worker(WorkerDone {
                reload: true,
                finish_busy: true,
                ..WorkerDone::default()
            }));
            let opened = mux.open(&ctx, Some(&HashMap::new()));
            let _ = tx.send(Event::Worker(WorkerDone {
                alert: opened.as_ref().err().map(|err| err.to_string()),
                exit: opened.is_ok() && exit_on_open,
                finished: true,
                ..WorkerDone::default()
            }));
        });
    }

    /// Toggle the selected repo as a default for new contexts.
    fn action_set_default_repo(&mut self) {
        let Some(name) = self.repos.selected_key().map(str::to_string) else {
            return;
        };
        let mut defaults = repos::default_repos(&self.cfg);
        if defaults.contains(&name) {
            defaults.retain(|default| *default != name);
        } else {
            defaults.push(name);
        }
        if let Err(err) = repos::set_default_repos(&self.cfg, &defaults) {
            self.alert(err.to_string());
            return;
        }
        self.reload();
    }

    fn action_add_repo(&mut self) {
        self.modal = Some(Modal::Prompt {
            title: "Add repo".to_string(),
            placeholder: "clone URL",
            input: Input::default(),
            replace_on_type: false,
            kind: PromptKind::AddRepo,
        });
    }

    fn action_unarchive(&mut self) {
        let Some(ctx) = self.selected_archived() else {
            return;
        };
        self.start_busy(Panel::Archived);
        self.unarchive_worker(ctx, false);
    }

    /// Enter / space on an archived context: unarchive it and open its session.
    fn open_archived(&mut self) {
        let Some(ctx) = self.selected_archived() else {
            return;
        };
        if !self.mux.can_open_in_place() {
            if let Err(err) = contexts::unarchive_context(&self.cfg, &ctx) {
                self.alert(err.to_string());
                return;
            }
            self.outcome = Some(Request::Open { name: ctx.name });
            self.quit = true;
            return;
        }
        self.start_busy(Panel::Archived);
        self.unarchive_worker(ctx, true);
    }

    fn unarchive_worker(&mut self, ctx: Context, open_after: bool) {
        let cfg = self.cfg.clone();
        let mux = self.mux.clone();
        let tx = self.tx.clone();
        let exit_on_open = self.exit_on_open;
        self.workers += 1;
        spawn_worker(move || {
            let restored = match contexts::unarchive_context(&cfg, &ctx) {
                Err(err) => {
                    let _ = tx.send(Event::Worker(WorkerDone {
                        finish_busy: true,
                        alert: Some(err.to_string()),
                        finished: true,
                        ..WorkerDone::default()
                    }));
                    return;
                }
                Ok(restored) => restored,
            };
            let _ = tx.send(Event::Worker(WorkerDone {
                reload: true,
                finish_busy: true,
                ..WorkerDone::default()
            }));
            if !open_after {
                let _ = tx.send(Event::Worker(WorkerDone {
                    finished: true,
                    ..WorkerDone::default()
                }));
                return;
            }
            let opened = mux.open(&restored, None);
            let _ = tx.send(Event::Worker(WorkerDone {
                alert: opened.as_ref().err().map(|err| err.to_string()),
                exit: opened.is_ok() && exit_on_open,
                finished: true,
                ..WorkerDone::default()
            }));
        });
    }

    fn action_empty_archive(&mut self) {
        let archived = contexts::list_archived(&self.cfg);
        if archived.is_empty() {
            return;
        }
        self.modal = Some(Modal::Confirm {
            message: format!(
                "Permanently delete all {} archived context(s)?",
                archived.len()
            ),
            confirm_label: "Empty",
            selected: 0,
            kind: ConfirmKind::EmptyArchive,
        });
    }

    fn action_prune(&mut self) {
        let count = contexts::prunable(&self.cfg, SystemTime::now()).len();
        if count == 0 {
            return;
        }
        self.modal = Some(Modal::Confirm {
            message: format!(
                "Permanently delete {count} archived context(s) older than {} day(s)?",
                self.cfg.prune_after_days
            ),
            confirm_label: "Prune",
            selected: 0,
            kind: ConfirmKind::Prune,
        });
    }

    /// Archive the rows painted dim, after confirming. Taken from the table
    /// as displayed, so the sweep matches what the user sees.
    fn action_archive_stale(&mut self) {
        let keys: Vec<String> = self
            .contexts
            .rows
            .iter()
            .filter(|row| row.dim)
            .map(|row| row.key.clone())
            .collect();
        let stale: Vec<Context> = keys
            .iter()
            .filter_map(|key| contexts::find_context(&self.cfg, key).ok())
            .collect();
        if stale.is_empty() {
            return;
        }
        self.modal = Some(Modal::Confirm {
            message: format!("Archive {} stale context(s)?", stale.len()),
            confirm_label: "Archive",
            selected: 0,
            kind: ConfirmKind::ArchiveStale(stale),
        });
    }

    fn action_delete(&mut self) {
        match self.panel {
            Panel::Repos => self.delete_repo_prompt(),
            Panel::Archived => {
                if let Some(ctx) = self.selected_archived() {
                    self.confirm_delete(ctx, false);
                }
            }
            Panel::Contexts => {
                if let Some(ctx) = self.selected_context() {
                    self.confirm_delete(ctx, true);
                }
            }
        }
    }

    fn confirm_delete(&mut self, ctx: Context, live: bool) {
        let mut problems = Vec::new();
        for checkout in &ctx.checkouts {
            if checkout::is_dirty(&checkout.path).unwrap_or(false) {
                problems.push(format!("uncommitted changes in {}", checkout.repo));
            }
            if !checkout::unpushed_commits(&checkout.path)
                .unwrap_or_default()
                .is_empty()
            {
                problems.push(format!("unpushed commits in {}", checkout.repo));
            }
        }
        let (message, label) = if problems.is_empty() {
            (format!("Permanently delete {}?", ctx.name), "Delete")
        } else {
            (
                format!(
                    "{} has {}. Permanently delete anyway?",
                    ctx.name,
                    problems.join(" and ")
                ),
                "Force delete",
            )
        };
        self.modal = Some(Modal::Confirm {
            message,
            confirm_label: label,
            selected: 0,
            kind: if live {
                ConfirmKind::DeleteLive(ctx)
            } else {
                ConfirmKind::DeleteArchived(ctx)
            },
        });
    }

    fn delete_repo_prompt(&mut self) {
        let Some(name) = self.repos.selected_key().map(str::to_string) else {
            return;
        };
        self.modal = Some(Modal::Confirm {
            message: format!("Remove repo '{name}'? Its contexts are left alone."),
            confirm_label: "Remove",
            selected: 0,
            kind: ConfirmKind::RemoveRepo(name),
        });
    }

    fn confirm(&mut self, kind: ConfirmKind) {
        match kind {
            ConfirmKind::DeleteLive(ctx) => {
                self.start_busy(Panel::Contexts);
                self.teardown_worker(ctx, Teardown::Delete);
            }
            ConfirmKind::DeleteArchived(ctx) => {
                self.start_busy(Panel::Archived);
                let tx = self.tx.clone();
                self.workers += 1;
                spawn_worker(move || {
                    let staged = contexts::stage_removal(&ctx).map(|doomed| vec![doomed]);
                    report_staged(&tx, staged);
                });
            }
            ConfirmKind::RemoveRepo(name) => {
                self.start_busy(Panel::Repos);
                let cfg = self.cfg.clone();
                let tx = self.tx.clone();
                self.workers += 1;
                spawn_worker(move || {
                    let alert = repos::remove_repo(&cfg, &name)
                        .err()
                        .map(|err| err.to_string());
                    let _ = tx.send(Event::Worker(WorkerDone {
                        reload: true,
                        finish_busy: true,
                        alert,
                        finished: true,
                        ..WorkerDone::default()
                    }));
                });
            }
            ConfirmKind::Overwrite {
                existing,
                specs,
                name,
            } => self.create_over(Some(existing), specs, name),
            ConfirmKind::EmptyArchive => {
                self.start_busy(Panel::Archived);
                let cfg = self.cfg.clone();
                let tx = self.tx.clone();
                self.workers += 1;
                spawn_worker(move || report_staged(&tx, contexts::stage_empty_archive(&cfg)));
            }
            ConfirmKind::Prune => {
                self.start_busy(Panel::Archived);
                let cfg = self.cfg.clone();
                let tx = self.tx.clone();
                self.workers += 1;
                spawn_worker(move || {
                    report_staged(&tx, contexts::stage_prune(&cfg, SystemTime::now()))
                });
            }
            ConfirmKind::ArchiveStale(stale) => {
                self.start_busy(Panel::Contexts);
                let cfg = self.cfg.clone();
                let mux = self.mux.clone();
                let tx = self.tx.clone();
                self.workers += 1;
                spawn_worker(move || {
                    // Keep going past a failure so one bad context does not
                    // hold the rest back; report every failure together.
                    let failures: Vec<String> = stale
                        .iter()
                        .filter_map(|ctx| {
                            teardown(&cfg, mux.as_ref(), ctx, Teardown::Archive)
                                .err()
                                .map(|err| format!("{}: {err}", ctx.name))
                        })
                        .collect();
                    let staged = if failures.is_empty() {
                        Ok(Vec::new())
                    } else {
                        Err(CtxError::Msg(failures.join("\n")))
                    };
                    report_staged(&tx, staged);
                });
            }
        }
    }

    /// Prompt for the hovered context's new name, live or archived.
    fn action_rename(&mut self) {
        let ctx = match self.panel {
            Panel::Contexts => self.selected_context(),
            Panel::Archived => self.selected_archived(),
            Panel::Repos => None,
        };
        let Some(ctx) = ctx else {
            return;
        };
        // Editable, cursor at the end: renames are mostly a tweak of the
        // old name, so it must not vanish on the first keystroke.
        self.modal = Some(Modal::Prompt {
            title: format!("Rename {}", ctx.name),
            placeholder: "name",
            input: Input::new(ctx.name.clone()),
            replace_on_type: false,
            kind: PromptKind::Rename { ctx },
        });
    }

    /// Archive the selected context straight away; it is cheap to undo.
    fn action_archive(&mut self) {
        let Some(ctx) = self.selected_context() else {
            return;
        };
        self.start_busy(Panel::Contexts);
        self.teardown_worker(ctx, Teardown::Archive);
    }

    fn teardown_worker(&mut self, ctx: Context, mode: Teardown) {
        let cfg = self.cfg.clone();
        let mux = self.mux.clone();
        let tx = self.tx.clone();
        self.workers += 1;
        spawn_worker(move || {
            let staged = teardown(&cfg, mux.as_ref(), &ctx, mode).map(Vec::from_iter);
            report_staged(&tx, staged);
        });
    }

    fn action_open_pr(&mut self) {
        if self.panel != Panel::Contexts {
            return;
        }
        let Some(ctx) = self.selected_context() else {
            return;
        };
        let tx = self.tx.clone();
        self.workers += 1;
        spawn_worker(move || {
            let failures: Vec<String> = ctx
                .checkouts
                .iter()
                .filter_map(|checkout| open_pr(checkout).err())
                .collect();
            // It is normal that some repos of a context have no PR.
            let alert = if ctx.checkouts.is_empty() {
                Some(format!("{} has no repos", ctx.name))
            } else if failures.len() == ctx.checkouts.len() {
                Some(failures.join("\n"))
            } else {
                None
            };
            let _ = tx.send(Event::Worker(WorkerDone {
                alert,
                finished: true,
                ..WorkerDone::default()
            }));
        });
    }

    fn action_filter(&mut self) {
        if self.filter.is_some() {
            return;
        }
        let target = self.panel;
        let rows = self.table(target).rows.clone();
        self.filter = Some(Filter {
            target,
            query: Input::default(),
            rows,
            editing: true,
        });
    }

    fn filter_editing(&self) -> bool {
        self.filter.as_ref().is_some_and(|filter| filter.editing)
    }

    fn drop_filter(&mut self) -> Option<Filter> {
        self.filter.take()
    }

    /// Leaving the filtered panel restores its rows.
    fn drop_filter_off_target(&mut self) {
        if let Some(filter) = &self.filter
            && filter.target != self.panel
        {
            let panel = self.panel;
            self.dismiss_filter();
            self.panel = panel;
        }
    }

    /// Restore the full panel, keeping the cursor on the filtered selection.
    fn dismiss_filter(&mut self) {
        let Some(filter) = self.drop_filter() else {
            return;
        };
        let selected = self.table(filter.target).selected_key().map(str::to_string);
        let table = self.table_mut(filter.target);
        table.rows = filter.rows;
        if let Some(key) = selected {
            table.cursor_to_key(&key);
        }
        self.panel = filter.target;
    }

    fn filter_cursor(&mut self, step: isize) {
        if let Some(filter) = &self.filter {
            let target = filter.target;
            self.table_mut(target).step(step);
        }
    }

    fn apply_filter(&mut self) {
        let Some(filter) = &self.filter else {
            return;
        };
        let target = filter.target;
        let with_repo = target != Panel::Repos;
        let query = filter.query.value().to_string();
        let matching: Vec<TableRow> = filter
            .rows
            .iter()
            .filter(|row| {
                let haystack = if with_repo {
                    format!(
                        "{}/{}",
                        row.cells.get(1).map(|c| c.text.as_str()).unwrap_or(""),
                        row.key
                    )
                } else {
                    row.key.clone()
                };
                fuzzy_match(&query, &haystack)
            })
            .cloned()
            .collect();
        let table = self.table_mut(target);
        table.rows = matching;
        // Each keystroke re-selects the top match, like the original's
        // clear-and-refill (whose clear reset the cursor).
        table.move_cursor(0);
    }

    fn submit_filter(&mut self) {
        let Some(filter) = &self.filter else {
            return;
        };
        if filter.query.value().is_empty() {
            self.dismiss_filter();
        } else if self.table(filter.target).selected_key().is_some()
            && let Some(filter) = &mut self.filter
        {
            filter.editing = false;
        }
    }

    // ------------------------------------------------------------------
    // Run loop

    pub fn run(mut self) -> std::io::Result<Option<Request>> {
        use ratatui::crossterm::event::{
            DisableMouseCapture, EnableMouseCapture, Event as CtEvent, KeyEventKind,
        };
        use ratatui::crossterm::execute;

        let mut terminal = ratatui::init();
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
        self.mount();

        // Input thread: raw crossterm events onto the app channel.
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            while let Ok(event) = ratatui::crossterm::event::read() {
                let forwarded = match event {
                    CtEvent::Key(key) if key.kind != KeyEventKind::Release => Event::Key(key),
                    CtEvent::Mouse(mouse) => Event::Mouse(mouse),
                    CtEvent::Resize(_, _) => Event::Redraw,
                    _ => continue,
                };
                if tx.send(forwarded).is_err() {
                    break;
                }
            }
        });
        // Tick thread: the spinner beat and the status poll clock.
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(100));
                if tx.send(Event::Tick).is_err() {
                    break;
                }
            }
        });

        let result = loop {
            terminal.draw(|frame| {
                let area = frame.area();
                let buffer = frame.buffer_mut();
                self.render(area, buffer);
            })?;
            let Ok(event) = self.rx.recv() else {
                break None;
            };
            self.handle(event);
            while let Ok(event) = self.rx.try_recv() {
                self.handle(event);
            }
            if self.quit {
                break self.outcome.take();
            }
        };

        let _ = execute!(std::io::stdout(), DisableMouseCapture);
        ratatui::restore();
        // Quitting must cancel an in-flight create, not wait out its fetch.
        crate::git::kill_inflight();
        Ok(result)
    }

    // ------------------------------------------------------------------
    // Rendering

    pub fn render(&mut self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let filter_height = u16::from(self.filter.is_some());
        let [contexts_area, bottom_area, filter_area, footer_area] = Layout::vertical([
            Constraint::Fill(7),
            Constraint::Fill(3),
            Constraint::Length(filter_height),
            Constraint::Length(1),
        ])
        .areas(area);
        let [repos_area, archived_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(bottom_area);
        self.areas = HashMap::from([
            (Panel::Contexts, contexts_area),
            (Panel::Repos, repos_area),
            (Panel::Archived, archived_area),
        ]);
        self.render_panel(Panel::Contexts, contexts_area, buffer);
        self.render_panel(Panel::Repos, repos_area, buffer);
        self.render_panel(Panel::Archived, archived_area, buffer);
        if self.filter.is_some() {
            self.render_filter(filter_area, buffer);
        }
        self.render_footer(footer_area, buffer);
        self.render_modal(area, buffer);
    }

    fn render_panel(&mut self, panel: Panel, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let theme = self.cfg.theme.clone();
        let busy = self.busy.contains(&panel);
        let focused = self.panel == panel && !self.filter_editing() && self.modal.is_none();
        let border = if focused {
            theme_color(&theme.border_active)
        } else {
            theme_color(&theme.border_inactive)
        };
        let mut title = panel.title().to_string();
        if busy {
            let frame = SPINNER_FRAMES[self.spinner_frame % SPINNER_FRAMES.len()];
            title = format!("{title} {frame}");
        }
        let border = Style::default().fg(border);
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(title);
        if panel == Panel::Contexts {
            let update = self.update.as_deref();
            block = block.title_top(version_line(border, update).right_aligned());
        }
        let inner = block.inner(area);
        block.render_widget(area, buffer);

        let table = self.table_mut(panel);
        // One header line inside the borders; the rest is a page of rows.
        table.page = inner.height.saturating_sub(1).max(1) as usize;
        let columns = table.headers.len();
        let now = SystemTime::now();
        let mut widths = vec![0usize; columns];
        for (index, header) in table.headers.iter().enumerate() {
            widths[index] = header.chars().count();
        }
        for row in &table.rows {
            for (index, cell) in row.cells.iter().enumerate() {
                widths[index] = widths[index].max(cell.text_at(now).chars().count());
            }
        }
        let foreground = theme_color(&theme.foreground);
        let header = Row::new(
            table
                .headers
                .iter()
                .map(|header| TableCell::from(header.as_str())),
        )
        .style(Style::default().fg(foreground).bold());
        let mut base = Style::default().fg(foreground);
        if busy {
            base = base.add_modifier(Modifier::DIM);
        }
        // lazygit-style selection: only the focused panel shows its cursor;
        // bright-bold status colours keep their contrast on it.
        let highlight = if focused {
            Style::default()
                .bg(theme_color(&theme.selection))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let rows: Vec<Row> = table
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                // The widget highlights the cursor's row. The other rows of the
                // group are styled here to match.
                let grouped = index != table.cursor && table.in_cursor_group(index);
                let base = if row.dim {
                    base.add_modifier(Modifier::DIM)
                } else {
                    base
                };
                let continues = index > 0 && table.rows[index - 1].group == row.group;
                Row::new(row.cells.iter().enumerate().map(|(column, cell)| {
                    if continues && table.shared.contains(&column) {
                        return TableCell::from("");
                    }
                    let mut style = base;
                    if let Some(name) = cell.style {
                        style = style.patch(status_style(name));
                    }
                    TableCell::from(cell.text_at(now)).style(style)
                }))
                .style(if grouped { highlight } else { Style::default() })
            })
            .collect();
        table
            .view
            .select((!table.rows.is_empty()).then_some(table.cursor));
        let widget = Table::new(
            rows,
            widths
                .iter()
                .map(|width| Constraint::Length(*width as u16))
                .collect::<Vec<_>>(),
        )
        .header(header)
        .column_spacing(2)
        .row_highlight_style(highlight);
        ratatui::widgets::StatefulWidget::render(widget, inner, buffer, &mut table.view);
    }

    fn render_filter(&self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let Some(filter) = &self.filter else {
            return;
        };
        let value = filter.query.value();
        let line = if !filter.editing {
            Line::from(Span::styled(format!(" /{value}"), Style::default().dim()))
        } else if value.is_empty() {
            Line::from(vec![
                Span::raw(" /"),
                Span::styled("filter", Style::default().dim()),
            ])
        } else {
            Line::from(format!(" /{value}"))
        };
        Paragraph::new(line).render_widget(area, buffer);
    }

    fn render_footer(&self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let bindings: &[(&str, &str)] = match self.panel {
            Panel::Contexts => &[
                ("space", "Open"),
                ("o", "Open PRs"),
                ("a", "Add repos"),
                ("d", "Archive"),
                ("D", "Delete"),
                ("p", "Archive stale"),
                ("r", "Rename"),
                ("n", "New context"),
                ("/", "Filter"),
                ("R", "Refresh"),
                ("q", "Quit"),
                ("?", "Help"),
            ],
            Panel::Repos => &[
                ("a", "Add repo"),
                ("*", "Toggle default"),
                ("d", "Remove repo"),
                ("n", "New context"),
                ("/", "Filter"),
                ("R", "Refresh"),
                ("q", "Quit"),
                ("?", "Help"),
            ],
            Panel::Archived => &[
                ("space", "Unarchive + open"),
                ("u", "Unarchive"),
                ("d", "Delete"),
                ("r", "Rename"),
                ("e", "Empty"),
                ("p", "Prune"),
                ("n", "New context"),
                ("/", "Filter"),
                ("R", "Refresh"),
                ("q", "Quit"),
                ("?", "Help"),
            ],
        };
        let mut bindings = bindings.to_vec();
        if self.filter.is_some() && !self.filter_editing() {
            bindings.insert(0, ("esc", "Clear filter"));
        }
        let mut spans = Vec::new();
        for (key, label) in &bindings {
            if !spans.is_empty() {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(*key, Style::default().bold()));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(*label, Style::default().dim()));
        }
        Paragraph::new(Line::from(spans)).render_widget(area, buffer);
    }

    fn render_modal(&mut self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        self.button_areas.clear();
        let Some(modal) = &self.modal else {
            return;
        };
        // The help dialog sizes to its widest binding line; the rest stay
        // at the classic dialog width.
        let width = match modal {
            Modal::Help { panel } => {
                let bindings = panel_keybindings(*panel);
                let pad = bindings
                    .iter()
                    .map(|(key, _)| key.chars().count())
                    .max()
                    .unwrap_or(0)
                    + 3;
                let widest = bindings
                    .iter()
                    .map(|(_, desc)| pad + desc.chars().count())
                    .max()
                    .unwrap_or(0) as u16;
                widest + 6
            }
            _ => 60,
        };
        let width = width.min(area.width.saturating_sub(4)).max(20);
        let inner_width = width.saturating_sub(6) as usize;
        // Title, body, whether an input field follows, confirm buttons.
        type ModalParts<'a> = (
            Option<String>,
            Vec<Line<'a>>,
            bool,
            Option<(&'a str, usize)>,
        );
        let (title, body_lines, has_input, buttons): ModalParts = match modal {
            Modal::Prompt { title, .. } => (Some(title.clone()), Vec::new(), true, None),
            Modal::Alert { message } => {
                // Errors quote whatever failed (git argv, paths); the text
                // renders verbatim, never as markup.
                (None, wrapped_lines(message, inner_width), false, None)
            }
            Modal::Help { panel } => {
                let bindings = panel_keybindings(*panel);
                // Pad keys to the longest so the descriptions align.
                let pad = bindings
                    .iter()
                    .map(|(key, _)| key.chars().count())
                    .max()
                    .unwrap_or(0)
                    + 3;
                let mut lines = vec![Line::from(format!("Keybindings ({})", panel.name()))];
                lines.push(Line::default());
                for (key, desc) in bindings {
                    let fill = " ".repeat(pad - key.chars().count());
                    lines.push(Line::from(format!("{key}{fill}{desc}")));
                }
                (None, lines, false, None)
            }
            Modal::Checklist(list) => {
                // Show as many names as fit on the screen, within limits.
                let window = (area.height as usize).saturating_sub(12).clamp(5, 30);
                let lines = list
                    .lines(window)
                    .into_iter()
                    .map(|(text, kind)| {
                        let style = match kind {
                            ChecklistLine::Name => Style::default(),
                            ChecklistLine::AtCursor => {
                                Style::default().add_modifier(Modifier::REVERSED)
                            }
                            ChecklistLine::Note => Style::default().dim(),
                        };
                        Line::from(text).style(style)
                    })
                    .collect();
                (Some(list.heading()), lines, false, None)
            }
            Modal::Confirm {
                message,
                confirm_label,
                selected,
                ..
            } => (
                None,
                wrapped_lines(message, inner_width),
                false,
                Some((confirm_label, *selected)),
            ),
        };
        let mut height = body_lines.len() as u16 + 4;
        if title.is_some() {
            height += 2;
        }
        if has_input {
            height += 3;
        }
        if buttons.is_some() {
            height += 2;
        }
        let height = height.min(area.height);
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        Clear.render_widget(popup, buffer);
        let block = Block::bordered().border_type(BorderType::Rounded);
        let inner = block.inner(popup);
        block.render_widget(popup, buffer);
        let inner = inner.inner(Margin::new(2, 1));
        let mut y = inner.y;
        if let Some(title) = title {
            Paragraph::new(title).render_widget(
                Rect {
                    height: 1,
                    y,
                    ..inner
                },
                buffer,
            );
            y += 2;
        }
        if !body_lines.is_empty() {
            let height = body_lines.len() as u16;
            Paragraph::new(body_lines)
                .wrap(Wrap { trim: false })
                .render_widget(Rect { height, y, ..inner }, buffer);
            y += height + 1;
        }
        if has_input
            && let Some(Modal::Prompt {
                input,
                placeholder,
                kind,
                ..
            }) = &self.modal
        {
            let field = Rect {
                height: 3,
                y,
                ..inner
            };
            let border_active = theme_color(&self.cfg.theme.border_active);
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(border_active));
            let text_area = block.inner(field);
            block.render_widget(field, buffer);
            let value = input.value();
            let line = if value.is_empty() {
                Line::from(Span::styled(*placeholder, Style::default().dim()))
            } else if matches!(kind, PromptKind::RepoPassword { .. }) {
                Line::from("*".repeat(value.chars().count()))
            } else {
                Line::from(value.to_string())
            };
            Paragraph::new(line).render_widget(text_area, buffer);
            // A visible cursor: invert the cell the input writes next.
            let cursor_x = text_area.x + (input.visual_cursor() as u16).min(text_area.width - 1);
            if let Some(cell) = buffer.cell_mut((cursor_x, text_area.y)) {
                cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
            }
        }
        if let Some((label, selected)) = buttons {
            let confirm = format!("[ {label} ]");
            let cancel = "[ Cancel ]".to_string();
            let total = (confirm.chars().count() + 2 + cancel.chars().count()) as u16;
            let start = inner.x + inner.width.saturating_sub(total);
            let confirm_area = Rect {
                x: start,
                y,
                width: confirm.chars().count() as u16,
                height: 1,
            };
            let cancel_area = Rect {
                x: start + confirm_area.width + 2,
                y,
                width: cancel.chars().count() as u16,
                height: 1,
            };
            let selected_style = Style::default().add_modifier(Modifier::REVERSED);
            Paragraph::new(Span::styled(
                confirm,
                if selected == 0 {
                    selected_style.fg(Color::LightRed)
                } else {
                    Style::default().fg(Color::LightRed)
                },
            ))
            .render_widget(confirm_area, buffer);
            Paragraph::new(Span::styled(
                cancel,
                if selected == 1 {
                    selected_style
                } else {
                    Style::default()
                },
            ))
            .render_widget(cancel_area, buffer);
            self.button_areas = vec![confirm_area, cancel_area];
        }
    }
}

enum Teardown {
    Archive,
    Delete,
    Rename(String),
}

/// Move a context out from under its session and kill the session; a
/// delete yields the renamed-away checkout still to reclaim.
fn teardown(
    cfg: &Config,
    mux: &dyn Multiplexer,
    ctx: &Context,
    mode: Teardown,
) -> CtxResult<Option<PathBuf>> {
    if mux.exists(ctx) && mux.is_current(ctx) {
        // Killing our own session takes the TUI (and the client) down with
        // it, so land the client elsewhere first.
        switch_away(cfg, mux, ctx);
    }
    // Kill last: killing our own session ends the TUI, so nothing after the
    // kill is guaranteed to run. Kill even when the removal fails half-way;
    // the startup sweep finishes the removal.
    let removed = match mode {
        Teardown::Archive => contexts::archive_context(cfg, ctx).map(|_| None),
        Teardown::Delete => contexts::stage_removal(ctx).map(Some),
        Teardown::Rename(name) => contexts::rename_context(cfg, ctx, &name).map(|_| None),
    };
    if mux.exists(ctx) {
        mux.kill(ctx)?;
    }
    removed
}

/// Re-point the client at the most recent other running session.
fn switch_away(cfg: &Config, mux: &dyn Multiplexer, ctx: &Context) {
    for other in contexts::list_contexts(cfg) {
        if other.name == ctx.name || !mux.exists(&other) {
            continue;
        }
        if mux.open(&other, None).is_ok() {
            return;
        }
    }
}

fn open_pr(checkout: &Checkout) -> Result<(), String> {
    let remote = git_quiet(&["remote", "get-url", "origin"], Some(&checkout.path))
        .map_err(|err| err.to_string())?;
    let command = forge::pr_view_command(remote.trim());
    let result = new_command(&command[0])
        .args(&command[1..])
        .current_dir(&checkout.path)
        .output()
        .map_err(|err| err.to_string())?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            "could not open the PR".to_string()
        } else {
            detail.to_string()
        });
    }
    Ok(())
}

fn fetch_cell(cfg: &Config, ctx: &Context, checkout: Option<&Checkout>, index: usize) -> CellValue {
    if index == 0 {
        // Colour a status cell if its value is a well-known status word.
        let state = checkout
            .map(|checkout| status::git_state(status::Target { ctx, checkout }))
            .unwrap_or_default();
        let style = status::STATUS_STYLES
            .iter()
            .find(|(word, _)| *word == state)
            .map(|(_, style)| *style);
        return CellValue::styled(state, style);
    }
    let column = &cfg.status[index - 1];
    match status::column_status(ctx, checkout, column) {
        Some(cell) if !cell.is_empty() => {
            let display = status::cell_icon(column, &cell, cfg.nerd_font);
            CellValue::styled(display, status::cell_style(&cell))
        }
        _ => CellValue::default(),
    }
}

/// True when the query's characters appear in order within the name.
fn fuzzy_match(query: &str, name: &str) -> bool {
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let mut position = 0;
    for ch in query.to_lowercase().chars() {
        match name[position..].iter().position(|c| *c == ch) {
            Some(offset) => position += offset + 1,
            None => return false,
        }
    }
    true
}

fn wrapped_lines(message: &str, width: usize) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthChar;

    // Wrap by display width, not character count: a double-width character
    // would otherwise overflow the popup and clip the message tail.
    let width = width.max(10);
    let mut lines = Vec::new();
    for raw in message.lines() {
        if raw.is_empty() {
            lines.push(Line::default());
            continue;
        }
        let mut current = String::new();
        let mut used = 0;
        for ch in raw.chars() {
            let ch_width = ch.width().unwrap_or(0);
            if used + ch_width > width && !current.is_empty() {
                lines.push(Line::from(std::mem::take(&mut current)));
                used = 0;
            }
            current.push(ch);
            used += ch_width;
        }
        if !current.is_empty() {
            lines.push(Line::from(current));
        }
    }
    lines
}

fn panel_keybindings(panel: Panel) -> Vec<(&'static str, &'static str)> {
    let panel_bindings: &[(&str, &str)] = match panel {
        Panel::Contexts => &[
            ("enter / space", "open context"),
            ("o", "open the context's PRs in the browser"),
            ("a", "add repos to context"),
            ("n", "new context"),
            ("N", "new context from a base branch"),
            ("d", "archive context"),
            ("D", "permanently delete context"),
            ("p", "archive all stale (dimmed) contexts"),
            ("r", "rename context"),
        ],
        Panel::Repos => &[
            ("enter / n", "new context"),
            ("N", "new context from a base branch"),
            ("a", "add repo"),
            ("*", "toggle as a default repo"),
            ("d", "remove repo"),
        ],
        Panel::Archived => &[
            ("enter / space", "unarchive and open context"),
            ("u", "unarchive context"),
            ("n", "new context"),
            ("N", "new context from a base branch"),
            ("d / D", "permanently delete context"),
            ("r", "rename context"),
            ("e", "empty the archive"),
            ("p", "prune old archived contexts"),
        ],
    };
    let common: &[(&str, &str)] = &[
        ("j / k / ↓ / ↑", "move within panel"),
        ("g / G", "jump to top / bottom"),
        ("h / l / ← / → / tab / shift-tab", "switch panel"),
        ("1 / 2 / 3", "jump to panel"),
        ("/", "fuzzy filter by repo and name"),
        ("R", "refresh"),
        ("?", "this help"),
        ("q / ctrl+c", "quit"),
    ];
    panel_bindings.iter().chain(common).copied().collect()
}

/// Map a theme colour (ansi name or hex) onto a terminal colour.
pub(crate) fn theme_color(name: &str) -> Color {
    if let Some(hex) = name.strip_prefix('#')
        && hex.len() == 6
        && let Ok(value) = u32::from_str_radix(hex, 16)
    {
        return Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8);
    }
    match name {
        "ansi_default" => Color::Reset,
        "ansi_black" => Color::Black,
        "ansi_red" => Color::Red,
        "ansi_green" => Color::Green,
        "ansi_yellow" => Color::Yellow,
        "ansi_blue" => Color::Blue,
        "ansi_magenta" => Color::Magenta,
        "ansi_cyan" => Color::Cyan,
        "ansi_white" => Color::White,
        _ => Color::Reset,
    }
}

/// This build's version, for the Contexts panel's top border, with the
/// newer release after it when one is known. A segment of border trails it
/// so the text sits one cell in from the corner while the frame stays
/// continuous.
fn version_line(border: Style, update: Option<&str>) -> Line<'static> {
    let mut spans = vec![Span::styled(
        concat!("v", env!("CARGO_PKG_VERSION")),
        Style::default().dim(),
    )];
    if let Some(version) = update {
        spans.push(Span::styled(
            format!(" (v{version} available)"),
            Style::default().fg(Color::LightYellow),
        ));
    }
    spans.push(Span::styled(
        BorderType::Rounded.to_border_set().horizontal_top,
        border,
    ));
    Line::from(spans)
}

/// A status vocabulary style ("bold bright_green") as a terminal style.
fn status_style(name: &str) -> Style {
    let mut style = Style::default();
    for word in name.split_whitespace() {
        style = match word {
            "bold" => style.add_modifier(Modifier::BOLD),
            "bright_green" => style.fg(Color::LightGreen),
            "bright_cyan" => style.fg(Color::LightCyan),
            "bright_yellow" => style.fg(Color::LightYellow),
            "bright_red" => style.fg(Color::LightRed),
            "bright_magenta" => style.fg(Color::LightMagenta),
            "bright_black" => style.fg(Color::DarkGray),
            _ => style,
        };
    }
    style
}

/// Widget rendering without a Frame, so tests can draw into a plain buffer.
trait RenderWidget {
    fn render_widget(self, area: Rect, buffer: &mut ratatui::buffer::Buffer);
}

impl<W: ratatui::widgets::Widget> RenderWidget for W {
    fn render_widget(self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        self.render(area, buffer);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ratatui::buffer::Buffer;

    use super::*;
    use crate::config::StatusColumn;
    use crate::multiplexer::MultiplexerError;
    use crate::testutil::{TestEnv, commit_file, test_env};

    #[derive(Default)]
    struct MuxState {
        calls: Vec<(String, String)>,
        path_present_at_kill: Option<bool>,
    }

    /// Test double: canned exists()/is_current() answers, recorded calls.
    struct TestMux {
        exists: bool,
        current: Option<String>,
        state: Mutex<MuxState>,
    }

    impl TestMux {
        fn stub() -> Arc<TestMux> {
            Arc::new(TestMux {
                exists: false,
                current: None,
                state: Mutex::new(MuxState::default()),
            })
        }

        fn recording(current: Option<&str>) -> Arc<TestMux> {
            Arc::new(TestMux {
                exists: true,
                current: current.map(str::to_string),
                state: Mutex::new(MuxState::default()),
            })
        }

        fn calls(&self) -> Vec<(String, String)> {
            self.state.lock().unwrap().calls.clone()
        }
    }

    impl Multiplexer for TestMux {
        fn can_open_in_place(&self) -> bool {
            true
        }

        fn exists(&self, _ctx: &Context) -> bool {
            self.exists
        }

        fn is_current(&self, ctx: &Context) -> bool {
            self.current.as_deref() == Some(ctx.name.as_str())
        }

        fn create(
            &self,
            _ctx: &Context,
            _values: Option<&HashMap<String, String>>,
        ) -> Result<(), MultiplexerError> {
            Ok(())
        }

        fn attach(
            &self,
            ctx: &Context,
            _values: Option<&HashMap<String, String>>,
        ) -> Result<(), MultiplexerError> {
            self.state
                .lock()
                .unwrap()
                .calls
                .push(("open".to_string(), ctx.name.clone()));
            Ok(())
        }

        fn kill(&self, ctx: &Context) -> Result<(), MultiplexerError> {
            let mut state = self.state.lock().unwrap();
            state.path_present_at_kill = Some(ctx.path.exists());
            state.calls.push(("kill".to_string(), ctx.name.clone()));
            Ok(())
        }
    }

    fn registered() -> (TestEnv, std::path::PathBuf) {
        let env = test_env();
        let origin = env.origin();
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        (env, origin)
    }

    fn create(env: &TestEnv, repo: &str, name: &str) -> Context {
        contexts::create_context(&env.cfg, repo, name, None).unwrap()
    }

    fn slow_status_cfg(env: &TestEnv) -> Config {
        let mut cfg = env.cfg.clone();
        cfg.status = vec![StatusColumn {
            name: "slow".to_string(),
            command: Some("sleep 0.5; echo hi".to_string()),
            builtin: None,
            interval: None,
        }];
        cfg
    }

    impl CtxTui {
        fn key(&mut self, code: KeyCode) {
            self.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        }

        fn keys(&mut self, codes: &[KeyCode]) {
            for code in codes {
                self.key(*code);
            }
        }

        fn idle(&self) -> bool {
            self.workers == 0 && self.fetching.is_empty()
        }

        /// Pump worker events until the predicate holds or the deadline passes.
        fn drain_until(&mut self, mut pred: impl FnMut(&CtxTui) -> bool) -> bool {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if pred(self) {
                    return true;
                }
                if Instant::now() > deadline {
                    return false;
                }
                if let Ok(event) = self.rx.recv_timeout(Duration::from_millis(50)) {
                    self.handle(event);
                }
            }
        }

        fn drain_idle(&mut self) {
            assert!(self.drain_until(CtxTui::idle), "workers never finished");
        }

        fn slow_cells(&self) -> Vec<String> {
            self.contexts
                .rows
                .iter()
                .map(|row| row.cells[4].text.clone())
                .collect()
        }
    }

    fn app(cfg: &Config, mux: Arc<TestMux>) -> CtxTui {
        let mut app = CtxTui::new(cfg.clone(), mux, false);
        app.mount();
        app
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    fn render_buffer(app: &mut CtxTui) -> Buffer {
        let area = Rect::new(0, 0, 100, 30);
        let mut buffer = Buffer::empty(area);
        app.render(area, &mut buffer);
        buffer
    }

    fn render(app: &mut CtxTui) -> String {
        buffer_text(&render_buffer(app))
    }

    #[test]
    fn panels_are_populated_before_the_statuses_are() {
        // Rows must be there to act on straight away, slow providers or not.
        let (env, _origin) = registered();
        let cfg = slow_status_cfg(&env);
        for name in ["one", "two"] {
            contexts::create_context(&cfg, "origin", name, None).unwrap();
        }

        let mut app = app(&cfg, TestMux::stub());

        assert_eq!(app.contexts.row_count(), 2);
        assert_eq!(app.repos.row_count(), 1);
        assert_eq!(app.slow_cells(), ["", ""]);

        assert!(
            app.drain_until(|app| app.slow_cells() == ["hi", "hi"]),
            "statuses never filled in"
        );
    }

    #[test]
    fn arrow_keys_navigate_like_the_vim_keys() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Down);
        assert_eq!(app.contexts.cursor, 1);
        app.key(KeyCode::Up);
        assert_eq!(app.contexts.cursor, 0);

        app.key(KeyCode::Right);
        assert_eq!(app.panel, Panel::Repos);
        app.key(KeyCode::Right);
        assert_eq!(app.panel, Panel::Archived);
        app.key(KeyCode::Left);
        assert_eq!(app.panel, Panel::Repos);

        app.key(KeyCode::Char('d'));
        let selected = |app: &CtxTui| match &app.modal {
            Some(Modal::Confirm { selected, .. }) => *selected,
            _ => panic!("expected a confirm dialog"),
        };
        let first = selected(&app);
        app.key(KeyCode::Right);
        assert_eq!(selected(&app), first + 1);
        app.key(KeyCode::Up);
        assert_eq!(selected(&app), first);
    }

    #[test]
    fn tab_cycles_panels_like_textual_focus() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Tab);
        assert_eq!(app.panel, Panel::Repos);
        app.key(KeyCode::Tab);
        assert_eq!(app.panel, Panel::Archived);
        app.key(KeyCode::Tab);
        assert_eq!(app.panel, Panel::Contexts);
        app.key(KeyCode::BackTab);
        assert_eq!(app.panel, Panel::Archived);

        // Inside a confirm dialog, tab moves between the buttons instead.
        app.panel = Panel::Contexts;
        app.key(KeyCode::Char('D'));
        let selected = |app: &CtxTui| match &app.modal {
            Some(Modal::Confirm { selected, .. }) => *selected,
            _ => panic!("expected a confirm dialog"),
        };
        assert_eq!(selected(&app), 0);
        app.key(KeyCode::Tab);
        assert_eq!(selected(&app), 1);
        app.key(KeyCode::Tab);
        assert_eq!(selected(&app), 0, "button focus must wrap around");
    }

    #[test]
    fn alerts_show_bracketed_error_text_verbatim() {
        // Errors often quote a git command; its brackets must render as text.
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());
        let message = "Command '[git, -c, http.lowSpeedLimit=1000, fetch, origin]' failed";

        app.alert(message);
        let text = render(&mut app);

        assert!(text.contains("'[git, -c,"), "alert text missing: {text}");
    }

    #[test]
    fn archiving_another_context_does_not_switch() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let ctx = contexts::find_context(&env.cfg, "one").unwrap();
        let mux = TestMux::recording(Some("two"));
        let mut app = app(&env.cfg, mux.clone());

        app.teardown_worker(ctx, Teardown::Archive);
        app.drain_idle();

        assert_eq!(mux.calls(), [("kill".to_string(), "one".to_string())]);
        assert!(contexts::find_context(&env.cfg, "one").is_err());
    }

    #[test]
    fn theme_colours_reach_the_terminal_styles() {
        assert_eq!(theme_color("#2d3f76"), Color::Rgb(0x2d, 0x3f, 0x76));
        assert_eq!(theme_color("ansi_default"), Color::Reset);
        assert_eq!(theme_color("ansi_blue"), Color::Blue);
    }

    #[test]
    fn current_context_is_pinned_and_cursor_starts_below_it() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }

        let app = app(&env.cfg, TestMux::recording(Some("one")));

        assert_eq!(
            app.contexts.rows[0].key, "one",
            "the attached context must be the top row"
        );
        assert_eq!(
            app.contexts.cursor, 1,
            "the cursor must start on the next context"
        );
    }

    #[test]
    fn opening_a_context_moves_it_to_the_top() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());
        let two = contexts::find_context(&env.cfg, "two").unwrap();

        app.mux.open(&two, None).unwrap();
        app.reload();

        let rows: Vec<_> = app
            .contexts
            .rows
            .iter()
            .map(|row| row.key.as_str())
            .collect();
        assert_eq!(rows, ["two", "one"]);
    }

    #[test]
    fn contexts_untouched_for_a_day_are_dimmed() {
        let (env, _origin) = registered();
        let stale = create(&env, "origin", "stale");
        create(&env, "origin", "fresh");
        contexts::backdate_touch(&stale, Duration::from_secs(2 * 86_400));

        let app = app(&env.cfg, TestMux::stub());

        let dim: Vec<_> = app
            .contexts
            .rows
            .iter()
            .map(|row| (row.key.as_str(), row.dim))
            .collect();
        assert_eq!(dim, [("fresh", false), ("stale", true)]);
    }

    #[test]
    fn cursor_starts_on_top_without_a_current_context() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }

        let app = app(&env.cfg, TestMux::stub());

        assert_eq!(app.contexts.cursor, 0);
    }

    #[test]
    fn new_prompt_prefills_a_generated_name() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        let name = match &app.modal {
            Some(Modal::Prompt { input, .. }) => input.value().to_string(),
            _ => panic!("expected the name prompt"),
        };
        assert!(
            !name.is_empty(),
            "the prompt must pre-fill a generated name"
        );
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert!(contexts::find_context(&env.cfg, &name).is_ok());
    }

    #[test]
    fn overwrite_prompt_names_an_archived_context_as_such() {
        let (env, _origin) = registered();
        contexts::archive_context(&env.cfg, &create(&env, "origin", "pad")).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        for ch in "pad".chars() {
            app.key(KeyCode::Char(ch));
        }
        app.key(KeyCode::Enter);

        match &app.modal {
            Some(Modal::Confirm { message, .. }) => assert_eq!(
                message,
                "'pad' is already used by an archived context. Overwrite it?"
            ),
            _ => panic!("expected the overwrite confirm"),
        }
    }

    #[test]
    fn new_without_registered_repos_makes_a_context_holding_none() {
        let env = test_env();
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('n'));
        let name = match &app.modal {
            Some(Modal::Prompt { title, input, .. }) => {
                assert_eq!(title, "New context");
                input.value().to_string()
            }
            _ => panic!("expected the name prompt"),
        };
        app.key(KeyCode::Enter);
        app.drain_idle();

        let ctx = contexts::find_context(&env.cfg, &name).unwrap();
        assert!(ctx.checkouts.is_empty());
        assert_eq!(app.contexts.row_count(), 1);
    }

    fn two_registered() -> TestEnv {
        let (env, _origin) = registered();
        let tool = env.make_origin("tool", false);
        repos::add_repo(&env.cfg, &tool.to_string_lossy(), None).unwrap();
        env
    }

    #[test]
    fn new_asks_which_repos_with_the_likely_one_ticked() {
        let env = two_registered();
        let mut app = app(&env.cfg, TestMux::stub());
        app.panel = Panel::Repos;
        app.key(KeyCode::Char('j'));

        app.key(KeyCode::Char('n'));

        match &app.modal {
            Some(Modal::Checklist(list)) => {
                assert_eq!(
                    list.items,
                    [("origin".to_string(), false), ("tool".to_string(), true)]
                );
                assert_eq!(list.cursor, 1);
            }
            _ => panic!("expected the repo checklist"),
        }
    }

    #[test]
    fn new_ticks_every_default_repo() {
        let env = two_registered();
        repos::set_default_repos(&env.cfg, &["origin".to_string(), "tool".to_string()]).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('n'));

        match &app.modal {
            Some(Modal::Checklist(list)) => {
                assert!(list.items.iter().all(|(_, checked)| *checked));
            }
            _ => panic!("expected the repo checklist"),
        }
    }

    #[test]
    fn star_makes_several_repos_defaults() {
        let env = two_registered();
        let mut app = app(&env.cfg, TestMux::stub());
        app.panel = Panel::Repos;

        app.keys(&[KeyCode::Char('*'), KeyCode::Char('j'), KeyCode::Char('*')]);

        assert_eq!(repos::default_repos(&env.cfg), ["origin", "tool"]);
    }

    #[test]
    fn ticked_repos_go_into_one_new_context() {
        let env = two_registered();
        let mut app = app(&env.cfg, TestMux::stub());
        app.panel = Panel::Repos;

        // origin is ticked already; move to tool and tick it too.
        app.keys(&[KeyCode::Char('n'), KeyCode::Char('j'), KeyCode::Char(' ')]);
        app.key(KeyCode::Enter);
        let name = match &app.modal {
            Some(Modal::Prompt { title, input, .. }) => {
                assert_eq!(title, "New context for origin, tool");
                input.value().to_string()
            }
            _ => panic!("expected the name prompt"),
        };
        app.key(KeyCode::Enter);
        app.drain_idle();

        let ctx = contexts::find_context(&env.cfg, &name).unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
    }

    #[test]
    fn unticking_every_repo_makes_a_context_holding_none() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Char(' '), KeyCode::Enter]);

        match &app.modal {
            Some(Modal::Prompt { title, .. }) => assert_eq!(title, "New context"),
            _ => panic!("expected the name prompt"),
        }
    }

    #[test]
    fn escape_leaves_the_checklist_without_creating() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Esc]);

        assert!(app.modal.is_none());
        assert!(contexts::list_contexts(&env.cfg).is_empty());
    }

    const WINDOW: usize = 10;

    fn checklist(count: usize) -> Checklist {
        let names = (0..count).map(|index| format!("repo-{index:02}")).collect();
        Checklist::new(
            "Repos".to_string(),
            ChecklistPurpose::NewContext,
            names,
            &["repo-00".to_string()],
        )
    }

    fn press(list: &mut Checklist, codes: &[KeyCode]) {
        for code in codes {
            list.key(KeyEvent::new(*code, KeyModifiers::NONE));
        }
    }

    #[test]
    fn a_long_checklist_scrolls_with_the_cursor() {
        let mut list = checklist(50);
        let note = |text: &str| (text.to_string(), ChecklistLine::Note);
        let lines = list.lines(WINDOW);
        assert_eq!(lines.len(), WINDOW + 1);
        assert_eq!(lines.last().unwrap(), &note("↓ 40 more"));

        press(&mut list, &[KeyCode::Char('j'); 14]);

        let lines = list.lines(WINDOW);
        assert_eq!(lines[0], note("↑ 5 more"));
        assert_eq!(
            lines[WINDOW],
            ("[ ] repo-14".to_string(), ChecklistLine::AtCursor)
        );
        assert_eq!(lines.last().unwrap(), &note("↓ 35 more"));
    }

    #[test]
    fn a_checklist_filter_narrows_and_keeps_ticks_out_of_view() {
        let mut list = checklist(50);

        press(
            &mut list,
            &[
                KeyCode::Char('/'),
                KeyCode::Char('4'),
                KeyCode::Char('2'),
                KeyCode::Enter,
                KeyCode::Char(' '),
            ],
        );

        assert_eq!(
            list.lines(WINDOW),
            [
                ("/42".to_string(), ChecklistLine::Note),
                ("[x] repo-42".to_string(), ChecklistLine::AtCursor)
            ]
        );
        assert_eq!(list.heading(), "Repos (2)");
        assert_eq!(list.checked(), ["repo-00", "repo-42"]);
    }

    #[test]
    fn escape_drops_a_checklist_filter_before_it_cancels() {
        let mut list = checklist(5);
        press(
            &mut list,
            &[KeyCode::Char('/'), KeyCode::Char('3'), KeyCode::Enter],
        );
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);

        assert_eq!(list.key(esc), ChecklistStep::Stay);
        assert_eq!(list.lines(WINDOW).len(), 5);
        // The cursor stays on the item it was on.
        assert_eq!(list.lines(WINDOW)[3].1, ChecklistLine::AtCursor);
        assert_eq!(list.key(esc), ChecklistStep::Cancel);
    }

    #[test]
    fn letters_typed_into_a_checklist_filter_are_not_keys() {
        let mut list = checklist(5);

        press(
            &mut list,
            &[KeyCode::Char('/'), KeyCode::Char('q'), KeyCode::Char('j')],
        );

        assert_eq!(list.filter, "qj");
    }

    #[test]
    fn typing_replaces_the_prefilled_name() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        app.key(KeyCode::Char('x'));

        match &app.modal {
            Some(Modal::Prompt { input, .. }) => assert_eq!(input.value(), "x"),
            _ => panic!("expected the name prompt"),
        }
    }

    #[test]
    fn new_context_uses_the_default_repo_off_the_repos_panel() {
        let (env, _origin) = registered();
        let other = env.make_origin("other", false);
        repos::add_repo(&env.cfg, &other.to_string_lossy(), None).unwrap();
        create(&env, "origin", "one");
        repos::set_default_repos(&env.cfg, &["other".to_string()]).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        assert_eq!(
            app.repos_for_new(),
            ["other"],
            "contexts panel must use the default"
        );
        app.panel = Panel::Repos;
        app.key(KeyCode::Char('j'));
        assert_eq!(
            app.repos_for_new(),
            ["origin"],
            "repos panel must use the hovered repo"
        );
    }

    #[test]
    fn default_repo_sorts_first() {
        let (env, _origin) = registered();
        let other = env.make_origin("aaa", false);
        repos::add_repo(&env.cfg, &other.to_string_lossy(), None).unwrap();
        repos::set_default_repos(&env.cfg, &["origin".to_string()]).unwrap();

        let app = app(&env.cfg, TestMux::stub());

        assert_eq!(
            app.repos.selected_key(),
            Some("origin"),
            "default must be the top row"
        );
    }

    #[test]
    fn repos_sort_by_their_latest_context_then_by_name() {
        let (env, _origin) = registered();
        for name in ["aaa", "idle", "zzz"] {
            let other = env.make_origin(name, false);
            repos::add_repo(&env.cfg, &other.to_string_lossy(), None).unwrap();
        }
        let old = create(&env, "aaa", "old");
        let _fresh = create(&env, "zzz", "fresh");
        contexts::backdate_touch(&old, Duration::from_secs(3_600));

        let app = app(&env.cfg, TestMux::stub());

        let rows: Vec<&str> = app.repos.rows.iter().map(|row| row.key.as_str()).collect();
        assert_eq!(rows, ["zzz", "aaa", "idle", "origin"]);
    }

    #[test]
    fn repos_count_archived_contexts_as_activity() {
        let (env, _origin) = registered();
        for name in ["aaa", "zzz"] {
            let other = env.make_origin(name, false);
            repos::add_repo(&env.cfg, &other.to_string_lossy(), None).unwrap();
        }
        let live = create(&env, "aaa", "live");
        contexts::backdate_touch(&live, Duration::from_secs(3_600));
        contexts::archive_context(&env.cfg, &create(&env, "zzz", "gone")).unwrap();

        let app = app(&env.cfg, TestMux::stub());

        let rows: Vec<&str> = app.repos.rows.iter().map(|row| row.key.as_str()).collect();
        assert_eq!(rows, ["zzz", "aaa", "origin"]);
    }

    #[test]
    fn star_toggles_the_default_repo() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Repos;
        app.key(KeyCode::Char('*'));
        assert_eq!(repos::default_repos(&env.cfg), ["origin"]);
        app.key(KeyCode::Char('*'));
        assert!(repos::default_repos(&env.cfg).is_empty());
    }

    #[test]
    fn o_without_an_origin_alerts_instead_of_asking_the_forge() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        crate::testutil::git(&["remote", "remove", "origin"], &ctx.checkouts[0].path);
        contexts::create(&env.cfg, &[], "pad", &contexts::Refreshes::new()).unwrap();
        let log = env.root().join("gh-args");
        let _gh = env.fake_cli("gh", &format!("echo \"$@\" > {}", log.display()));
        let mut app = app(&env.cfg, TestMux::stub());

        // The context without repos is the most recent, then the orphaned
        // checkout.
        for _ in 0..2 {
            app.key(KeyCode::Char('o'));
            app.drain_idle();
            match app.modal.take() {
                Some(Modal::Alert { message }) => assert!(!message.is_empty()),
                _ => panic!("expected an alert"),
            }
            app.key(KeyCode::Char('j'));
        }
        assert!(!log.exists(), "the forge CLI must not run");
    }

    #[test]
    fn o_opens_the_pr_in_the_browser() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let log = env.root().join("gh-args");
        let _gh = env.fake_cli("gh", &format!("echo \"$@\" > {}", log.display()));
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('o'));
        app.drain_idle();

        assert_eq!(
            std::fs::read_to_string(&log).unwrap().trim(),
            "pr view --web"
        );
        assert_eq!(
            contexts::find_context(&env.cfg, "one").unwrap().path,
            ctx.path
        );
    }

    /// A context with two checkouts: "origin" and a second repo, "tool".
    fn two_repo_context(env: &TestEnv, name: &str) -> Context {
        let tool = env.make_origin("tool", false);
        repos::add_repo(&env.cfg, &tool.to_string_lossy(), None).unwrap();
        let ctx = create(env, "origin", name);
        checkout::clone(&env.cfg, "tool", &ctx.path.join("tool"), name, None, None).unwrap();
        contexts::find_context(&env.cfg, name).unwrap()
    }

    #[test]
    fn a_context_shows_a_row_per_checkout_under_one_name() {
        let (env, _origin) = registered();
        two_repo_context(&env, "one");
        let mut app = app(&env.cfg, TestMux::stub());
        app.drain_idle();

        let keys: Vec<&str> = app.contexts.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["one", "one/tool"]);
        let screen = render(&mut app);
        let line = |repo: &str| {
            screen
                .lines()
                .find(|line| line.contains(repo))
                .unwrap_or_else(|| panic!("no {repo} row in:\n{screen}"))
                .trim_start_matches('│')
                .to_string()
        };
        assert!(line("origin").starts_with("one "), "{screen}");
        // The name is shown once: the second row leaves its cell blank.
        assert!(line("tool").starts_with("  "), "{screen}");
    }

    #[test]
    fn a_context_s_repos_are_summed_up_past_a_few() {
        let ctx = |repos: &[&str]| Context {
            name: "feat".to_string(),
            path: PathBuf::from("/w/feat"),
            checkouts: repos
                .iter()
                .map(|repo| Checkout {
                    repo: repo.to_string(),
                    path: PathBuf::from("/w/feat").join(repo),
                })
                .collect(),
        };

        assert_eq!(repo_summary(&ctx(&[])), "");
        assert_eq!(repo_summary(&ctx(&["a", "b", "c"])), "a, b, c");
        assert_eq!(repo_summary(&ctx(&["a", "b", "c", "d", "e"])), "a, b +3");
    }

    #[test]
    fn a_adds_ticked_repos_to_the_context_under_the_cursor() {
        let (env, _origin) = registered();
        let tool = env.make_origin("tool", false);
        repos::add_repo(&env.cfg, &tool.to_string_lossy(), None).unwrap();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('a'));
        match &app.modal {
            Some(Modal::Checklist(list)) => {
                assert_eq!(list.title, "Repos to add to one");
                // Only repos that the context does not have are listed, none ticked.
                assert_eq!(list.items, [("tool".to_string(), false)]);
            }
            _ => panic!("expected the repo checklist"),
        }
        app.keys(&[KeyCode::Char(' '), KeyCode::Enter]);
        app.drain_idle();

        let ctx = contexts::find_context(&env.cfg, "one").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        assert_eq!(app.contexts.row_count(), 2);
    }

    #[test]
    fn a_on_a_context_holding_every_repo_says_so() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('a'));

        assert!(matches!(app.modal, Some(Modal::Alert { .. })));
    }

    #[test]
    fn the_cursor_moves_a_context_at_a_time() {
        let (env, _origin) = registered();
        create(&env, "origin", "solo");
        let ctx = two_repo_context(&env, "one");
        let mut app = app(&env.cfg, TestMux::stub());
        // one (two rows) was touched last, so it lists first.
        assert_eq!(app.selected_context(), Some(ctx));

        app.key(KeyCode::Char('j'));
        assert_eq!(app.contexts.selected_key(), Some("solo"));
        app.key(KeyCode::Char('j'));
        assert_eq!(app.contexts.selected_key(), Some("solo"));
        app.key(KeyCode::Char('k'));
        assert_eq!(app.contexts.selected_key(), Some("one"));
        app.key(KeyCode::Char('G'));
        assert_eq!(app.contexts.selected_key(), Some("solo"));
    }

    #[test]
    fn every_row_of_the_cursor_s_context_is_highlighted() {
        let (env, _origin) = registered();
        two_repo_context(&env, "one");
        let mut app = app(&env.cfg, TestMux::stub());
        app.drain_idle();

        assert!(app.contexts.in_cursor_group(0) && app.contexts.in_cursor_group(1));
        let buffer = render_buffer(&mut app);
        let selection = theme_color(&env.cfg.theme.selection);
        let highlighted = (0..buffer.area.height)
            .filter(|y| buffer[(2, *y)].bg == selection)
            .count();
        assert_eq!(highlighted, 2);
    }

    #[test]
    fn o_opens_the_pr_of_every_checkout() {
        let (env, _origin) = registered();
        two_repo_context(&env, "one");
        let log = env.root().join("gh-cwd");
        let _gh = env.fake_cli("gh", &format!("pwd >> {}", log.display()));
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('o'));
        app.drain_idle();

        let seen = std::fs::read_to_string(&log).unwrap();
        assert!(
            seen.contains("/one/origin") && seen.contains("/one/tool"),
            "{seen}"
        );
    }

    #[test]
    fn a_shared_status_column_fills_every_row_of_its_context() {
        let (env, _origin) = registered();
        let ctx = two_repo_context(&env, "one");
        std::fs::write(status::agent_status_file(&ctx.path), "blocked\n").unwrap();
        let mut cfg = env.cfg.clone();
        cfg.status = vec![crate::config::StatusColumn {
            name: "agent".to_string(),
            command: None,
            builtin: Some("agent".to_string()),
            interval: None,
        }];
        let mut app = app(&cfg, TestMux::stub());
        app.drain_idle();

        for row in &app.contexts.rows {
            assert_eq!(row.cells[STATUS_COLUMN + 1].text, "blocked");
        }
        // Shown on the first row only: the value is the same for all rows.
        assert_eq!(render(&mut app).matches("blocked").count(), 1);
    }

    #[test]
    fn o_uses_the_forge_from_the_remote() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        crate::testutil::git(
            &[
                "remote",
                "set-url",
                "origin",
                "git@gitlab.com:jane/tool.git",
            ],
            &ctx.checkouts[0].path,
        );
        let log = env.root().join("glab-args");
        let _glab = env.fake_cli("glab", &format!("echo \"$@\" > {}", log.display()));
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('o'));
        app.drain_idle();

        assert_eq!(
            std::fs::read_to_string(&log).unwrap().trim(),
            "mr view --web"
        );
    }

    #[test]
    fn archive_key_archives_without_a_prompt() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('d'));
        app.drain_idle();

        assert!(contexts::find_archived(&env.cfg, "one").is_ok());
    }

    #[test]
    fn archived_panel_shows_how_long_ago_it_was_archived() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        contexts::archive_context(&env.cfg, &ctx).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        let text = render(&mut app);

        assert!(text.contains("ARCHIVED"));
        assert!(text.contains("Just now"));
    }

    #[test]
    fn the_archived_cell_keeps_up_with_the_clock_between_refreshes() {
        let (env, _origin) = registered();
        let archived = contexts::archive_context(&env.cfg, &create(&env, "origin", "one")).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());
        let stamp = contexts::archived_at(&archived).unwrap();
        let cell = &mut app.archived.rows[0].cells[2];
        assert_eq!(*cell, CellValue::since(stamp));
        *cell = CellValue::since(stamp - Duration::from_secs(60 * 60));

        let text = render(&mut app);

        assert!(text.contains("1 hour ago"), "{text}");
    }

    #[test]
    fn delete_key_asks_for_confirmation() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        contexts::archive_context(&env.cfg, &ctx).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Archived;
        app.key(KeyCode::Char('d'));
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        app.key(KeyCode::Esc);
        app.drain_idle();

        assert!(contexts::find_archived(&env.cfg, "one").is_ok());
    }

    #[test]
    fn shift_delete_key_on_contexts_asks_for_confirmation() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('D'));
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        app.key(KeyCode::Esc);
        app.drain_idle();

        assert!(contexts::find_context(&env.cfg, "one").is_ok());
    }

    #[test]
    fn confirming_delete_removes_the_checkout() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('D'));
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert!(!ctx.path.exists());
        assert!(contexts::find_context(&env.cfg, "one").is_err());
    }

    /// Open the name prompt and submit `name` in place of the pre-fill.
    fn submit_new_name(app: &mut CtxTui, name: &str) {
        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        app.key(KeyCode::Backspace);
        for c in name.chars() {
            app.key(KeyCode::Char(c));
        }
        app.key(KeyCode::Enter);
    }

    #[test]
    fn opening_the_name_prompt_refreshes_the_mirror() {
        let (env, origin) = registered();
        commit_file(&origin, "new.txt", "x\n");
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        app.drain_idle();

        let mirror = repos::repo_path(&env.cfg, "origin");
        assert_eq!(
            crate::testutil::git(&["rev-parse", "main"], &mirror),
            crate::testutil::git(&["rev-parse", "main"], &origin)
        );
        let refresh = app
            .prefetch
            .get("origin")
            .expect("the refresh is kept for the create");
        assert!(refresh.wait().is_ok());
    }

    #[test]
    fn a_pending_refresh_is_reused_by_the_next_prompt() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());
        app.drain_idle();
        let pending = repos::Refresh::default();
        app.prefetch.insert("origin".to_string(), pending.clone());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);

        assert_eq!(app.workers, 0, "no second fetch may start");
        let refresh = &app.prefetch["origin"];
        assert!(refresh.is_pending());
        // Unblock any waiter before the app is dropped.
        pending.finish(Ok(()));
    }

    #[test]
    fn a_failed_refresh_fails_the_create() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());
        let refresh = repos::Refresh::default();
        app.prefetch.insert("origin".to_string(), refresh.clone());

        // The prompt reuses the pending refresh, which then fails mid-typing.
        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        refresh.finish(crate::errors::msg("fetch failed"));
        app.keys(&[KeyCode::Backspace, KeyCode::Char('o'), KeyCode::Enter]);
        app.drain_idle();

        assert!(
            matches!(&app.modal, Some(Modal::Alert { message }) if message == "fetch failed"),
            "the refresh error must reach the user"
        );
        assert!(contexts::find_context(&env.cfg, "o").is_err());
    }

    #[test]
    fn new_with_a_taken_name_asks_before_overwriting() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let marker = ctx.path.join("marker");
        std::fs::write(&marker, "").unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        submit_new_name(&mut app, "one");
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        app.key(KeyCode::Esc);
        app.drain_idle();

        assert!(marker.exists(), "cancelling must keep the old checkout");
    }

    #[test]
    fn overwriting_a_live_context_recreates_it_fresh() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let marker = ctx.path.join("marker");
        std::fs::write(&marker, "").unwrap();
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        submit_new_name(&mut app, "one");
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert!(!marker.exists(), "the old checkout must be deleted");
        assert!(contexts::find_context(&env.cfg, "one").is_ok());
        assert!(
            mux.calls()
                .contains(&("kill".to_string(), "one".to_string()))
        );
        assert!(
            mux.calls()
                .contains(&("open".to_string(), "one".to_string()))
        );
    }

    #[test]
    fn space_on_an_archived_context_unarchives_and_opens_it() {
        let (env, _origin) = registered();
        contexts::archive_context(&env.cfg, &create(&env, "origin", "one")).unwrap();
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        app.panel = Panel::Archived;
        app.key(KeyCode::Char(' '));
        app.drain_idle();

        assert!(contexts::find_context(&env.cfg, "one").is_ok());
        assert_eq!(mux.calls(), [("open".to_string(), "one".to_string())]);
    }

    #[test]
    fn overwriting_an_archived_name_deletes_the_archive() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        contexts::archive_context(&env.cfg, &ctx).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        submit_new_name(&mut app, "one");
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert!(contexts::find_archived(&env.cfg, "one").is_err());
        assert!(contexts::find_context(&env.cfg, "one").is_ok());
    }

    #[test]
    fn p_prunes_old_archived_contexts_after_confirming() {
        let (env, _origin) = registered();
        let old = contexts::archive_context(&env.cfg, &create(&env, "origin", "old")).unwrap();
        let fresh = contexts::archive_context(&env.cfg, &create(&env, "origin", "fresh")).unwrap();
        contexts::backdate_archived(&old, Duration::from_secs(31 * 86_400));
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Archived;
        app.key(KeyCode::Char('p'));
        match &app.modal {
            Some(Modal::Confirm { message, .. }) => {
                assert!(message.contains("1 archived context(s) older than 30 day(s)"));
            }
            _ => panic!("expected a confirm"),
        }
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert_eq!(contexts::list_archived(&env.cfg), vec![fresh]);
        assert_eq!(app.archived.selected_key(), Some("fresh"));
    }

    #[test]
    fn p_archives_stale_contexts_after_confirming() {
        let (env, _origin) = registered();
        let stale = create(&env, "origin", "stale");
        let current = create(&env, "origin", "current");
        create(&env, "origin", "fresh");
        contexts::backdate_touch(&stale, Duration::from_secs(2 * 86_400));
        contexts::backdate_touch(&current, Duration::from_secs(2 * 86_400));
        let mux = TestMux::recording(Some("current"));
        let mut app = app(&env.cfg, mux.clone());

        app.key(KeyCode::Char('p'));
        match &app.modal {
            Some(Modal::Confirm { message, .. }) => {
                assert!(message.contains("Archive 1 stale context(s)?"), "{message}");
            }
            _ => panic!("expected a confirm"),
        }
        app.key(KeyCode::Enter);
        app.drain_idle();

        let live: Vec<_> = contexts::list_contexts(&env.cfg)
            .iter()
            .map(|ctx| ctx.name.clone())
            .collect();
        assert_eq!(live, ["fresh", "current"]);
        assert!(contexts::find_archived(&env.cfg, "stale").is_ok());
        assert_eq!(mux.calls(), [("kill".to_string(), "stale".to_string())]);
    }

    #[test]
    fn p_archives_past_a_failure_and_names_it() {
        let (env, _origin) = registered();
        let stale = create(&env, "origin", "stale");
        let clash = create(&env, "origin", "clash");
        contexts::backdate_touch(&stale, Duration::from_secs(2 * 86_400));
        contexts::backdate_touch(&clash, Duration::from_secs(2 * 86_400));
        // An archive already holding the name makes archiving fail.
        std::fs::create_dir_all(contexts::archive_path(&env.cfg, "clash")).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('p'));
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert!(contexts::find_archived(&env.cfg, "stale").is_ok());
        assert!(contexts::find_context(&env.cfg, "clash").is_ok());
        match &app.modal {
            Some(Modal::Alert { message }) => {
                assert!(message.starts_with("clash: "), "{message}");
            }
            _ => panic!("expected an alert"),
        }
    }

    #[test]
    fn p_does_nothing_without_stale_contexts() {
        let (env, _origin) = registered();
        create(&env, "origin", "fresh");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('p'));

        assert!(app.modal.is_none());
    }

    #[test]
    fn p_does_nothing_when_no_archive_is_old_enough() {
        let (env, _origin) = registered();
        contexts::archive_context(&env.cfg, &create(&env, "origin", "fresh")).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Archived;
        app.key(KeyCode::Char('p'));

        assert!(app.modal.is_none());
    }

    /// Open the rename prompt, clear the old name, and submit `name`.
    fn submit_rename(app: &mut CtxTui, name: &str) {
        app.key(KeyCode::Char('r'));
        // ctrl+u: the cursor sits at the end, so this clears the whole field.
        app.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        for c in name.chars() {
            app.key(KeyCode::Char(c));
        }
        app.key(KeyCode::Enter);
    }

    #[test]
    fn rename_prompt_prefills_the_current_name() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('r'));

        match &app.modal {
            Some(Modal::Prompt { title, input, .. }) => {
                assert_eq!(title, "Rename one");
                assert_eq!(input.value(), "one");
                assert_eq!(input.cursor(), 3, "the cursor must sit at the end");
            }
            _ => panic!("expected the rename prompt"),
        }
    }

    #[test]
    fn typing_in_the_rename_prompt_edits_the_old_name() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[
            KeyCode::Char('r'),
            KeyCode::Char('-'),
            KeyCode::Char('2'),
            KeyCode::Enter,
        ]);
        app.drain_idle();

        assert!(contexts::find_context(&env.cfg, "one-2").is_ok());
    }

    #[test]
    fn renaming_moves_the_context_and_kills_its_session() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        submit_rename(&mut app, "two");
        app.drain_idle();

        assert!(!ctx.path.exists());
        let renamed = contexts::find_context(&env.cfg, "two").unwrap();
        assert_eq!(checkout::current_branch(&renamed.checkouts[0].path), "one");
        assert_eq!(mux.calls(), [("kill".to_string(), "one".to_string())]);
        assert_eq!(app.contexts.selected_key(), Some("two"));
        assert!(app.busy.is_empty());
    }

    #[test]
    fn renaming_the_current_context_switches_away_then_kills() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let mux = TestMux::recording(Some("one"));
        let mut app = app(&env.cfg, mux.clone());
        app.key(KeyCode::Char('k'));
        assert_eq!(app.contexts.selected_key(), Some("one"));

        submit_rename(&mut app, "three");
        app.drain_idle();

        assert_eq!(
            mux.calls(),
            [
                ("open".to_string(), "two".to_string()),
                ("kill".to_string(), "one".to_string()),
            ]
        );
        assert_eq!(
            mux.state.lock().unwrap().path_present_at_kill,
            Some(false),
            "the move must come before the kill"
        );
        assert!(contexts::find_context(&env.cfg, "three").is_ok());
    }

    #[test]
    fn renaming_an_archived_context_keeps_it_archived() {
        let (env, _origin) = registered();
        contexts::archive_context(&env.cfg, &create(&env, "origin", "one")).unwrap();
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Archived;
        submit_rename(&mut app, "two");
        app.drain_idle();

        assert!(contexts::find_archived(&env.cfg, "two").is_ok());
        assert!(contexts::list_contexts(&env.cfg).is_empty());
        assert_eq!(app.archived.selected_key(), Some("two"));
    }

    #[test]
    fn accepting_the_prefilled_name_renames_nothing() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('r'));
        app.key(KeyCode::Enter);
        app.drain_idle();

        assert!(app.modal.is_none());
        assert!(app.busy.is_empty());
        assert!(ctx.path.exists());
    }

    #[test]
    fn renaming_onto_a_taken_name_alerts() {
        let (env, _origin) = registered();
        // Latest creation lists first.
        for name in ["two", "one"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());
        assert_eq!(app.contexts.selected_key(), Some("one"));

        submit_rename(&mut app, "two");
        app.drain_idle();

        assert!(
            matches!(&app.modal, Some(Modal::Alert { message }) if message.contains("already used")),
            "the clash must reach the user"
        );
        assert!(contexts::find_context(&env.cfg, "one").is_ok());
    }

    #[test]
    fn rename_key_is_inert_on_the_repos_panel() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Repos;
        app.key(KeyCode::Char('r'));

        assert!(
            app.modal.is_none(),
            "r must not reload or prompt off the context panels"
        );
    }

    #[test]
    fn startup_sweeps_interrupted_deletions() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        let leftover = ctx.path.with_file_name("one.deleting");
        std::fs::rename(&ctx.path, &leftover).unwrap();

        let mut app = app(&env.cfg, TestMux::stub());
        app.drain_idle();

        assert!(!leftover.exists());
    }

    #[test]
    fn add_repo_key_is_local_to_the_repos_panel() {
        // `a` opens the add-repo prompt only while the repos panel is focused.
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('a'));
        assert!(app.modal.is_none(), "a must be inert off the repos panel");

        app.panel = Panel::Repos;
        app.key(KeyCode::Char('a'));
        assert!(matches!(app.modal, Some(Modal::Prompt { .. })));
    }

    /// Open the add-repo prompt and submit `url`.
    /// Open the add-repo prompt, submit `url`, and accept the derived name.
    fn submit_add_repo(app: &mut CtxTui, url: &str) {
        app.panel = Panel::Repos;
        app.key(KeyCode::Char('a'));
        type_and_enter(app, url);
        app.key(KeyCode::Enter);
    }

    #[test]
    fn add_repo_prompts_for_a_name_prefilled_from_the_url() {
        let (env, origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());
        app.panel = Panel::Repos;
        app.key(KeyCode::Char('a'));

        type_and_enter(&mut app, &origin.to_string_lossy());

        match &app.modal {
            Some(Modal::Prompt { title, input, .. }) => {
                assert_eq!(title, "Repo name");
                assert_eq!(input.value(), "origin");
            }
            _ => panic!("expected the name prompt"),
        }
        // Typing replaces the pre-fill, and the repo registers under the typed name.
        type_and_enter(&mut app, "mine");
        app.drain_idle();
        assert_eq!(repos::repo_names(&env.cfg), ["mine", "origin"]);
    }

    fn type_and_enter(app: &mut CtxTui, text: &str) {
        for c in text.chars() {
            app.key(KeyCode::Char(c));
        }
        app.key(KeyCode::Enter);
    }

    fn prompt_title(app: &CtxTui) -> Option<String> {
        match &app.modal {
            Some(Modal::Prompt { title, .. }) => Some(title.clone()),
            _ => None,
        }
    }

    #[test]
    fn add_repo_asks_for_the_password_an_https_clone_needs() {
        let env = test_env();
        let origin = env.origin();
        let _git = env.https_git(&origin);
        let mut app = app(&env.cfg, TestMux::stub());

        submit_add_repo(&mut app, "https://git@example.com/proj");
        assert!(app.drain_until(|app| prompt_title(app).is_some()));
        assert_eq!(
            prompt_title(&app).unwrap(),
            "Password for https://git@example.com/proj"
        );
        type_and_enter(&mut app, "s3cret");
        app.drain_idle();

        assert!(app.modal.is_none(), "no alert on success");
        assert_eq!(repos::repo_names(&env.cfg), ["proj"]);
    }

    #[test]
    fn add_repo_reports_an_https_url_without_a_user() {
        let env = test_env();
        let origin = env.origin();
        let _git = env.https_git(&origin);
        let mut app = app(&env.cfg, TestMux::stub());

        submit_add_repo(&mut app, "https://example.com/proj");
        app.drain_idle();

        assert!(
            matches!(&app.modal, Some(Modal::Alert { message }) if message.contains("terminal prompts disabled")),
            "git's error must surface as an alert"
        );
        assert_eq!(repos::repo_names(&env.cfg), Vec::<String>::new());
    }

    #[test]
    fn the_password_prompt_masks_its_input() {
        let env = test_env();
        let mut app = app(&env.cfg, TestMux::stub());
        app.password_prompt(
            "https://git@example.com/proj".to_string(),
            "proj".to_string(),
        );
        for c in "s3cret".chars() {
            app.key(KeyCode::Char(c));
        }

        let text = render(&mut app);

        assert!(!text.contains("s3cret"), "{text}");
        assert!(text.contains("******"), "{text}");
    }

    #[test]
    fn the_repos_panel_hides_passwords() {
        let env = test_env();
        let origin = env.origin();
        let _git = env.https_git(&origin);
        let mut app = app(&env.cfg, TestMux::stub());

        submit_add_repo(&mut app, "https://git:s3cret@example.com/proj");
        app.drain_idle();

        let text = render(&mut app);
        assert!(!text.contains("s3cret"), "{text}");
    }

    #[test]
    fn archiving_the_current_context_switches_away_then_kills() {
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let ctx = contexts::find_context(&env.cfg, "one").unwrap();
        let mux = TestMux::recording(Some("one"));
        let mut app = app(&env.cfg, mux.clone());

        app.teardown_worker(ctx, Teardown::Archive);
        app.drain_idle();

        assert_eq!(
            mux.calls(),
            [
                ("open".to_string(), "two".to_string()),
                ("kill".to_string(), "one".to_string()),
            ]
        );
        // Killing our own session ends the process, so the move must have
        // landed by the time the kill happens.
        assert_eq!(
            mux.state.lock().unwrap().path_present_at_kill,
            Some(false),
            "the move must come before the kill"
        );
        assert!(contexts::find_archived(&env.cfg, "one").is_ok());
    }

    #[test]
    fn archiving_kills_the_session_even_when_the_move_fails() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");
        // An occupied archive path fails the move before anything happens.
        std::fs::create_dir_all(env.cfg.archive_dir.join("one")).unwrap();
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        app.teardown_worker(ctx.clone(), Teardown::Archive);
        app.drain_idle();

        assert_eq!(mux.calls(), [("kill".to_string(), "one".to_string())]);
        assert!(ctx.path.exists());
    }

    #[test]
    fn archiving_the_current_context_leaves_no_stale_busy_state() {
        // A TUI in a tmux popup outlives its session's kill; it must repaint.
        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let ctx = contexts::find_context(&env.cfg, "one").unwrap();
        let mut app = app(&env.cfg, TestMux::recording(Some("one")));

        app.start_busy(Panel::Contexts);
        app.teardown_worker(ctx, Teardown::Archive);
        app.drain_idle();

        assert!(
            app.busy.is_empty(),
            "the panel stayed dimmed after the archive"
        );
        assert_eq!(app.contexts.row_count(), 1);
    }

    #[test]
    fn enter_applies_the_filter_for_browsing() {
        let (env, _origin) = registered();
        for name in ["alpha", "beta", "beth"] {
            create(&env, "origin", name);
        }
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b'), KeyCode::Char('t')]);
        assert_eq!(app.contexts.row_count(), 2, "only fuzzy matches may remain");
        app.key(KeyCode::Enter);
        assert!(mux.calls().is_empty(), "submitting must not open");
        assert_eq!(app.contexts.row_count(), 2, "the filter must stay applied");

        app.keys(&[KeyCode::Char('j'), KeyCode::Enter]);
        let second = app.contexts.selected_key().unwrap().to_string();
        assert!(mux.calls().contains(&("open".to_string(), second)));

        app.key(KeyCode::Esc);
        assert_eq!(app.contexts.row_count(), 3);
        assert!(app.filter.is_none());
    }

    #[test]
    fn slash_edits_an_applied_filter() {
        let (env, _origin) = registered();
        for name in ["alpha", "beta"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('a'), KeyCode::Enter]);
        assert_eq!(app.contexts.row_count(), 2);
        app.keys(&[KeyCode::Char('/'), KeyCode::Char('l')]);
        assert_eq!(app.contexts.row_count(), 1);
        assert_eq!(app.contexts.selected_key(), Some("alpha"));
    }

    #[test]
    fn leaving_the_filtered_panel_clears_the_filter() {
        let (env, _origin) = registered();
        for name in ["alpha", "beta"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b'), KeyCode::Enter]);
        app.key(KeyCode::Char('2'));
        assert!(app.filter.is_none());
        assert_eq!(app.contexts.row_count(), 2);
        assert_eq!(app.panel, Panel::Repos);
    }

    #[test]
    fn escape_clears_the_filter() {
        let (env, _origin) = registered();
        for name in ["alpha", "beta"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b')]);
        assert_eq!(app.contexts.row_count(), 1);
        app.key(KeyCode::Esc);
        assert_eq!(app.contexts.row_count(), 2);
        assert_eq!(app.panel, Panel::Contexts);
    }

    #[test]
    fn enter_with_no_matches_keeps_filtering() {
        let (env, _origin) = registered();
        create(&env, "origin", "alpha");
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('z')]);
        assert_eq!(app.contexts.row_count(), 0);
        app.key(KeyCode::Enter);

        assert!(mux.calls().is_empty());
        assert_eq!(app.contexts.row_count(), 0, "the filter must stay active");
        assert!(app.filter.is_some());
    }

    #[test]
    fn filter_matches_the_repo_too() {
        let (env, _origin) = registered();
        let other = env.make_origin("other", false);
        repos::add_repo(&env.cfg, &other.to_string_lossy(), None).unwrap();
        create(&env, "origin", "alpha");
        create(&env, "other", "beta");
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[
            KeyCode::Char('/'),
            KeyCode::Char('o'),
            KeyCode::Char('t'),
            KeyCode::Char('h'),
        ]);

        assert_eq!(app.contexts.row_count(), 1);
        assert_eq!(app.contexts.selected_key(), Some("beta"));
    }

    #[test]
    fn filter_is_panel_scoped() {
        let (env, _origin) = registered();
        let other = env.make_origin("other", false);
        repos::add_repo(&env.cfg, &other.to_string_lossy(), None).unwrap();
        create(&env, "origin", "alpha");
        let mut app = app(&env.cfg, TestMux::stub());

        app.panel = Panel::Repos;
        app.keys(&[KeyCode::Char('/'), KeyCode::Char('x')]);
        assert_eq!(app.repos.row_count(), 0);
        assert_eq!(
            app.contexts.row_count(),
            1,
            "other panels must keep their rows"
        );
        app.key(KeyCode::Esc);
        assert_eq!(app.repos.row_count(), 2);
        assert_eq!(app.panel, Panel::Repos);
    }

    #[test]
    fn enter_on_an_empty_filter_dismisses_it() {
        let (env, _origin) = registered();
        create(&env, "origin", "alpha");
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());

        app.keys(&[KeyCode::Char('/'), KeyCode::Enter]);
        assert!(app.filter.is_none());
        assert!(mux.calls().is_empty());
    }

    #[test]
    fn a_reload_keeps_the_filter() {
        let (env, _origin) = registered();
        for name in ["alpha", "beta", "beth"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b'), KeyCode::Enter]);
        app.key(KeyCode::Char('j'));
        let selected = app.contexts.selected_key().unwrap().to_string();
        create(&env, "origin", "bolt");
        app.key(KeyCode::Char('R'));

        assert_eq!(app.contexts.row_count(), 3, "the new match must show");
        assert_eq!(app.contexts.selected_key(), Some(selected.as_str()));
        app.key(KeyCode::Esc);
        assert_eq!(app.contexts.row_count(), 4);
    }

    #[test]
    fn statuses_landing_while_filtered_survive_the_dismiss() {
        let (env, _origin) = registered();
        for name in ["alpha", "beta"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b')]);
        for key in ["alpha", "beta"] {
            app.handle(Event::Cell {
                key: key.to_string(),
                column: 0,
                cell: CellValue::plain("landed"),
            });
        }
        app.key(KeyCode::Esc);

        for row in &app.contexts.rows {
            assert_eq!(row.cells[3].text, "landed", "{} lost its status", row.key);
        }
    }

    #[test]
    fn clicking_another_panel_clears_the_filter() {
        use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

        let (env, _origin) = registered();
        for name in ["alpha", "beta"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());
        render(&mut app);

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b')]);
        let area = app.areas[&Panel::Repos];
        app.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y + 2,
            modifiers: KeyModifiers::NONE,
        }));

        assert!(app.filter.is_none());
        assert_eq!(app.contexts.row_count(), 2);
        assert_eq!(app.panel, Panel::Repos);
    }

    #[test]
    fn clicking_the_filtered_panel_submits_the_filter() {
        use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

        let (env, _origin) = registered();
        for name in ["alpha", "beta", "beth"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());
        render(&mut app);
        let click = |area: Rect, row: u16| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: area.x + 2,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('b')]);
        let footer = app.areas[&Panel::Contexts].y + 100;
        app.handle(click(app.areas[&Panel::Contexts], footer));
        assert!(
            app.filter_editing(),
            "a click outside the panel must not submit"
        );

        let area = app.areas[&Panel::Contexts];
        app.handle(click(area, area.y + 3));
        assert!(!app.filter_editing());
        assert_eq!(app.contexts.cursor, 1, "the click must keep its row");
        assert_eq!(app.contexts.row_count(), 2);
    }

    #[test]
    fn the_ui_stays_responsive_while_statuses_fetch() {
        // A slow status provider must not stall the event loop.
        let (env, _origin) = registered();
        let cfg = slow_status_cfg(&env);
        for name in ["one", "two"] {
            contexts::create_context(&cfg, "origin", name, None).unwrap();
        }
        let mut app = app(&cfg, TestMux::stub());

        // The fetch is in flight; input must land immediately regardless.
        let start = Instant::now();
        app.key(KeyCode::Down);
        assert_eq!(app.contexts.cursor, 1);
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "input handling stalled behind the status fetch"
        );
        assert!(
            app.drain_until(|app| app.slow_cells() == ["hi", "hi"]),
            "statuses never arrived"
        );
    }

    #[test]
    fn typing_in_the_filter_reselects_the_top_match() {
        let (env, _origin) = registered();
        for name in ["match-one", "match-two", "other"] {
            create(&env, "origin", name);
        }
        let mux = TestMux::recording(None);
        let mut app = app(&env.cfg, mux.clone());
        app.key(KeyCode::Down);
        assert_eq!(
            app.contexts.cursor, 1,
            "precondition: cursor off the top row"
        );

        app.keys(&[KeyCode::Char('/'), KeyCode::Char('m'), KeyCode::Char('a')]);

        assert_eq!(app.contexts.row_count(), 2);
        assert_eq!(
            app.contexts.cursor, 0,
            "each keystroke must reselect the top match"
        );
        let top = app.contexts.selected_key().unwrap().to_string();
        app.keys(&[KeyCode::Enter, KeyCode::Enter]);
        assert!(mux.calls().contains(&("open".to_string(), top)));
    }

    #[test]
    fn alerts_wait_for_an_open_prompt() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());
        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        assert!(matches!(app.modal, Some(Modal::Prompt { .. })));

        app.handle(Event::Worker(WorkerDone {
            alert: Some("boom".to_string()),
            finished: true,
            ..WorkerDone::default()
        }));

        assert!(
            matches!(app.modal, Some(Modal::Prompt { .. })),
            "a worker alert must not clobber the prompt"
        );
        app.key(KeyCode::Esc);
        match &app.modal {
            Some(Modal::Alert { message }) => assert_eq!(message, "boom"),
            other => panic!("expected the queued alert, got {:?}", other.is_some()),
        }
    }

    #[test]
    fn backspace_clears_the_prefilled_name_whole() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        app.key(KeyCode::Backspace);

        match &app.modal {
            Some(Modal::Prompt { input, .. }) => {
                assert_eq!(
                    input.value(),
                    "",
                    "backspace must delete the selected pre-fill"
                )
            }
            _ => panic!("expected the name prompt"),
        }
    }

    #[test]
    fn control_chords_do_not_wipe_the_prefilled_name() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.keys(&[KeyCode::Char('n'), KeyCode::Enter]);
        let before = match &app.modal {
            Some(Modal::Prompt { input, .. }) => input.value().to_string(),
            _ => panic!("expected the name prompt"),
        };
        app.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
        )));

        match &app.modal {
            Some(Modal::Prompt { input, .. }) => assert_eq!(input.value(), before),
            _ => panic!("expected the name prompt"),
        }
    }

    #[test]
    fn polling_only_runs_with_status_columns() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");

        // Without status columns nothing polls in the background.
        let mut app = app(&env.cfg, TestMux::stub());
        app.drain_idle();
        app.poll_at = vec![Instant::now() - Duration::from_secs(60)];
        app.handle(Event::Tick);
        assert!(app.fetching.is_empty(), "a bare listing must not poll");

        // With one, the elapsed deadline refreshes its column.
        let cfg = slow_status_cfg(&env);
        let mut app = crate::tui::CtxTui::new(cfg, TestMux::stub(), false);
        app.mount();
        app.drain_idle();
        app.poll_at = vec![Instant::now() - Duration::from_secs(60); 2];
        app.handle(Event::Tick);
        assert!(!app.fetching.is_empty(), "an elapsed deadline must poll");
        app.drain_idle();
    }

    #[test]
    fn q_and_shift_r_stay_live_under_popups() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('?'));
        app.key(KeyCode::Char('R'));
        assert!(
            matches!(app.modal, Some(Modal::Help { .. })),
            "R must keep the popup"
        );

        app.key(KeyCode::Char('q'));
        assert!(app.quit, "q must quit under a popup");
    }

    #[test]
    fn page_keys_move_by_a_page() {
        let (env, _origin) = registered();
        for name in ["one", "two", "three"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());
        app.contexts.page = 2;

        app.key(KeyCode::PageDown);
        assert_eq!(app.contexts.cursor, 2);
        app.key(KeyCode::PageUp);
        assert_eq!(app.contexts.cursor, 0);
        app.key(KeyCode::End);
        assert_eq!(app.contexts.cursor, 2);
        app.key(KeyCode::Home);
        assert_eq!(app.contexts.cursor, 0);
    }

    #[test]
    fn clicks_below_the_rows_leave_the_selection_alone() {
        use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

        let (env, _origin) = registered();
        for name in ["one", "two"] {
            create(&env, "origin", name);
        }
        let mut app = app(&env.cfg, TestMux::stub());
        render(&mut app); // record the panel areas for hit-testing

        let area = app.areas[&Panel::Contexts];
        let blank_row = area.y + 2 + app.contexts.row_count() as u16 + 3;
        app.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: blank_row,
            modifiers: KeyModifiers::NONE,
        }));

        assert_eq!(
            app.panel,
            Panel::Contexts,
            "the click still focuses the panel"
        );
        assert_eq!(
            app.contexts.cursor, 0,
            "blank space must not move the cursor"
        );
    }

    #[test]
    fn wrapped_lines_wrap_by_display_width() {
        let wide = "あ".repeat(20); // each character is two columns wide

        let lines = wrapped_lines(&wide, 10);

        assert_eq!(lines.len(), 4, "twenty double-width chars at width 10");
    }

    #[test]
    fn footer_and_titles_render() {
        let (env, _origin) = registered();
        create(&env, "origin", "one");
        let mut app = app(&env.cfg, TestMux::stub());

        let text = render(&mut app);

        assert!(text.contains("[1] Contexts"));
        assert!(text.contains("[2] Repos"));
        assert!(text.contains("[3] Archived"));
        assert!(text.contains("NAME"));
        assert!(text.contains("one"));
        assert!(text.contains("Open PR"));
        assert!(text.contains(concat!("v", env!("CARGO_PKG_VERSION"))));
        assert!(!text.contains("available"));
    }

    #[test]
    fn a_known_newer_release_marks_the_version_line() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.handle(Event::Update("9.9.9".to_string()));
        let text = render(&mut app);

        assert!(text.contains(concat!(
            "v",
            env!("CARGO_PKG_VERSION"),
            " (v9.9.9 available)"
        )));
    }

    #[test]
    fn help_screen_lists_the_panel_bindings() {
        let (env, _origin) = registered();
        let mut app = app(&env.cfg, TestMux::stub());

        app.key(KeyCode::Char('?'));
        let text = render(&mut app);

        assert!(text.contains("Keybindings (contexts)"));
        assert!(text.contains("open the context's PRs in the browser"));
        assert!(text.contains("rename context"));
        app.key(KeyCode::Esc);
        assert!(app.modal.is_none());
    }
}
