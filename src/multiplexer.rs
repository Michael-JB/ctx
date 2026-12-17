use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    Row,    // panes side by side
    Column, // panes stacked
}

/// A pane to run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pane {
    /// None runs the user's shell.
    pub command: Option<String>,
    pub focus: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    pub direction: SplitDirection,
    pub panes: Vec<Panes>,
}

/// The panes of a session and how they are arranged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Panes {
    Pane(Pane),
    Split(Split),
}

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
    pub panes: Panes,
    /// A directory for the files the multiplexer writes to run the
    /// session. It need not exist yet.
    pub scratch: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct MultiplexerError(pub String);

/// Runs sessions.
pub trait Multiplexer: Send + Sync {
    /// Whether open() returns control instead of taking over the terminal.
    fn can_open_in_place(&self) -> bool;

    /// Whether the multiplexer knows a session with this key: a running
    /// one, or one that ended and that it still keeps.
    fn exists(&self, key: &str) -> bool;

    /// Whether the session with this key is running.
    fn is_running(&self, key: &str) -> bool;

    /// Which of these keys names the session this process runs inside.
    fn current(&self, keys: &[String]) -> Option<usize>;

    /// Create the session without attaching, unless it is running.
    fn create(&self, session: &Session) -> Result<(), MultiplexerError>;

    /// Create the session unless it is running, then attach to it.
    fn open(&self, session: &Session) -> Result<(), MultiplexerError>;

    /// End the session with this key.
    fn kill(&self, key: &str) -> Result<(), MultiplexerError>;
}

#[cfg(test)]
pub mod fixtures {
    use std::path::PathBuf;

    use super::{Panes, Session};

    /// A session for the context directory `/w/<key>`.
    pub fn session(key: &str, panes: Panes) -> Session {
        Session {
            key: key.to_string(),
            cwd: PathBuf::from("/w").join(key),
            env: vec![("CTX_ENV".to_string(), format!("/w/{key}/.ctx/env.sh"))],
            panes,
            scratch: tempfile::tempdir().unwrap().keep(),
        }
    }
}
