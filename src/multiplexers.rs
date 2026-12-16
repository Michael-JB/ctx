#[cfg(test)]
pub mod fake;
pub mod tmux;
pub mod zellij;

use crate::multiplexer::{Multiplexer, MultiplexerError, MultiplexerKind};

/// A failed multiplexer subprocess, kept structured so callers can match
/// on the tool's own error text before folding it into a message.
#[derive(Debug)]
pub(crate) struct CmdError {
    pub argv: Vec<String>,
    pub stderr: String,
}

impl From<CmdError> for MultiplexerError {
    fn from(err: CmdError) -> MultiplexerError {
        let detail = err.stderr.trim();
        let message = format!("command failed ({})", err.argv.join(" "));
        MultiplexerError(if detail.is_empty() {
            message
        } else {
            format!("{message}: {detail}")
        })
    }
}

/// The backend of the given kind.
pub fn get_multiplexer(kind: MultiplexerKind) -> std::sync::Arc<dyn Multiplexer> {
    match kind {
        MultiplexerKind::Tmux => std::sync::Arc::new(tmux::TmuxMultiplexer),
        MultiplexerKind::Zellij => std::sync::Arc::new(zellij::ZellijMultiplexer),
    }
}

/// The session name for a key.
pub(crate) fn session_name(key: &str) -> String {
    // tmux and zellij forbid '.' and ':' in session names.
    format!("ctx--{key}").replace(['.', ':'], "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_name_replaces_forbidden_characters() {
        assert_eq!(session_name("a.b:c"), "ctx--a-b-c");
    }
}
