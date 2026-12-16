//! Status column providers: user commands plus the built-ins.

mod agent;
mod command;
mod pr;

pub use agent::{agent_status_file, set_agent_status};

use std::time::Duration;

use crate::checkout;
use crate::config::{Config, StatusBuiltin, StatusColumn, StatusSource};
use crate::contexts::{Checkout, Context};
use crate::proc::carry_env;

const TIMEOUT: Duration = Duration::from_secs(2);

/// Something that fills a status column.
trait Source {
    /// Whether there is one value per context, not one per checkout.
    fn context_scoped(&self) -> bool {
        false
    }

    /// Seconds between reads when the column sets no interval; 0 means
    /// every ask.
    fn default_interval(&self) -> f64 {
        0.0
    }

    /// The status: a word, then optional detail. A source that is not
    /// context-scoped has no value without a checkout.
    fn value(&self, ctx: &Context, checkout: Option<&Checkout>) -> Option<String>;

    /// A compact display form of a status word.
    fn icon(&self, _word: &str, _nerd_font: bool) -> Option<&'static str> {
        None
    }
}

/// What fills the column.
fn source(column: &StatusColumn) -> Box<dyn Source + '_> {
    match &column.source {
        StatusSource::Command(command) => Box::new(command::Command(command)),
        StatusSource::Builtin(StatusBuiltin::Agent) => Box::new(agent::Agent),
        StatusSource::Builtin(StatusBuiltin::Pr) => Box::new(pr::Pr),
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
    let display = source(column).icon(word, nerd_font).unwrap_or(word);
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
    column
        .interval
        .unwrap_or_else(|| source(column).default_interval())
}

/// Whether a column has one value per context (true) or one value per
/// checkout (false).
pub fn context_scoped(column: &StatusColumn) -> bool {
    source(column).context_scoped()
}

/// A column's value for a context and one of its checkouts. A
/// checkout-scoped column has no value without a checkout.
pub fn column_status(
    ctx: &Context,
    checkout: Option<&Checkout>,
    column: &StatusColumn,
) -> Option<String> {
    source(column).value(ctx, checkout)
}

/// Compact git state: `*` for uncommitted changes, `↑n` for unpushed commits.
pub fn git_state(checkout: &Checkout) -> String {
    let path = &checkout.path;
    // Both probes can idle up to the timeout; overlap them.
    let (dirty, unpushed) = std::thread::scope(|scope| {
        let dirty = scope.spawn(carry_env(|| checkout::looks_dirty(path, TIMEOUT)));
        let unpushed = checkout::unpushed_count(path, TIMEOUT);
        (dirty.join().unwrap_or(false), unpushed)
    });
    let mut parts = Vec::new();
    if dirty {
        parts.push("*".to_string());
    }
    if unpushed > 0 {
        parts.push(format!("↑{unpushed}"));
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
        let state = checkout.map(git_state).unwrap_or_default();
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
    use super::*;
    use crate::config::fixtures::{column, test_env};
    use crate::forge;
    use crate::git::fixtures::commit_file;
    use crate::lifecycle::fixtures::one_context;
    use crate::proc::fake_cli;

    #[test]
    fn pr_cells_render_as_nerd_font_icons() {
        let column = column("pr", None, Some("pr"), None);

        assert_eq!(cell_icon(&column, "merged", true), "\u{f419}");
        assert_eq!(cell_icon(&column, "ready", true), "\u{f00c}");
    }

    #[test]
    fn nerd_font_off_falls_back_to_plain_unicode() {
        let column = column("pr", None, Some("pr"), None);

        assert_eq!(cell_icon(&column, "merged", false), "◆");
        assert_eq!(cell_icon(&column, "ready", false), "✔");
    }

    #[test]
    fn command_cells_show_their_word() {
        let column = column("tool", Some("echo working"), None, None);

        assert_eq!(cell_icon(&column, "working", true), "working");
    }

    #[test]
    fn cell_icons_keep_the_detail_after_the_word() {
        let column = column("tool", None, Some("agent"), None);

        assert_eq!(cell_icon(&column, "working 12m", true), "working 12m");
    }

    #[test]
    fn cell_style_keys_on_the_leading_word() {
        assert_eq!(cell_style("working 12m"), Some("bold bright_green"));
        assert_eq!(cell_style("idle"), Some("bold bright_yellow"));
        assert_eq!(cell_style("anything-else"), None);
    }

    #[test]
    fn checkout_scoped_columns_say_nothing_without_a_checkout() {
        let env = test_env();
        let ctx = crate::lifecycle::fixtures::create(
            &env.cfg,
            &[],
            "pad",
            &crate::lifecycle::Refreshes::new(),
        )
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
    fn status_cells_run_a_context_s_providers_concurrently() {
        let (env, ctx) = one_context();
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
    fn pr_builtin_defaults_to_a_coarse_interval() {
        assert_eq!(
            refresh_interval(&column("pr", None, Some("pr"), None)),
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
            refresh_interval(&column("pr", None, Some("pr"), Some(5.0))),
            5.0
        );
        assert_eq!(
            refresh_interval(&column("c", Some("echo hi"), None, Some(60.0))),
            60.0
        );
    }

    #[test]
    fn column_status_dispatches_on_the_column_kind() {
        let (env, ctx) = one_context();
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
                &column("g", None, Some("pr"), None)
            )
            .as_deref(),
            Some("failing")
        );
    }

    #[test]
    fn git_state_is_empty_for_a_clean_checkout() {
        let (_env, ctx) = one_context();

        assert_eq!(git_state(&ctx.checkouts[0]), "");
    }

    #[test]
    fn git_state_marks_dirty_and_unpushed_work() {
        let (_env, ctx) = one_context();
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");
        std::fs::write(ctx.checkouts[0].path.join("scratch.txt"), "x\n").unwrap();

        assert_eq!(git_state(&ctx.checkouts[0]), "* ↑1");
    }

    #[test]
    fn status_cells_hold_git_state_and_column_output() {
        let (env, ctx) = one_context();
        let mut cfg = env.cfg.clone();
        cfg.status = vec![
            column("tool", None, Some("agent"), None),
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
        let (env, ctx) = one_context();

        assert_eq!(
            status_cells(&env.cfg, &ctx, ctx.checkouts.first()),
            vec![""]
        );
    }

    #[test]
    fn every_pr_state_has_a_colour() {
        for state in forge::PrState::ALL {
            assert!(cell_style(state.word()).is_some(), "{state:?}");
        }
    }
}
