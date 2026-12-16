//! Builtins: tools that ctx knows how to run in a pane.
//!
//! A pane names a builtin in place of a command. ctx then composes the
//! command itself, so it can adapt it to the occasion: a new context, a
//! context reopened later, checkouts added to a running context. Each
//! tool's specifics live in its own module, behind the `Builtin` trait.

mod claude;
#[cfg(test)]
pub mod fake;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// How the builtin panes of a new session start.
#[derive(Debug, Clone, Copy)]
pub enum Launch<'a> {
    /// The context is new. The values are the user's key=value data for
    /// the builtins.
    Fresh(&'a HashMap<String, String>),
    /// The context had a session before. Builtins continue where they
    /// stopped.
    Resume,
}

/// The context that a builtin's pane runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The context's directory. The pane starts here.
    pub dir: PathBuf,
    /// The directories of the context's checkouts.
    pub checkouts: Vec<PathBuf>,
    /// A shell file that sets the context's environment variables.
    pub env_file: PathBuf,
}

/// One run of `ctx builtin <name> <args>`. A builtin's tool uses these
/// commands to call back into ctx.
pub struct Call<'a> {
    pub args: &'a [String],
    pub cwd: &'a Path,
    /// The context that `cwd` is in.
    pub place: Option<&'a Place>,
    pub input: &'a mut dyn std::io::Read,
    /// Records what the tool is doing in the context of `cwd`, as one
    /// word; None clears it. Does nothing outside a context.
    pub set_status: &'a dyn Fn(Option<&str>),
}

/// The command line that makes the builtin called `name` run one of its
/// own commands with `args`.
pub fn own_command(name: &str, args: &str) -> String {
    format!("ctx builtin {name} {args}")
}

pub trait Builtin: Sync {
    /// The name that a layout refers to the builtin by.
    fn name(&self) -> &'static str;

    /// The keys of the values the builtin takes when a context is created.
    fn keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// The command the builtin's pane runs. `args` are the user's extra
    /// arguments from the layout.
    fn command(&self, args: Option<&str>, launch: Launch, place: &Place) -> String;

    /// Checkouts were added to a context whose session is running.
    fn checkouts_added(&self, _checkouts: &[PathBuf]) {}

    /// Run one of the builtin's own commands.
    fn run(&self, _call: Call) -> Result<(), String> {
        Err(format!("the {} builtin has no commands", self.name()))
    }

    /// A context's directory moved from `from` to `to`.
    ///
    /// XXX: Remove in 4.0, with the migration. Nothing else moves a directory.
    fn directory_moved(&self, _from: &Path, _to: &Path) {}
}

impl std::fmt::Debug for dyn Builtin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl PartialEq for dyn Builtin {
    fn eq(&self, other: &dyn Builtin) -> bool {
        self.name() == other.name()
    }
}

impl Eq for dyn Builtin {}

#[cfg(not(test))]
const ALL: &[&dyn Builtin] = &[&claude::Claude];
#[cfg(test)]
const ALL: &[&dyn Builtin] = &[&claude::Claude, &fake::Echo];

pub fn all() -> &'static [&'static dyn Builtin] {
    ALL
}

pub fn find(name: &str) -> Option<&'static dyn Builtin> {
    ALL.iter().copied().find(|builtin| builtin.name() == name)
}

/// The names of all builtins, for messages.
pub fn names() -> String {
    let names: Vec<&str> = ALL.iter().map(|builtin| builtin.name()).collect();
    names.join(", ")
}
