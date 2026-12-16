//! A multiplexer for tests: it runs nothing, tracks which contexts have a
//! session, and records what it was asked to do.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::contexts::Context;
use crate::multiplexer::{Multiplexer, MultiplexerError};

/// A request to the multiplexer, with the directory name of its context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Create(String),
    Open(String),
    Kill(String),
}

#[derive(Default)]
pub struct State {
    /// Directory names of the contexts that have a session.
    pub running: Vec<String>,
    /// Directory name of the context whose session this process runs in.
    pub current: Option<String>,
    pub calls: Vec<Call>,
    /// The values of every create and open, in order.
    pub values: Vec<Option<HashMap<String, String>>>,
    /// Whether the context's directory existed at the last kill.
    pub path_present_at_kill: Option<bool>,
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
    fn start(&mut self, ctx: &Context, values: Option<&HashMap<String, String>>) {
        let name = ctx.dir_name();
        if !self.running.contains(&name) {
            self.running.push(name);
        }
        self.values.push(values.cloned());
    }
}

impl Multiplexer for FakeMux {
    fn can_open_in_place(&self) -> bool {
        true
    }

    fn exists(&self, ctx: &Context) -> bool {
        self.state().running.contains(&ctx.dir_name())
    }

    fn is_current(&self, ctx: &Context) -> bool {
        self.state().current == Some(ctx.dir_name())
    }

    fn create(
        &self,
        ctx: &Context,
        values: Option<&HashMap<String, String>>,
    ) -> Result<(), MultiplexerError> {
        let mut state = self.state();
        state.calls.push(Call::Create(ctx.dir_name()));
        state.start(ctx, values);
        Ok(())
    }

    fn attach(
        &self,
        ctx: &Context,
        values: Option<&HashMap<String, String>>,
    ) -> Result<(), MultiplexerError> {
        let mut state = self.state();
        state.calls.push(Call::Open(ctx.dir_name()));
        state.start(ctx, values);
        Ok(())
    }

    fn kill(&self, ctx: &Context) -> Result<(), MultiplexerError> {
        let mut state = self.state();
        let name = ctx.dir_name();
        state.running.retain(|running| running != &name);
        state.path_present_at_kill = Some(ctx.path.exists());
        state.calls.push(Call::Kill(name));
        Ok(())
    }
}
