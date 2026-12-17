//! A multiplexer for tests: it runs nothing, tracks which sessions exist,
//! and records what it was asked to do.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::multiplexer::Panes;
use crate::multiplexer::{Multiplexer, MultiplexerError, Session};

/// A request to the multiplexer, with the key of its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Create(String),
    Open(String),
    Kill(String),
}

#[derive(Default)]
pub struct State {
    /// Keys of the sessions that exist.
    pub running: Vec<String>,
    /// Key of the session this process runs in.
    pub current: Option<String>,
    pub calls: Vec<Call>,
    /// The session of every create and open, in order.
    pub sessions: Vec<Session>,
    /// Whether an open takes over the terminal, as outside a multiplexer.
    pub takes_over: bool,
    /// Whether a kill fails. It still ends the session.
    pub kill_fails: bool,
    /// A path to look for at every kill.
    pub watch: Option<PathBuf>,
    /// Whether `watch` existed at the last kill.
    pub watched_at_kill: Option<bool>,
}

/// Clones share their state, so a test keeps one to inspect.
#[derive(Clone, Default)]
pub struct FakeMux(Arc<Mutex<State>>);

impl FakeMux {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state().calls.clone()
    }

    pub fn created(&self) -> Vec<String> {
        self.named(|call| match call {
            Call::Create(name) => Some(name),
            _ => None,
        })
    }

    pub fn opened(&self) -> Vec<String> {
        self.named(|call| match call {
            Call::Open(name) => Some(name),
            _ => None,
        })
    }

    pub fn killed(&self) -> Vec<String> {
        self.named(|call| match call {
            Call::Kill(name) => Some(name),
            _ => None,
        })
    }

    /// The pane commands of the last session that was created or opened.
    pub fn commands(&self) -> Vec<String> {
        fn collect(node: &Panes, into: &mut Vec<String>) {
            match node {
                Panes::Pane(pane) => into.extend(pane.command.clone()),
                Panes::Split(split) => split.panes.iter().for_each(|pane| collect(pane, into)),
            }
        }
        let mut commands = Vec::new();
        if let Some(session) = self.state().sessions.last() {
            collect(&session.panes, &mut commands);
        }
        commands
    }

    fn named(&self, pick: fn(&Call) -> Option<&String>) -> Vec<String> {
        self.state()
            .calls
            .iter()
            .filter_map(pick)
            .cloned()
            .collect()
    }
}

impl State {
    fn start(&mut self, session: &Session) {
        if !self.running.contains(&session.key) {
            self.running.push(session.key.clone());
        }
        self.sessions.push(session.clone());
    }
}

impl Multiplexer for FakeMux {
    fn can_open_in_place(&self) -> bool {
        !self.state().takes_over
    }

    fn exists(&self, key: &str) -> bool {
        self.state().running.iter().any(|running| running == key)
    }

    fn is_running(&self, key: &str) -> bool {
        self.exists(key)
    }

    fn current(&self, keys: &[String]) -> Option<usize> {
        let current = self.state().current.clone()?;
        keys.iter().position(|key| *key == current)
    }

    fn create(&self, session: &Session) -> Result<(), MultiplexerError> {
        let mut state = self.state();
        state.calls.push(Call::Create(session.key.clone()));
        state.start(session);
        Ok(())
    }

    fn open(&self, session: &Session) -> Result<(), MultiplexerError> {
        let mut state = self.state();
        state.calls.push(Call::Open(session.key.clone()));
        state.start(session);
        Ok(())
    }

    fn kill(&self, key: &str) -> Result<(), MultiplexerError> {
        let mut state = self.state();
        state.running.retain(|running| running != key);
        state.watched_at_kill = state.watch.as_ref().map(|path| path.exists());
        state.calls.push(Call::Kill(key.to_string()));
        if state.kill_fails {
            return Err(MultiplexerError("kill failed".to_string()));
        }
        Ok(())
    }
}
