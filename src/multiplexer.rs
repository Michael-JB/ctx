use std::collections::HashMap;

use crate::contexts::Context;
use crate::layout::Node;

/// The environment variables set for every pane in the session of `ctx`.
pub fn session_env(ctx: &Context) -> Vec<(String, String)> {
    let mut env = vec![(
        crate::envfile::SESSION_VARIABLE.to_string(),
        crate::envfile::context_file(&ctx.path)
            .to_string_lossy()
            .into_owned(),
    )];
    // ctx commands run inside the session must read the same config file
    // as this process.
    if let Ok(config) = std::env::var(crate::config::CONFIG_VARIABLE)
        && !config.is_empty()
    {
        env.push((crate::config::CONFIG_VARIABLE.to_string(), config));
    }
    env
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

/// An environment variable as the multiplexers see it: the test env first
/// under tests, the process env otherwise.
pub(crate) fn env_var(key: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(value) = crate::testutil::get_env(key) {
        return Some(value);
    }
    std::env::var(key).ok()
}

/// Python-style truthiness of an env var: set and non-empty.
pub(crate) fn env_truthy(key: &str) -> bool {
    env_var(key).is_some_and(|value| !value.is_empty())
}

pub trait Multiplexer: Send + Sync {
    /// Whether open() returns control instead of taking over the terminal.
    fn can_open_in_place(&self) -> bool;

    /// Whether a session for this context is running.
    fn exists(&self, ctx: &Context) -> bool;

    /// Whether this process runs inside the context's session.
    fn is_current(&self, ctx: &Context) -> bool;

    /// Create the context's session without attaching, if it doesn't exist.
    ///
    /// `values` has open()'s semantics.
    fn create(
        &self,
        ctx: &Context,
        values: Option<&HashMap<String, String>>,
    ) -> Result<(), MultiplexerError>;

    /// Create the context's session if needed, then attach to it.
    ///
    /// `values` feed the layout's builtin panes and only take effect when
    /// this call creates the session. Pass a mapping (possibly empty) when
    /// opening a freshly created context; None marks a recreated session,
    /// where builtins resume instead of starting anew.
    fn open(
        &self,
        ctx: &Context,
        values: Option<&HashMap<String, String>>,
    ) -> Result<(), MultiplexerError> {
        // Before, not after: a terminal-takeover attach only returns on detach.
        crate::contexts::touch(ctx);
        self.attach(ctx, values)
    }

    /// open() proper; the backend's part, without the bookkeeping.
    fn attach(
        &self,
        ctx: &Context,
        values: Option<&HashMap<String, String>>,
    ) -> Result<(), MultiplexerError>;

    /// Tear down the context's session.
    fn kill(&self, ctx: &Context) -> Result<(), MultiplexerError>;
}

pub fn get_multiplexer(kind: MultiplexerKind, layout: Node) -> std::sync::Arc<dyn Multiplexer> {
    match kind {
        MultiplexerKind::Tmux => {
            std::sync::Arc::new(crate::multiplexers::tmux::TmuxMultiplexer::new(layout))
        }
        MultiplexerKind::Zellij => {
            std::sync::Arc::new(crate::multiplexers::zellij::ZellijMultiplexer::new(layout))
        }
    }
}
