//! Status column providers: user commands plus the built-ins.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::config::{Config, StatusBuiltin, StatusColumn, StatusSource};
use crate::contexts::{self, Checkout, Context};
use crate::forge;
use crate::proc::{carry_env, first_line, new_command};

const TIMEOUT: Duration = Duration::from_secs(2);

/// One checkout of a context. Checkout-scoped providers report on this.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub ctx: &'a Context,
    pub checkout: &'a Checkout,
}

/// First line of a command's output, run in the checkout; None if it yields nothing.
///
/// Failures (non-zero exit, timeout, missing executable) also yield None: the
/// contract is "produce a status or stay quiet", so a broken or inapplicable
/// provider must not break listings.
fn run(mut cmd: Command, target: Target) -> Option<String> {
    cmd.current_dir(&target.checkout.path)
        .env("CTX_NAME", &target.ctx.name)
        .env("CTX_REPO", &target.checkout.repo);
    first_line(cmd, TIMEOUT)
}

fn run_argv(argv: &[&str], target: Target) -> Option<String> {
    let mut cmd = new_command(argv[0]);
    cmd.args(&argv[1..]);
    run(cmd, target)
}

fn run_shell(command: &str, target: Target) -> Option<String> {
    let mut cmd = new_command("sh");
    cmd.args(["-c", command]);
    run(cmd, target)
}

