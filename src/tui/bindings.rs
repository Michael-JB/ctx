//! The keys that act on a panel's rows. The key handler, the footer and
//! the help all read this table.

use ratatui::crossterm::event::KeyCode;

use super::Panel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Open,
    OpenArchived,
    OpenPrs,
    AddRepos,
    Archive,
    Delete,
    ArchiveStale,
    Rename,
    New,
    AddRepo,
    ToggleDefaultRepo,
    Unarchive,
    EmptyArchive,
    Prune,
}

pub(super) struct Binding {
    pub keys: &'static [KeyCode],
    pub action: Action,
    /// Whether the action changes something, so it waits while the
    /// interface is busy.
    pub mutates: bool,
    /// The key and the label the footer shows.
    pub footer: (&'static str, &'static str),
    /// The keys and the description the help shows.
    pub help: (&'static str, &'static str),
}

const fn binding(
    keys: &'static [KeyCode],
    action: Action,
    footer: (&'static str, &'static str),
    help: (&'static str, &'static str),
) -> Binding {
    Binding {
        keys,
        action,
        mutates: true,
        footer,
        help,
    }
}

const SELECT: &[KeyCode] = &[KeyCode::Enter, KeyCode::Char(' ')];

const NEW: Binding = binding(
    &[KeyCode::Char('n')],
    Action::New,
    ("n", "New context"),
    ("n", "new context"),
);

const CONTEXTS: &[Binding] = &[
    binding(
        SELECT,
        Action::Open,
        ("space", "Open"),
        ("enter / space", "open context"),
    ),
    Binding {
        mutates: false,
        ..binding(
            &[KeyCode::Char('o')],
            Action::OpenPrs,
            ("o", "Open PRs"),
            ("o", "open the context's PRs in the browser"),
        )
    },
    binding(
        &[KeyCode::Char('a')],
        Action::AddRepos,
        ("a", "Add repos"),
        ("a", "add repos to context"),
    ),
    binding(
        &[KeyCode::Char('d')],
        Action::Archive,
        ("d", "Archive"),
        ("d", "archive context"),
    ),
    binding(
        &[KeyCode::Char('D')],
        Action::Delete,
        ("D", "Delete"),
        ("D", "permanently delete context"),
    ),
    binding(
        &[KeyCode::Char('p')],
        Action::ArchiveStale,
        ("p", "Archive stale"),
        ("p", "archive all stale (dimmed) contexts"),
    ),
    binding(
        &[KeyCode::Char('r')],
        Action::Rename,
        ("r", "Rename"),
        ("r", "rename context"),
    ),
    NEW,
];

const REPOS: &[Binding] = &[
    binding(
        &[KeyCode::Char('a')],
        Action::AddRepo,
        ("a", "Add repo"),
        ("a", "add repo"),
    ),
    binding(
        &[KeyCode::Char('*')],
        Action::ToggleDefaultRepo,
        ("*", "Toggle default"),
        ("*", "toggle as a default repo"),
    ),
    binding(
        &[KeyCode::Char('d')],
        Action::Delete,
        ("d", "Remove repo"),
        ("d", "remove repo"),
    ),
    NEW,
];

const ARCHIVED: &[Binding] = &[
    binding(
        SELECT,
        Action::OpenArchived,
        ("space", "Unarchive + open"),
        ("enter / space", "unarchive and open context"),
    ),
    binding(
        &[KeyCode::Char('u')],
        Action::Unarchive,
        ("u", "Unarchive"),
        ("u", "unarchive context"),
    ),
    binding(
        &[KeyCode::Char('d'), KeyCode::Char('D')],
        Action::Delete,
        ("d", "Delete"),
        ("d / D", "permanently delete context"),
    ),
    binding(
        &[KeyCode::Char('r')],
        Action::Rename,
        ("r", "Rename"),
        ("r", "rename context"),
    ),
    binding(
        &[KeyCode::Char('e')],
        Action::EmptyArchive,
        ("e", "Empty"),
        ("e", "empty the archive"),
    ),
    binding(
        &[KeyCode::Char('p')],
        Action::Prune,
        ("p", "Prune"),
        ("p", "prune old archived contexts"),
    ),
    NEW,
];

pub(super) fn panel_bindings(panel: Panel) -> &'static [Binding] {
    match panel {
        Panel::Contexts => CONTEXTS,
        Panel::Repos => REPOS,
        Panel::Archived => ARCHIVED,
    }
}
