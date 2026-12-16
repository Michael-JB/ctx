//! Pane builtins: named panes whose commands ctx composes itself.
//!
//! A builtin stands in for a pane's command string, letting ctx adapt the
//! invocation to the occasion. Each implementation's specifics live here,
//! behind the builtin's name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::contexts::Context;
use crate::shellrun::quote;

// The agent starts in the context's directory, the parent of the checkouts.
// Each checkout is passed as an additional directory. This variable makes
// Claude Code load the instruction files of additional directories too.
const CLAUDE_ENV: &str = "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1";

fn claude(args: Option<&str>, launch: Launch, ctx: &Context) -> String {
    let mut command = String::from("claude");
    if let Some(args) = args
        && !args.is_empty()
    {
        command = format!("{command} {args}");
    }
    match launch {
        // The directory's last conversation.
        Launch::Resume => command.push_str(" --continue"),
        Launch::Fresh(values) => {
            if let Some(prompt) = values.get("prompt") {
                command = format!("{command} {}", quote(prompt));
            }
        }
    }
    // Last: the flag takes every word after it.
    if !ctx.checkouts.is_empty() {
        command.push_str(" --add-dir");
        for checkout in &ctx.checkouts {
            command = format!("{command} {}", quote(&checkout.path.to_string_lossy()));
        }
    }
    // Claude Code sources this file before each shell command it runs.
    let env_file = quote(&crate::envfile::context_file(&ctx.path).to_string_lossy());
    // Pre-trust the directories so the session doesn't stop at a trust dialog.
    // Run through `sh` so the composed line parses the same everywhere: the
    // shell that ends up reading it may not speak POSIX quoting (fish).
    format!(
        "sh -c {}",
        quote(&format!(
            "ctx builtin claude trust; {CLAUDE_ENV} CLAUDE_ENV_FILE={env_file} exec {command}"
        ))
    )
}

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

pub const PANE_BUILTINS: &[&str] = &["claude"];

/// Builtins store per-directory state outside the directory, keyed by its
/// path. Move that state after the directory moved from `from` to `to`.
///
/// XXX: Remove in 4.0, with the migration. Nothing else moves a directory.
pub fn directory_moved(from: &Path, to: &Path) {
    crate::claude_transcripts::relocate(from, to);
}

/// Prepare checkouts that were added to a running context for a builtin.
/// The builtin's own startup step has already run in that session.
pub fn checkouts_added(name: &str, checkouts: &[PathBuf]) {
    if name == "claude" {
        // Without this, Claude shows a trust dialog when it is given the directory.
        let resolved: Vec<PathBuf> = checkouts
            .iter()
            .map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone()))
            .collect();
        crate::claude_trust::trust(&resolved);
    }
}

/// The values a builtin consumes at context creation.
pub fn builtin_keys(name: &str) -> &'static [&'static str] {
    match name {
        "claude" => &["prompt"],
        _ => &[],
    }
}

/// The command a builtin pane runs in the session of `ctx`.
pub fn builtin_command(name: &str, args: Option<&str>, launch: Launch, ctx: &Context) -> String {
    match name {
        "claude" => claude(args, launch, ctx),
        _ => unreachable!("unknown builtin '{name}' survived layout parsing"),
    }
}
