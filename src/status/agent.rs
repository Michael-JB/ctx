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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::fixtures::one_context;

    fn set_mtime_secs_ago(path: &PathBuf, ago: u64) {
        let when = SystemTime::now() - Duration::from_secs(ago);
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_accessed(when)
                .set_modified(when),
        )
        .unwrap();
    }

    #[test]
    fn agent_status_reads_the_status_file() {
        let (_env, ctx) = one_context();
        std::fs::write(agent_status_file(&ctx.path), "blocked\n").unwrap();

        assert_eq!(agent_status(&ctx).as_deref(), Some("blocked"));
    }

    #[test]
    fn agent_status_shows_how_long_active_states_have_run() {
        // The hooks rewrite the file only on change, so mtime is the state's start.
        let (_env, ctx) = one_context();
        let path = agent_status_file(&ctx.path);
        std::fs::write(&path, "working\n").unwrap();
        set_mtime_secs_ago(&path, 300);

        assert_eq!(agent_status(&ctx).as_deref(), Some("working 5m"));

        std::fs::write(&path, "monitoring\n").unwrap();
        set_mtime_secs_ago(&path, 300);
        assert_eq!(agent_status(&ctx).as_deref(), Some("monitoring 5m"));
    }

    #[test]
    fn elapsed_formats_by_magnitude() {
        assert_eq!(elapsed(42.0), "42s");
        assert_eq!(elapsed(99.0), "1m");
        assert_eq!(elapsed(300.0), "5m");
        assert_eq!(elapsed(3900.0), "1h5m");
        assert_eq!(elapsed(90_000.0), "1d1h");
    }

    #[test]
    fn agent_status_without_a_file_is_empty() {
        let (_env, ctx) = one_context();

        assert_eq!(agent_status(&ctx), None);
    }

    #[test]
    fn agent_status_is_empty_in_a_stale_context() {
        let (_env, ctx) = one_context();
        let path = agent_status_file(&ctx.path);
        std::fs::write(&path, "working\n").unwrap();
        set_mtime_secs_ago(&path, 2 * 86_400);

        assert_eq!(agent_status(&ctx), Some("working 2d0h".to_string()));

        contexts::backdate_touch(&ctx, Duration::from_secs(2 * 86_400));

        assert_eq!(agent_status(&ctx), None);
    }

    #[test]
    fn set_agent_status_writes_and_clears_the_word() {
        let (_env, ctx) = one_context();

        set_agent_status(&ctx.path, Some("idle"));
        assert_eq!(
            std::fs::read_to_string(agent_status_file(&ctx.path)).unwrap(),
            "idle\n"
        );

        set_agent_status(&ctx.path, None);
        assert!(!agent_status_file(&ctx.path).exists());
        set_agent_status(&ctx.path, None); // clearing twice is fine
    }

    #[test]
    fn set_agent_status_keeps_the_mtime_of_an_unchanged_word() {
        // The file's mtime is the state's start; rewrites would reset the clock.
        let (_env, ctx) = one_context();
        let path = agent_status_file(&ctx.path);
        set_agent_status(&ctx.path, Some("working"));
        let started = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(20));

        set_agent_status(&ctx.path, Some("working"));
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            started
        );

        set_agent_status(&ctx.path, Some("idle"));
        assert_ne!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            started
        );
    }

    #[test]
    fn set_agent_status_from_below_the_context_reports_for_it() {
        let (_env, ctx) = one_context();
        let below = ctx.checkouts[0].path.join("src");
        std::fs::create_dir_all(&below).unwrap();

        set_agent_status(&below, Some("idle"));

        assert!(agent_status_file(&ctx.path).exists());
    }

    #[test]
    fn set_agent_status_outside_a_context_does_nothing() {
        let dir = tempfile::tempdir().unwrap();

        set_agent_status(dir.path(), Some("idle"));

        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
