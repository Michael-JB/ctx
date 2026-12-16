#[cfg(test)]
pub mod fake;
pub mod tmux;
pub mod zellij;

use crate::multiplexer::{Multiplexer, MultiplexerKind};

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
