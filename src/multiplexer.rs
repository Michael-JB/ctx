use std::path::PathBuf;

use crate::layout::Node;

/// A session to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    /// Identifies the session. The multiplexer derives the session's name
    /// from it.
    pub key: String,
    /// The directory every pane starts in.
    pub cwd: PathBuf,
    /// Variables set for every pane.
    pub env: Vec<(String, String)>,
    /// The panes. Each pane has a command or runs the user's shell.
    pub layout: Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiplexerKind {
    Tmux,
    Zellij,
}

impl MultiplexerKind {
    const ALL: &[(&str, MultiplexerKind)] = &[
        ("tmux", MultiplexerKind::Tmux),
        ("zellij", MultiplexerKind::Zellij),
    ];

    pub fn parse(raw: &str) -> Option<MultiplexerKind> {
        Self::ALL
            .iter()
            .find(|(name, _)| *name == raw)
            .map(|(_, kind)| *kind)
    }

    pub fn names() -> String {
        Self::ALL
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct MultiplexerError(pub String);

/// Runs sessions. tmux and zellij implement it.
pub trait Multiplexer: Send + Sync {
    /// Whether open() returns control instead of taking over the terminal.
    fn can_open_in_place(&self) -> bool;

    /// Whether the session with this key exists.
    fn exists(&self, key: &str) -> bool;

    /// Whether this process runs inside the session with this key.
    fn is_current(&self, key: &str) -> bool;

    /// Create the session without attaching, if it does not exist.
    fn create(&self, session: &Session) -> Result<(), MultiplexerError>;

    /// Create the session if it does not exist, then attach to it.
    fn open(&self, session: &Session) -> Result<(), MultiplexerError>;

    /// End the session with this key.
    fn kill(&self, key: &str) -> Result<(), MultiplexerError>;
}

pub fn get_multiplexer(kind: MultiplexerKind) -> std::sync::Arc<dyn Multiplexer> {
    match kind {
        MultiplexerKind::Tmux => std::sync::Arc::new(crate::multiplexers::tmux::TmuxMultiplexer),
        MultiplexerKind::Zellij => {
            std::sync::Arc::new(crate::multiplexers::zellij::ZellijMultiplexer)
        }
    }
}