/// The `command` provider: a user-configured shell command.
pub fn command_status(target: Target, command: &str) -> Option<String> {
    run_shell(command, target)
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
pub fn agent_status(ctx: &Context) -> Option<String> {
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
fn elapsed(seconds: f64) -> String {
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

// Compact display forms per built-in; colour still keys on the status word.
// Nerd-font glyphs by default, plain Unicode with nerd_font = false.
fn builtin_icon(builtin: StatusBuiltin, word: &str, nerd_font: bool) -> Option<&'static str> {
    if builtin != StatusBuiltin::GitHub {
        return None;
    }
    if nerd_font {
        match word {
            "merged" => Some("\u{f419}"),    // nf-oct-git_merge
            "closed" => Some("\u{f05e}"),    // nf-fa-ban
            "conflicts" => Some("\u{f071}"), // nf-fa-warning
            "failing" => Some("\u{f00d}"),   // nf-fa-times
            "draft" => Some("\u{f040}"),     // nf-fa-pencil
            "pending" => Some("\u{f017}"),   // nf-fa-clock_o
            "ready" => Some("\u{f00c}"),     // nf-fa-check
            _ => None,
        }
    } else {
        match word {
            "merged" => Some("◆"),
            "closed" => Some("⊘"),
            "conflicts" => Some("⚠"),
            "failing" => Some("✖"),
            "draft" => Some("✎"),
            "pending" => Some("◌"),
            "ready" => Some("✔"),
            _ => None,
        }
    }
}

/// A cell's display form: its leading word mapped through the built-in's icons.
///
/// Any detail after the word (e.g. the elapsed time in "working 1m30s")
/// is kept as is.
pub fn cell_icon(column: &StatusColumn, cell: &str, nerd_font: bool) -> String {
    let (word, rest) = match cell.split_once(' ') {
        Some((word, rest)) => (word, rest),
        None => (cell, ""),
    };
    let display = match &column.source {
        StatusSource::Builtin(builtin) => builtin_icon(*builtin, word, nerd_font),
        StatusSource::Command(_) => None,
    }
    .unwrap_or(word);
    if rest.is_empty() {
        display.to_string()
    } else {
        format!("{display} {rest}")
    }
}

/// A cell's colour: the shared vocabulary's style for its leading word.
pub fn cell_style(cell: &str) -> Option<&'static str> {
    let word = cell.split(' ').next().unwrap_or(cell);
    STATUS_STYLES
        .iter()
        .find(|(known, _)| *known == word)
        .map(|(_, style)| *style)
}

// Colours for well-known status words, keyed by value so that command
// providers speaking the same vocabulary get them too. GitHub's conventions
// for PR and check states; attention-based colours for agent states (red
// needs you now, yellow wants new instructions, green is progressing).
pub const STATUS_STYLES: &[(&str, &str)] = &[
    ("working", "bold bright_green"),
    ("monitoring", "bold bright_cyan"),
    ("open", "bold bright_green"),
    ("success", "bold bright_green"),
    ("idle", "bold bright_yellow"),
    ("pending", "bold bright_yellow"),
    ("blocked", "bold bright_red"),
    ("closed", "bold bright_red"),
    ("failure", "bold bright_red"),
    ("error", "bold bright_red"),
    ("failing", "bold bright_red"),
    ("conflicts", "bold bright_yellow"),
    ("ready", "bold bright_green"),
    ("merged", "bold bright_magenta"),
    ("draft", "bright_black"),
];

/// Seconds between runs of a column's provider; 0 means every ask.
pub fn refresh_interval(column: &StatusColumn) -> f64 {
    if let Some(interval) = column.interval {
        return interval;
    }
    // Default refresh interval per built-in: how often a caller should re-run
    // the provider. Keeps the GitHub built-in well inside API rate limits when
    // the caller polls every couple of seconds. 0 means every ask.
    match column.source {
        StatusSource::Builtin(StatusBuiltin::GitHub) => 30.0,
        _ => 0.0,
    }
}

/// Whether a column has one value per context (true) or one value per
/// checkout (false).
pub fn context_scoped(column: &StatusColumn) -> bool {
    column.source == StatusSource::Builtin(StatusBuiltin::Agent)
}

/// A column's value for a context and one of its checkouts. A
/// checkout-scoped column has no value without a checkout.
pub fn column_status(
    ctx: &Context,
    checkout: Option<&Checkout>,
    column: &StatusColumn,
) -> Option<String> {
    let target = checkout.map(|checkout| Target { ctx, checkout });
    match &column.source {
        StatusSource::Builtin(StatusBuiltin::Agent) => agent_status(ctx),
        StatusSource::Command(command) => command_status(target?, command),
        StatusSource::Builtin(StatusBuiltin::GitHub) => {
            forge::pr_status(&target?.checkout.path, TIMEOUT)
        }
    }
}

/// Compact git state: `*` for uncommitted changes, `↑n` for unpushed commits.
pub fn git_state(target: Target) -> String {
    // Both probes can idle up to the timeout; overlap them.
    let (dirty, unpushed) = std::thread::scope(|scope| {
        let dirty = scope.spawn(carry_env(|| {
            run_argv(&["git", "status", "--porcelain"], target)
        }));
        let unpushed = run_argv(
            &[
                "git",
                "rev-list",
                "--count",
                "--branches",
                "--not",
                "--remotes",
            ],
            target,
        );
        (dirty.join().unwrap_or(None), unpushed)
    });
    let mut parts = Vec::new();
    if dirty.is_some_and(|out| !out.is_empty()) {
        parts.push("*".to_string());
    }
    if let Some(count) = unpushed
        && !count.is_empty()
        && count != "0"
    {
        parts.push(format!("↑{count}"));
    }
    parts.join(" ")
}

/// The STATUS column's value plus one display cell per configured column,
/// for a context and one of its checkouts.
pub fn status_cells(cfg: &Config, ctx: &Context, checkout: Option<&Checkout>) -> Vec<String> {
    // Each provider can take up to the full timeout; running them together
    // keeps a listing's latency at the slowest provider, not the sum.
    let (state, cells) = std::thread::scope(|scope| {
        let columns: Vec<_> = cfg
            .status
            .iter()
            .map(|column| scope.spawn(carry_env(move || column_status(ctx, checkout, column))))
            .collect();
        let state = checkout
            .map(|checkout| git_state(Target { ctx, checkout }))
            .unwrap_or_default();
        let cells: Vec<Option<String>> = columns
            .into_iter()
            .map(|handle| handle.join().unwrap_or(None))
            .collect();
        (state, cells)
    });
    let mut out = vec![state];
    for (column, cell) in cfg.status.iter().zip(cells) {
        out.push(match cell {
            Some(cell) if !cell.is_empty() => cell_icon(column, &cell, cfg.nerd_font),
            _ => String::new(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::fixtures::{TestEnv, test_env};
    use crate::git::fixtures::{commit_file, origin_repo};
    use crate::proc::fake_cli;
    use crate::repos::add_repo;

    fn context() -> (TestEnv, Context) {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        let ctx = crate::lifecycle::create_context(&env.cfg, "origin", "feat", None).unwrap();
        (env, ctx)
    }

    /// The context's only checkout, as a provider target.
    fn target(ctx: &Context) -> Target<'_> {
        Target {
            ctx,
            checkout: &ctx.checkouts[0],
        }
    }

    fn column(
        name: &str,
        command: Option<&str>,
        builtin: Option<&str>,
        interval: Option<f64>,
    ) -> StatusColumn {
        let source = match (command, builtin) {
            (Some(command), None) => StatusSource::Command(command.to_string()),
            (None, Some(builtin)) => StatusSource::Builtin(StatusBuiltin::parse(builtin).unwrap()),
            _ => panic!("a column has a command or a builtin"),
        };
        StatusColumn {
            name: name.to_string(),
            source,
            interval,
        }
    }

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
    fn github_status_combines_the_query_fields() {
        let (env, ctx) = context();
        let _gh = fake_cli(env.root(), "gh", "echo 'OPEN false MERGEABLE FAILURE'");

        assert_eq!(
            forge::pr_status(&ctx.checkouts[0].path, TIMEOUT).as_deref(),
            Some("failing")
        );
    }

    #[test]
    fn github_status_without_a_pr_is_empty() {
        let (env, ctx) = context();
        let _gh = fake_cli(env.root(), "gh", "exit 0");

        assert_eq!(forge::pr_status(&ctx.checkouts[0].path, TIMEOUT), None);
    }

    #[test]
    fn github_cells_render_as_nerd_font_icons() {
        let column = column("pr", None, Some("github"), None);

        assert_eq!(cell_icon(&column, "merged", true), "\u{f419}");
        assert_eq!(cell_icon(&column, "ready", true), "\u{f00c}");
    }

    #[test]
    fn nerd_font_off_falls_back_to_plain_unicode() {
        let column = column("pr", None, Some("github"), None);

        assert_eq!(cell_icon(&column, "merged", false), "◆");
        assert_eq!(cell_icon(&column, "ready", false), "✔");
    }

    #[test]
    fn command_cells_show_their_word() {
        let column = column("claude", Some("echo working"), None, None);

        assert_eq!(cell_icon(&column, "working", true), "working");
    }

    #[test]
    fn cell_icons_keep_the_detail_after_the_word() {
        let column = column("claude", None, Some("agent"), None);

        assert_eq!(cell_icon(&column, "working 12m", true), "working 12m");
    }

    #[test]
    fn cell_style_keys_on_the_leading_word() {
        assert_eq!(cell_style("working 12m"), Some("bold bright_green"));
        assert_eq!(cell_style("idle"), Some("bold bright_yellow"));
        assert_eq!(cell_style("anything-else"), None);
    }

    #[test]
    fn command_status_returns_the_first_output_line() {
        let (_env, ctx) = context();

        assert_eq!(
            command_status(target(&ctx), "printf 'working\\nextra'").as_deref(),
            Some("working")
        );
    }

    #[test]
    fn command_status_runs_in_the_checkout() {
        let (_env, ctx) = context();

        assert_eq!(
            command_status(target(&ctx), "cat README.md").as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn command_status_exposes_the_context_in_env() {
        let (_env, ctx) = context();

        assert_eq!(
            command_status(target(&ctx), "echo \"$CTX_REPO/$CTX_NAME\"").as_deref(),
            Some("origin/feat")
        );
    }

    #[test]
    fn checkout_scoped_columns_say_nothing_without_a_checkout() {
        let env = test_env();
        let ctx =
            crate::lifecycle::create(&env.cfg, &[], "pad", &crate::lifecycle::Refreshes::new())
                .unwrap();
        std::fs::write(agent_status_file(&ctx.path), "idle\n").unwrap();
        let mut cfg = env.cfg.clone();
        cfg.status = vec![
            column("c", Some("echo hi"), None, None),
            column("a", None, Some("agent"), None),
        ];

        assert_eq!(status_cells(&cfg, &ctx, None), vec!["", "", "idle"]);
    }

    #[test]
    fn command_status_is_bounded_even_when_a_grandchild_holds_the_pipe() {
        // A backgrounded process inherits the provider's stdout; the read
        // must give up at the timeout instead of waiting for its exit.
        let (_env, ctx) = context();

        let start = std::time::Instant::now();
        let cell = command_status(target(&ctx), "sleep 5 & echo working");

        assert_eq!(cell, None);
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "the provider read outlived the timeout"
        );
    }

    #[test]
    fn status_cells_run_a_context_s_providers_concurrently() {
        let (env, ctx) = context();
        let mut cfg = env.cfg.clone();
        cfg.status = vec![
            column("a", Some("sleep 0.6; echo a"), None, None),
            column("b", Some("sleep 0.6; echo b"), None, None),
        ];

        let start = std::time::Instant::now();
        let cells = status_cells(&cfg, &ctx, ctx.checkouts.first());

        assert_eq!(cells, vec!["", "a", "b"]);
        assert!(
            start.elapsed() < Duration::from_millis(1100),
            "providers ran sequentially: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn command_status_swallows_failures_and_silence() {
        let (_env, ctx) = context();

        assert_eq!(command_status(target(&ctx), "cat no-such-file"), None);
        assert_eq!(command_status(target(&ctx), "true"), None);
    }

    #[test]
    fn agent_status_reads_the_status_file() {
        let (_env, ctx) = context();
        std::fs::write(agent_status_file(&ctx.path), "blocked\n").unwrap();

        assert_eq!(agent_status(&ctx).as_deref(), Some("blocked"));
    }

    #[test]
    fn agent_status_shows_how_long_active_states_have_run() {
        // The hooks rewrite the file only on change, so mtime is the state's start.
        let (_env, ctx) = context();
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
        let (_env, ctx) = context();

        assert_eq!(agent_status(&ctx), None);
    }

    #[test]
    fn agent_status_is_empty_in_a_stale_context() {
        let (_env, ctx) = context();
        let path = agent_status_file(&ctx.path);
        std::fs::write(&path, "working\n").unwrap();
        set_mtime_secs_ago(&path, 2 * 86_400);

        assert_eq!(agent_status(&ctx), Some("working 2d0h".to_string()));

        contexts::backdate_touch(&ctx, Duration::from_secs(2 * 86_400));

        assert_eq!(agent_status(&ctx), None);
    }

    #[test]
    fn github_builtin_defaults_to_a_coarse_interval() {
        assert_eq!(
            refresh_interval(&column("pr", None, Some("github"), None)),
            30.0
        );
    }

    #[test]
    fn other_columns_default_to_every_ask() {
        assert_eq!(
            refresh_interval(&column("a", None, Some("agent"), None)),
            0.0
        );
        assert_eq!(
            refresh_interval(&column("c", Some("echo hi"), None, None)),
            0.0
        );
    }

    #[test]
    fn a_user_interval_overrides_the_default() {
        assert_eq!(
            refresh_interval(&column("pr", None, Some("github"), Some(5.0))),
            5.0
        );
        assert_eq!(
            refresh_interval(&column("c", Some("echo hi"), None, Some(60.0))),
            60.0
        );
    }

    #[test]
    fn github_swallows_gh_failures() {
        let (env, ctx) = context();
        let _gh = fake_cli(env.root(), "gh", "exit 1");

        assert_eq!(forge::pr_status(&ctx.checkouts[0].path, TIMEOUT), None);
    }

    #[test]
    fn column_status_dispatches_on_the_column_kind() {
        let (env, ctx) = context();
        let _gh = fake_cli(env.root(), "gh", "echo 'OPEN false MERGEABLE FAILURE'");
        std::fs::write(agent_status_file(&ctx.path), "idle\n").unwrap();

        assert_eq!(
            column_status(
                &ctx,
                ctx.checkouts.first(),
                &column("c", Some("echo hi"), None, None)
            )
            .as_deref(),
            Some("hi")
        );
        assert_eq!(
            column_status(
                &ctx,
                ctx.checkouts.first(),
                &column("a", None, Some("agent"), None)
            )
            .as_deref(),
            Some("idle")
        );
        assert_eq!(
            column_status(
                &ctx,
                ctx.checkouts.first(),
                &column("g", None, Some("github"), None)
            )
            .as_deref(),
            Some("failing")
        );
    }

    #[test]
    fn git_state_is_empty_for_a_clean_checkout() {
        let (_env, ctx) = context();

        assert_eq!(git_state(target(&ctx)), "");
    }

    #[test]
    fn git_state_marks_dirty_and_unpushed_work() {
        let (_env, ctx) = context();
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");
        std::fs::write(ctx.checkouts[0].path.join("scratch.txt"), "x\n").unwrap();

        assert_eq!(git_state(target(&ctx)), "* ↑1");
    }

    #[test]
    fn status_cells_hold_git_state_and_column_output() {
        let (env, ctx) = context();
        let mut cfg = env.cfg.clone();
        cfg.status = vec![
            column("claude", None, Some("agent"), None),
            column("ci", Some("false"), None, None),
        ];
        std::fs::write(agent_status_file(&ctx.path), "working\n").unwrap();
        std::fs::write(ctx.checkouts[0].path.join("scratch.txt"), "x\n").unwrap();

        assert_eq!(
            status_cells(&cfg, &ctx, ctx.checkouts.first()),
            vec!["*", "working 0s", ""]
        );
    }

    #[test]
    fn status_cells_without_columns_report_git_state() {
        let (env, ctx) = context();

        assert_eq!(
            status_cells(&env.cfg, &ctx, ctx.checkouts.first()),
            vec![""]
        );
    }

    #[test]
    fn set_agent_status_writes_and_clears_the_word() {
        let (_env, ctx) = context();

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
        let (_env, ctx) = context();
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
        let (_env, ctx) = context();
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
