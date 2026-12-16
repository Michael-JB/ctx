use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::Source;
use crate::contexts::{self, Checkout, Context};

pub struct Agent;

impl Source for Agent {
    fn context_scoped(&self) -> bool {
        true
    }

    fn value(&self, ctx: &Context, _checkout: Option<&Checkout>) -> Option<String> {
        agent_status(ctx)
    }
}

/// The path of the agent-status file of the context at `root`.
pub fn agent_status_file(root: &Path) -> PathBuf {
    contexts::meta_dir(root).join("agent-status")
}

/// Record what the tool running in the context that contains `dir` is
/// doing, as one word; None clears it. Does nothing outside a context.
pub fn set_agent_status(dir: &Path, state: Option<&str>) {
    let Some(root) = contexts::find_root(dir) else {
        return;
    };
    let path = agent_status_file(root);
    let Some(state) = state else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let current = std::fs::read_to_string(&path)
        .ok()
        .map(|text| text.trim().to_string());
    // Rewrite only on change: the file's mtime is the state's start.
    if current.as_deref() != Some(state) {
        let _ = std::fs::write(&path, format!("{state}\n"));
    }
}

/// The `agent` built-in: the context's agent-status file.
///
/// Agent harness hooks write a word (working, monitoring, blocked, idle) to
/// `.ctx/agent-status`, rewriting it only when the state changes, so the
/// file's mtime is the state's start; active states show their age from it.
/// In a stale context the file speaks for an agent that is gone (a hard
/// kill skips the hooks) and reads as no status.
pub(super) fn agent_status(ctx: &Context) -> Option<String> {
    let now = SystemTime::now();
    if contexts::is_stale(ctx, now) {
        return None;
    }
    let path = agent_status_file(&ctx.path);
    let mtime = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()?;
    let age = now
        .duration_since(mtime)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64();
    let text = std::fs::read_to_string(&path).ok()?;
    let word = text.trim().lines().next()?.trim().to_string();
    if word.is_empty() {
        return None;
    }
    if word == "working" || word == "monitoring" {
        return Some(format!("{word} {}", elapsed(age)));
    }
    Some(word)
}

/// Seconds only under the first minute: a table full of ticking
/// second-counters reads as nervous.
pub(super) fn elapsed(seconds: f64) -> String {
    let whole = seconds as u64;
    if whole < 60 {
        format!("{whole}s")
    } else if whole < 3600 {
        format!("{}m", whole / 60)
    } else if whole < 86_400 {
        format!("{}h{}m", whole / 3600, whole % 3600 / 60)
    } else {
        format!("{}d{}h", whole / 86_400, whole % 86_400 / 3600)
    }
}
