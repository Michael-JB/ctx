use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::time::SystemTime;

use clap::{Args, Parser, Subcommand};

use crate::config::{Config, ConfigError, load_config};
use crate::contexts;
use crate::dates;
use crate::errors::{CtxError, Result, msg};
use crate::layout::accepted_keys;
use crate::lifecycle::{self, ContextLifecycle};
use crate::multiplexers::get_multiplexer;
use crate::repos;
use crate::status;

/// Both output streams, injectable so tests can capture them.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

#[derive(Parser)]
#[command(
    name = "ctx",
    version,
    about = "Manage isolated work contexts.",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

/// How a new context's session starts.
#[derive(Args, Default)]
struct SessionArgs {
    /// Pass a value to the layout's builtin panes, as key=value.
    #[arg(short = 's', long = "set", value_name = "KEY=VALUE")]
    assignments: Vec<String>,
    /// Start the session without attaching to it.
    #[arg(short = 'd', long)]
    detach: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Create a context with a fresh checkout of each given repo, on a new local branch.
    ///
    /// NAME defaults to a random adjective-animal pair.
    New {
        name: Option<String>,
        /// A repo to check out, in addition to the default repos. Repeat the
        /// flag or separate repos with commas. `<repo>@<branch>` bases the
        /// work branch on <branch> instead of the repo's default branch.
        #[arg(short = 'r', long = "repo", value_name = "REPO[,REPO...]")]
        repos: Vec<String>,
        /// Do not check out the default repos.
        #[arg(long)]
        no_defaults: bool,
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Check out more repos in an existing context. Its session keeps running.
    Add {
        name: String,
        /// The repos to add, comma-separated. `<repo>@<branch>` works as in `ctx new`.
        #[arg(value_name = "REPO[,REPO...]")]
        repos: String,
    },
    /// Attach to a context's session, unarchiving it and recreating the session if needed.
    Open { name: String },
    /// List contexts with their repos, branches and statuses.
    List {
        /// List archived contexts instead.
        #[arg(long)]
        archived: bool,
    },
    /// Delete contexts, archived or not: kill their sessions and remove their directories.
    Rm {
        #[arg(required = true)]
        names: Vec<String>,
        /// Delete even with uncommitted or unpushed work.
        #[arg(long)]
        force: bool,
    },
    /// Archive contexts: kill their sessions and mark them archived. Their directories do not move.
    Archive {
        names: Vec<String>,
        /// Permanently delete all archived contexts.
        #[arg(long)]
        empty: bool,
    },
    /// Restore an archived context.
    Unarchive { name: String },
    /// Permanently delete archived contexts older than prune_after_days.
    Prune,
    /// Rename a context, archived or not. Its session keeps running; its directory, branches and session keep their names.
    Rename { name: String, new_name: String },
    /// Move contexts from the directory layout used before 3.0 to the current one.
    Migrate,
    /// Manage contexts and repos interactively.
    Tui {
        /// Exit the TUI after opening a context.
        #[arg(long = "exit")]
        exit_on_open: bool,
    },
    /// Print ctx usage docs for coding agents, ready to install as a skill.
    AgentDocs,
    /// Print the installed version's changelog.
    Changelog,
    /// Commands that only ctx itself runs.
    #[command(subcommand, hide = true)]
    Internal(InternalCommands),
    /// A builtin's own commands, which its tool calls.
    #[command(hide = true)]
    Builtin {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage registered repositories.
    #[command(subcommand)]
    Repo(RepoCommands),
}

#[derive(Subcommand)]
enum InternalCommands {
    /// List the checkouts of the context containing the current directory,
    /// run the command in the selected one, and list them again when it exits.
    InRepo {
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
}

#[derive(Subcommand)]
enum RepoCommands {
    /// Register a repository by cloning a local bare mirror of it.
    Add {
        url: String,
        /// Registry name (default: derived from URL).
        #[arg(long)]
        name: Option<String>,
    },
    /// List registered repositories.
    List,
    /// Show or set the default repos for new contexts.
    Default {
        /// The repos to set as defaults, replacing the current ones.
        #[arg(value_name = "REPO")]
        names: Vec<String>,
        /// Clear the default repos.
        #[arg(long)]
        clear: bool,
    },
    /// Remove registered repositories' mirrors (contexts are untouched).
    Rm {
        #[arg(required = true)]
        names: Vec<String>,
    },
}

fn parse_assignments(cfg: &Config, assignments: &[String]) -> Result<HashMap<String, String>> {
    let accepted = accepted_keys(&cfg.layout);
    let mut values = HashMap::new();
    for assignment in assignments {
        let Some((key, value)) = assignment.split_once('=') else {
            return msg(format!("--set needs KEY=VALUE, got '{assignment}'"));
        };
        if key.is_empty() {
            return msg(format!("--set needs KEY=VALUE, got '{assignment}'"));
        }
        if values.contains_key(key) {
            return msg(format!("--set gives '{key}' twice"));
        }
        if !accepted.contains(key) {
            return msg(format!("no builtin pane in the layout accepts '{key}'"));
        }
        values.insert(key.to_string(), value.to_string());
    }
    Ok(values)
}

/// Parse repo arguments. Each argument is a comma-separated list of repos.
fn parse_specs(repos: &[String]) -> Vec<lifecycle::RepoSpec> {
    repos
        .iter()
        .flat_map(|list| list.split(','))
        .map(lifecycle::RepoSpec::parse)
        .collect()
}

fn create_and_open(
    cfg: &Config,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    specs: &[lifecycle::RepoSpec],
    name: Option<String>,
    session: SessionArgs,
) -> Result<()> {
    let values = parse_assignments(cfg, &session.assignments)?;
    let name = match name {
        Some(name) => name,
        None => contexts::random_name(cfg)?,
    };
    let ctx = lifecycle.create(specs, &name, &lifecycle::Refreshes::new())?;
    writeln!(io.out, "created {} at {}", ctx.name, ctx.path.display())?;
    if session.detach {
        lifecycle.start(&ctx, lifecycle::Launch::Fresh(&values))?;
    } else {
        lifecycle.open(&ctx, lifecycle::Launch::Fresh(&values), || {})?;
    }
    Ok(())
}

fn cmd_add(
    cfg: &Config,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    name: &str,
    repos: &str,
) -> Result<()> {
    let ctx = contexts::find_context(cfg, name)?;
    let specs = parse_specs(&[repos.to_string()]);
    lifecycle.add_repos(&ctx, &specs, &lifecycle::Refreshes::new())?;
    for spec in &specs {
        writeln!(
            io.out,
            "added {} to {} at {}",
            spec.repo,
            ctx.name,
            ctx.path.join(&spec.repo).display()
        )?;
    }
    Ok(())
}

fn cmd_open(cfg: &Config, lifecycle: &ContextLifecycle, io: &mut Io, name: &str) -> Result<()> {
    let ctx = contexts::find_any(cfg, name)?;
    lifecycle.open(&ctx, lifecycle::Launch::Resume, || {
        let _ = writeln!(io.out, "unarchived {}", ctx.name);
    })
}

type ListRow<'a> = (&'a contexts::Context, Option<&'a contexts::Checkout>);

/// Every row's status cells, fetched concurrently.
fn all_status_cells(cfg: &Config, rows: &[ListRow]) -> Vec<Vec<String>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = rows
            .iter()
            .map(|(ctx, checkout)| {
                scope.spawn(crate::proc::carry_env(move || {
                    status::status_cells(cfg, ctx, *checkout)
                }))
            })
            .collect();
        handles
            .into_iter()
            // A panicking provider blanks its row rather than killing the listing.
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| vec![String::new(); 1 + cfg.status.len()])
            })
            .collect()
    })
}

fn cmd_list(cfg: &Config, io: &mut Io, archived: bool) -> Result<()> {
    let all_contexts = if archived {
        contexts::list_archived(cfg)
    } else {
        contexts::list_contexts(cfg)
    };
    if all_contexts.is_empty() {
        writeln!(
            io.out,
            "{}",
            if archived {
                "no archived contexts"
            } else {
                "no contexts"
            }
        )?;
        return Ok(());
    }
    let mut header = vec![
        "NAME".to_string(),
        "REPO".to_string(),
        if archived { "ARCHIVED" } else { "BRANCH" }.to_string(),
        "STATUS".to_string(),
    ];
    header.extend(cfg.status.iter().map(|s| s.name.to_uppercase()));
    let mut rows = vec![header];
    // One line per checkout. Every line repeats the context's values so the
    // output can be grepped.
    let list_rows: Vec<ListRow> = all_contexts
        .iter()
        .flat_map(|ctx| ctx.rows().into_iter().map(move |checkout| (ctx, checkout)))
        .collect();
    for ((ctx, checkout), cells) in list_rows.iter().zip(all_status_cells(cfg, &list_rows)) {
        let mut row = vec![
            ctx.name.clone(),
            checkout
                .map(|checkout| checkout.repo.clone())
                .unwrap_or_default(),
            if archived {
                contexts::archived_at(ctx)
                    .map(|at| dates::relative_time(at, SystemTime::now()))
                    .unwrap_or_default()
            } else {
                checkout
                    .map(|checkout| crate::checkout::current_branch(&checkout.path))
                    .unwrap_or_default()
            },
        ];
        row.extend(cells);
        rows.push(row);
    }
    let columns = rows[0].len();
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in rows {
        let line = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| {
                let pad = width.saturating_sub(cell.chars().count());
                format!("{cell}{}", " ".repeat(pad))
            })
            .collect::<Vec<_>>()
            .join("  ");
        writeln!(io.out, "{}", line.trim_end())?;
    }
    Ok(())
}

fn cmd_rm(
    cfg: &Config,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    names: &[String],
    force: bool,
) -> Result<i32> {
    let mut failed = false;
    for name in names {
        if let Err(error) = remove_one(cfg, lifecycle, io, name, force) {
            writeln!(io.err, "error: {error}")?;
            failed = true;
        }
    }
    Ok(if failed { 1 } else { 0 })
}

/// Delete one context, reporting problems as errors instead of proceeding.
fn remove_one(
    cfg: &Config,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    name: &str,
    force: bool,
) -> Result<()> {
    let ctx = contexts::find_any(cfg, name)?;
    if !force {
        let unsaved = lifecycle::unsaved_work(&ctx)?;
        if !unsaved.is_empty() {
            let unsaved: Vec<String> = unsaved.iter().map(ToString::to_string).collect();
            return msg(format!(
                "{} has {}; use --force to delete anyway",
                ctx.name,
                unsaved.join(" and ")
            ));
        }
    }
    // If this fails, the context is unchanged and keeps its session.
    let deletion = lifecycle.begin_delete(&ctx)?;
    let mut echoed = Ok(());
    lifecycle.finish_delete(deletion, || {
        echoed = writeln!(io.out, "removed {}", ctx.name);
    })?;
    echoed?;
    Ok(())
}

fn cmd_archive(
    cfg: &Config,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    names: &[String],
    empty: bool,
) -> Result<i32> {
    if empty {
        if !names.is_empty() {
            writeln!(io.err, "error: --empty takes no context names")?;
            return Ok(2);
        }
        let count = lifecycle.empty_archive()?;
        writeln!(io.out, "emptied archive ({count} context(s))")?;
        return Ok(0);
    }
    if names.is_empty() {
        writeln!(io.err, "error: provide context names or --empty")?;
        return Ok(2);
    }
    let mut failed = false;
    for name in names {
        if let Err(error) = archive_one(cfg, lifecycle, io, name) {
            writeln!(io.err, "error: {error}")?;
            failed = true;
        }
    }
    Ok(if failed { 1 } else { 0 })
}

/// Archive one context, reporting problems as errors instead of proceeding.
fn archive_one(cfg: &Config, lifecycle: &ContextLifecycle, io: &mut Io, name: &str) -> Result<()> {
    let ctx = contexts::find_context(cfg, name)?;
    lifecycle.archive(&ctx)?;
    writeln!(io.out, "archived {}", ctx.name)?;
    Ok(())
}

fn cmd_prune(lifecycle: &ContextLifecycle, io: &mut Io) -> Result<()> {
    let count = lifecycle.prune_archive(std::time::SystemTime::now())?;
    writeln!(io.out, "pruned {count} archived context(s)")?;
    Ok(())
}

fn cmd_unarchive(cfg: &Config, io: &mut Io, name: &str) -> Result<()> {
    let ctx = contexts::find_archived(cfg, name)?;
    contexts::unarchive_context(&ctx)?;
    writeln!(io.out, "unarchived {}", ctx.name)?;
    Ok(())
}

fn cmd_rename(cfg: &Config, io: &mut Io, name: &str, new_name: &str) -> Result<()> {
    let ctx = contexts::find_any(cfg, name)?;
    let renamed = contexts::rename_context(cfg, &ctx, new_name)?;
    writeln!(io.out, "renamed {} to {}", ctx.name, renamed.name)?;
    Ok(())
}

fn cmd_migrate(cfg: &Config, io: &mut Io) -> Result<i32> {
    let outcome = crate::migrate::migrate(cfg)?;
    writeln!(io.out, "migrated {} context(s)", outcome.migrated.len())?;
    for kept in &outcome.leftovers {
        writeln!(
            io.out,
            "moved the remaining files of an old repo directory to {}",
            kept.display()
        )?;
    }
    for failure in &outcome.failed {
        writeln!(io.err, "error: {failure}")?;
    }
    Ok(if outcome.failed.is_empty() { 0 } else { 1 })
}

fn cmd_tui(
    cfg: &Arc<Config>,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    exit_on_open: bool,
) -> Result<()> {
    // When the multiplexer can open sessions in place (e.g. inside tmux),
    // the TUI handles everything itself and exits with no request. The
    // requests below are the fallback for terminal-takeover attaches.
    let app = crate::tui::CtxTui::new(cfg.clone(), lifecycle.clone(), exit_on_open);
    app.check_for_update();
    fulfil(cfg, lifecycle, io, app.run()?)
}

/// Do what the TUI asked for when it exited.
fn fulfil(
    cfg: &Config,
    lifecycle: &ContextLifecycle,
    io: &mut Io,
    request: Option<crate::tui::Request>,
) -> Result<()> {
    match request {
        Some(crate::tui::Request::Open { name }) => {
            let ctx = contexts::find_any(cfg, &name)?;
            lifecycle.open(&ctx, lifecycle::Launch::Resume, || {})?;
        }
        Some(crate::tui::Request::New {
            replace,
            repos,
            name,
        }) => {
            if let Some(deletion) = replace {
                lifecycle.finish_delete(deletion, || {})?;
            }
            create_and_open(
                cfg,
                lifecycle,
                io,
                &repos,
                Some(name),
                SessionArgs::default(),
            )?;
        }
        None => {}
    }
    Ok(())
}

fn cmd_repo(cfg: &Config, io: &mut Io, command: &RepoCommands) -> Result<i32> {
    match command {
        RepoCommands::Add { url, name } => {
            writeln!(io.out, "cloning {url}")?;
            let registered = match repos::add_repo(cfg, url, name.as_deref()) {
                Err(err) if repos::needs_credentials(&err) => {
                    let (username, password) = crate::git::fill_credentials(url)?;
                    let url = repos::with_credentials(url, &username, &password);
                    repos::add_repo(cfg, &url, name.as_deref())?
                }
                result => result?,
            };
            writeln!(io.out, "registered '{registered}'")?;
        }
        RepoCommands::List => {
            for name in repos::repo_names(cfg) {
                let url = repos::listed_url(cfg, &name)?;
                writeln!(io.out, "{name}\t{}", repos::display_url(&url))?;
            }
        }
        RepoCommands::Default { names, clear } => {
            let names: Vec<String> = names
                .iter()
                .flat_map(|list| list.split(','))
                .map(str::to_string)
                .collect();
            if *clear {
                if !names.is_empty() {
                    writeln!(io.err, "error: --clear takes no repo name")?;
                    return Ok(2);
                }
                repos::set_default_repos(cfg, &[])?;
                writeln!(io.out, "cleared default repos")?;
                return Ok(0);
            }
            if names.is_empty() {
                let current = repos::default_repos(cfg);
                if current.is_empty() {
                    writeln!(io.out, "no default repos")?;
                }
                for name in current {
                    writeln!(io.out, "{name}")?;
                }
            } else {
                repos::set_default_repos(cfg, &names)?;
                writeln!(
                    io.out,
                    "default repos: {}",
                    repos::default_repos(cfg).join(", ")
                )?;
            }
        }
        RepoCommands::Rm { names } => {
            let mut failed = false;
            for name in names {
                match repos::remove_repo(cfg, name) {
                    Ok(()) => writeln!(io.out, "removed '{name}'")?,
                    Err(error) => {
                        writeln!(io.err, "error: {error}")?;
                        failed = true;
                    }
                }
            }
            if failed {
                return Ok(1);
            }
        }
    }
    Ok(0)
}

fn dispatch(cli: Cli, cfg: &Arc<Config>, lifecycle: &ContextLifecycle, io: &mut Io) -> Result<i32> {
    let command = match cli.command {
        None => Commands::Tui {
            exit_on_open: false,
        },
        Some(command) => command,
    };
    // Commands that read or write contexts must not run while some contexts
    // still use the old directory layout.
    // XXX: Remove in 4.0, with the migration.
    let reads_contexts = !matches!(
        command,
        Commands::Migrate
            | Commands::AgentDocs
            | Commands::Changelog
            | Commands::Builtin { .. }
            | Commands::Internal(_)
    );
    if reads_contexts && crate::migrate::pending(cfg) {
        return msg(
            "some contexts use the directory layout from before ctx 3.0; run `ctx migrate`",
        );
    }
    match command {
        Commands::Migrate => return cmd_migrate(cfg, io),
        Commands::New {
            name,
            repos,
            no_defaults,
            session,
        } => {
            let mut specs = parse_specs(&repos);
            if !no_defaults {
                // If a default repo is also passed with -r, use the -r spec (it may set
                // a base branch).
                let defaults: Vec<String> = repos::default_repos(cfg)
                    .into_iter()
                    .filter(|default| specs.iter().all(|spec| spec.repo != *default))
                    .collect();
                specs.splice(0..0, parse_specs(&defaults));
            }
            create_and_open(cfg, lifecycle, io, &specs, name, session)?
        }
        Commands::Add { name, repos } => cmd_add(cfg, lifecycle, io, &name, &repos)?,
        Commands::Open { name } => cmd_open(cfg, lifecycle, io, &name)?,
        Commands::List { archived } => cmd_list(cfg, io, archived)?,
        Commands::Rm { names, force } => return cmd_rm(cfg, lifecycle, io, &names, force),
        Commands::Archive { names, empty } => {
            return cmd_archive(cfg, lifecycle, io, &names, empty);
        }
        Commands::Unarchive { name } => cmd_unarchive(cfg, io, &name)?,
        Commands::Prune => cmd_prune(lifecycle, io)?,
        Commands::Rename { name, new_name } => cmd_rename(cfg, io, &name, &new_name)?,
        Commands::Tui { exit_on_open } => cmd_tui(cfg, lifecycle, io, exit_on_open)?,
        Commands::AgentDocs => {
            write!(io.out, "{}", include_str!("agent_docs.md"))?;
        }
        Commands::Changelog => {
            write!(io.out, "{}", include_str!("../CHANGELOG.md"))?;
        }
        Commands::Internal(InternalCommands::InRepo { command }) => {
            crate::picker::run(&std::env::current_dir()?, &cfg.theme, &command)?;
        }
        Commands::Builtin { name, args } => {
            let Some(builtin) = crate::builtins::find(&name) else {
                return msg(format!("unknown builtin '{name}'"));
            };
            let cwd = std::env::current_dir()?;
            let place = contexts::containing(&cwd).map(|ctx| lifecycle::place(&ctx));
            builtin
                .run(crate::builtins::Call {
                    args: &args,
                    cwd: &cwd,
                    place: place.as_ref(),
                    input: &mut std::io::stdin(),
                    set_status: &|state| status::set_agent_status(&cwd, state),
                })
                .map_err(CtxError::Msg)?;
        }
        Commands::Repo(command) => return cmd_repo(cfg, io, &command),
    }
    Ok(0)
}

fn report(err: &CtxError, io: &mut Io) -> i32 {
    match err {
        CtxError::Git(git) => {
            let detail = git.stderr.as_deref().unwrap_or("").trim();
            let message = format!("error: command failed ({})", git.argv.join(" "));
            let _ = if detail.is_empty() {
                writeln!(io.err, "{message}")
            } else {
                writeln!(io.err, "{message}\n{detail}")
            };
            git.code.unwrap_or(1)
        }
        other => {
            let _ = writeln!(io.err, "error: {other}");
            1
        }
    }
}

pub fn main() -> i32 {
    // A SIGINT mid-transfer must fail the git call (killing its process
    // group) so cleanup paths run, rather than kill this process outright.
    crate::git::install_interrupt_handler();
    let cli = Cli::parse();
    let (out, err) = (std::io::stdout(), std::io::stderr());
    let mut io = Io {
        out: &mut out.lock(),
        err: &mut err.lock(),
    };
    let cfg = match load_config(&crate::config::config_path()) {
        Ok(cfg) => cfg,
        Err(error) => {
            let kind = match error {
                ConfigError::Config(_) => "config",
                ConfigError::Layout(_) => "layout",
            };
            let _ = writeln!(io.err, "error: invalid {kind}: {error}");
            return 1;
        }
    };
    let mux = get_multiplexer(cfg.multiplexer);
    let cfg = Arc::new(cfg);
    let lifecycle = ContextLifecycle::new(cfg.clone(), mux);
    match dispatch(cli, &cfg, &lifecycle, &mut io) {
        Ok(code) => code,
        Err(error) => report(&error, &mut io),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered() -> (TestEnv, FakeMux) {
        let (env, _origin) = crate::repos::fixtures::registered();
        (env, FakeMux::default())
    }

    fn two_repos() -> (TestEnv, FakeMux) {
        (crate::repos::fixtures::two_repos(), FakeMux::default())
    }

    fn lifecycle(cfg: &Config, mux: &FakeMux) -> ContextLifecycle {
        ContextLifecycle::new(Arc::new(cfg.clone()), Arc::new(mux.clone()))
    }
    use crate::config::fixtures::{TestEnv, test_env};
    use crate::contexts::Context;
    use crate::git::fixtures::{commit_file, https_git, make_origin, origin_repo};
    use crate::multiplexers::fake::FakeMux;

    struct Run {
        code: i32,
        out: String,
        err: String,
    }

    fn invoke(args: &[&str], cfg: &Config, mux: &FakeMux) -> Run {
        let mut argv = vec!["ctx"];
        argv.extend(args);
        let cli = match Cli::try_parse_from(&argv) {
            Ok(cli) => cli,
            Err(parse_error) => {
                return Run {
                    code: parse_error.exit_code(),
                    out: String::new(),
                    err: parse_error.to_string(),
                };
            }
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        let cfg = Arc::new(cfg.clone());
        let code = match dispatch(cli, &cfg, &lifecycle(&cfg, mux), &mut io) {
            Ok(code) => code,
            Err(error) => report(&error, &mut io),
        };
        Run {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    fn create(env: &TestEnv, name: &str) -> Context {
        lifecycle::fixtures::create_context(&env.cfg, "origin", name, None).unwrap()
    }

    #[test]
    fn help() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["--help"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
    }

    #[test]
    fn version() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["--version"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
    }

    #[test]
    fn agent_docs_prints_the_spin_off_flow() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["agent-docs"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("ctx new <name> -r <repo> --detach"));
        assert!(run.out.contains("--set prompt=\""));
    }

    #[test]
    fn changelog_prints_release_sections() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["changelog"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.starts_with("# Changelog"));
        assert!(run.out.contains("## [0"));
    }

    #[test]
    fn commands_wait_for_contexts_from_the_earlier_layout_to_migrate() {
        let (env, mux) = registered();
        let old = env.cfg.contexts_dir.join("origin").join("feat");
        crate::checkout::clone(&env.cfg, "origin", &old, "feat", None, None).unwrap();

        let run = invoke(&["list"], &env.cfg, &mux);
        assert_eq!(run.code, 1);
        assert!(run.err.contains("ctx migrate"));

        let run = invoke(&["migrate"], &env.cfg, &mux);
        assert_eq!(run.code, 0);
        assert!(run.out.contains("migrated 1 context(s)"));

        let run = invoke(&["list"], &env.cfg, &mux);
        assert_eq!(run.code, 0);
        assert!(run.out.contains("feat"));
    }

    #[test]
    fn new_reports_the_created_context() {
        let (env, mux) = registered();

        let run = invoke(&["new", "feat", "-r", "origin"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created feat"));
    }

    #[test]
    fn new_checks_out_every_repo_listed() {
        let (env, mux) = two_repos();

        let run = invoke(
            &["new", "feat", "-r", "origin", "-r", "tool@release"],
            &env.cfg,
            &mux,
        );

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
        assert_eq!(mux.opened(), ["feat"]);
    }

    #[test]
    fn add_checks_out_a_repo_in_a_running_context() {
        let (env, mux) = two_repos();
        create(&env, "feat");
        mux.state().running.push("feat".to_string());

        let run = invoke(&["add", "feat", "tool@release"], &env.cfg, &mux);

        assert_eq!(run.code, 0, "{}", run.err);
        assert!(run.out.contains("added tool to feat at "));
        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        // The session is not touched.
        assert!(mux.calls().is_empty());
    }

    #[test]
    fn add_rejects_an_archived_context() {
        let (env, mux) = two_repos();
        contexts::archive_context(&create(&env, "feat")).unwrap();

        let run = invoke(&["add", "feat", "tool"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn new_bases_a_repo_on_the_branch_after_its_at() {
        let (env, mux) = two_repos();

        let run = invoke(&["new", "feat", "-r", "tool@release"], &env.cfg, &mux);

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
    }

    #[test]
    fn new_without_a_name_generates_one() {
        let (env, mux) = registered();

        let run = invoke(&["new", "-r", "origin"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created "));
    }

    #[test]
    fn new_opens_a_session() {
        let (env, mux) = registered();

        invoke(&["new", "feat", "-r", "origin"], &env.cfg, &mux);

        assert_eq!(mux.opened(), ["feat"]);
    }

    #[test]
    fn new_rejects_an_unregistered_repo() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["new", "feat", "-r", "nope"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("not registered"));
    }

    #[test]
    fn new_detach_creates_the_session_without_opening() {
        let (env, mux) = registered();

        let run = invoke(&["new", "feat", "-r", "origin", "--detach"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(mux.created(), ["feat"]);
        assert!(mux.opened().is_empty());
    }

    #[test]
    fn new_detach_marks_the_session_as_fresh() {
        let (env, mux) = registered();
        let cfg = with_builtin_layout(&env.cfg);

        invoke(&["new", "feat", "-r", "origin", "--detach"], &cfg, &mux);

        assert!(!mux.commands()[0].contains("echo again"));
    }

    #[test]
    fn new_without_repos_reports_the_created_context() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["new", "pad"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created pad at"));
        assert!(env.cfg.contexts_dir.join("pad/.ctx").is_dir());
        assert_eq!(mux.opened(), ["pad"]);
    }

    #[test]
    fn new_without_repos_or_a_name_generates_one() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["new"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created "));
        assert_eq!(contexts::list_contexts(&env.cfg).len(), 1);
    }

    #[test]
    fn new_without_repos_detach_creates_the_session_without_opening() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["new", "pad", "--detach"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(mux.created(), ["pad"]);
        assert!(mux.opened().is_empty());
    }

    #[test]
    fn new_without_repos_set_passes_values_to_the_session() {
        let env = test_env();
        let mux = FakeMux::default();
        let cfg = with_builtin_layout(&env.cfg);

        let run = invoke(&["new", "pad", "--set", "word=explore x"], &cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(mux.commands()[0].contains("echo explore x"));
    }

    #[test]
    fn new_without_repos_rejects_a_taken_name() {
        let (env, mux) = registered();
        create(&env, "feat");

        let run = invoke(&["new", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("is already used"));
    }

    #[test]
    fn new_takes_repos_by_flag_only() {
        let (env, mux) = registered();

        // Argument order used before 3.0. A second positional is rejected now.
        let run = invoke(&["new", "origin", "pad"], &env.cfg, &mux);

        assert_ne!(run.code, 0);
        assert!(contexts::list_contexts(&env.cfg).is_empty());
    }

    #[test]
    fn new_marks_the_session_as_fresh() {
        let (env, mux) = registered();
        let cfg = with_builtin_layout(&env.cfg);

        invoke(&["new", "feat", "-r", "origin"], &cfg, &mux);

        assert!(!mux.commands()[0].contains("echo again"));
    }

    #[test]
    fn open_marks_the_session_as_recreated() {
        let (env, mux) = registered();
        let cfg = with_builtin_layout(&env.cfg);
        create(&env, "feat");

        invoke(&["open", "feat"], &cfg, &mux);

        assert!(mux.commands()[0].contains("echo again"));
    }

    fn with_builtin_layout(cfg: &Config) -> Config {
        let mut cfg = cfg.clone();
        cfg.layout = crate::layout::Node::Pane(crate::layout::Pane {
            builtin: crate::builtins::find("echo"),
            ..crate::layout::Pane::default()
        });
        cfg
    }

    #[test]
    fn new_set_passes_values_to_the_session() {
        let (env, mux) = registered();
        let cfg = with_builtin_layout(&env.cfg);

        let run = invoke(
            &["new", "feat", "-r", "origin", "--set", "word=explore x"],
            &cfg,
            &mux,
        );

        assert_eq!(run.code, 0);
        assert!(mux.commands()[0].contains("echo explore x"));
    }

    #[test]
    fn new_set_rejects_a_key_no_builtin_accepts() {
        let (env, mux) = registered();

        let run = invoke(
            &["new", "feat", "-r", "origin", "--set", "word=x"],
            &env.cfg,
            &mux,
        );

        assert_eq!(run.code, 1);
        assert!(
            run.err
                .contains("no builtin pane in the layout accepts 'word'")
        );
    }

    #[test]
    fn new_set_rejects_a_malformed_assignment() {
        let (env, mux) = registered();

        let run = invoke(
            &["new", "feat", "-r", "origin", "--set", "word"],
            &env.cfg,
            &mux,
        );

        assert_eq!(run.code, 1);
        assert!(run.err.contains("--set needs KEY=VALUE"));
    }

    #[test]
    fn new_set_rejects_a_repeated_key() {
        let (env, mux) = registered();
        let cfg = with_builtin_layout(&env.cfg);

        let run = invoke(
            &[
                "new", "feat", "-r", "origin", "--set", "word=a", "--set", "word=b",
            ],
            &cfg,
            &mux,
        );

        assert_eq!(run.code, 1);
        assert!(run.err.contains("'word' twice"));
    }

    #[test]
    fn new_rejects_an_invalid_name() {
        let (env, mux) = registered();

        let run = invoke(&["new", "feat~1", "-r", "origin"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("valid branch name"));
    }

    #[test]
    fn open_opens_the_context_session() {
        let (env, mux) = registered();
        create(&env, "feat");

        let run = invoke(&["open", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(mux.opened(), ["feat"]);
    }

    #[test]
    fn open_unarchives_an_archived_context() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "feat")).unwrap();

        let run = invoke(&["open", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("unarchived feat"));
        assert_eq!(mux.opened(), ["feat"]);
        assert!(contexts::list_archived(&env.cfg).is_empty());
        assert!(
            contexts::find_context(&env.cfg, "feat")
                .unwrap()
                .path
                .exists()
        );
    }

    #[test]
    fn open_rejects_an_unknown_context() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["open", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn list_without_contexts() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["list"], &env.cfg, &mux);

        assert_eq!(run.out, "no contexts\n");
    }

    #[test]
    fn list_shows_each_context() {
        let (env, mux) = registered();
        create(&env, "feat");

        let run = invoke(&["list"], &env.cfg, &mux);

        let lines: Vec<&str> = run.out.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        let row: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(header, ["NAME", "REPO", "BRANCH", "STATUS"]);
        assert_eq!(row, ["feat", "origin", "feat"]);
    }

    #[test]
    fn list_adds_a_column_per_status_column() {
        let (env, mux) = registered();
        let mut cfg = Config::clone(&env.cfg);
        cfg.status = vec![crate::config::StatusColumn {
            name: "tool".to_string(),
            source: crate::config::StatusSource::Command("echo working".to_string()),
            interval: None,
        }];
        create(&env, "feat");

        let run = invoke(&["list"], &cfg, &mux);

        let lines: Vec<&str> = run.out.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        let row: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(header, ["NAME", "REPO", "BRANCH", "STATUS", "TOOL"]);
        assert_eq!(row, ["feat", "origin", "feat", "working"]);
    }

    #[test]
    fn list_gives_each_checkout_a_line() {
        let (env, mux) = registered();
        let tool = make_origin(env.root(), "tool", false);
        repos::add_repo(&env.cfg, &tool.to_string_lossy(), None).unwrap();
        let ctx = create(&env, "feat");
        crate::checkout::clone(&env.cfg, "tool", &ctx.path.join("tool"), "feat", None, None)
            .unwrap();
        invoke(&["new", "pad"], &env.cfg, &mux);

        let run = invoke(&["list"], &env.cfg, &mux);

        let lines: Vec<Vec<&str>> = run
            .out
            .lines()
            .skip(1)
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert_eq!(
            lines,
            [
                vec!["pad"],
                vec!["feat", "origin", "feat"],
                vec!["feat", "tool", "feat"]
            ]
        );
    }

    #[test]
    fn list_marks_dirty_contexts() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        std::fs::write(ctx.checkouts[0].path.join("scratch.txt"), "x\n").unwrap();

        let run = invoke(&["list"], &env.cfg, &mux);

        assert!(run.out.contains('*'));
    }

    #[test]
    fn rm_deletes_the_checkout() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("removed feat"));
        assert!(!ctx.path.exists());
    }

    #[test]
    fn rm_kills_a_running_session() {
        let (env, mux) = registered();
        create(&env, "feat");
        mux.state().running.push("feat".to_string());

        invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(mux.killed(), ["feat"]);
    }

    #[test]
    fn rm_of_the_current_context_removes_before_the_kill() {
        // Killing our own session ends this process; the removal must land first.
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        {
            let mut state = mux.state();
            state.running.push("feat".to_string());
            state.current = Some("feat".to_string());
            state.watch = Some(ctx.path.clone());
        }

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(!ctx.path.exists());
        assert_eq!(mux.killed(), ["feat"]);
        assert_eq!(mux.state().watched_at_kill, Some(false));
    }

    #[test]
    fn the_tui_s_request_to_open_an_archived_context_unarchives_it() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "feat")).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        let request = crate::tui::Request::Open {
            name: "feat".to_string(),
        };

        fulfil(&env.cfg, &lifecycle(&env.cfg, &mux), &mut io, Some(request)).unwrap();

        assert!(contexts::find_context(&env.cfg, "feat").is_ok());
        assert_eq!(mux.opened(), ["feat"]);
    }

    #[test]
    fn the_tui_s_request_to_replace_a_context_deletes_the_old_one_first() {
        let (env, mux) = registered();
        let old = create(&env, "feat");
        mux.state().running.push("feat".to_string());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        let request = crate::tui::Request::New {
            replace: Some(lifecycle(&env.cfg, &mux).begin_delete(&old).unwrap()),
            repos: vec![lifecycle::RepoSpec {
                repo: "origin".to_string(),
                base: None,
            }],
            name: "feat".to_string(),
        };

        fulfil(&env.cfg, &lifecycle(&env.cfg, &mux), &mut io, Some(request)).unwrap();

        assert!(contexts::find_context(&env.cfg, "feat").is_ok());
        assert_eq!(mux.killed(), ["feat"]);
        assert_eq!(mux.opened(), ["feat"]);
        let left = std::fs::read_dir(&env.cfg.contexts_dir).unwrap().count();
        assert_eq!(left, 1);
    }

    #[test]
    fn rm_kills_the_session_even_when_removal_fails() {
        use std::os::unix::fs::PermissionsExt;

        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        mux.state().running.push("feat".to_string());
        // A read-only directory inside the checkout makes the delete fail
        // half-way: its contents cannot be unlinked.
        let locked = ctx.path.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("pin"), "x\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let run = invoke(&["rm", "--force", "feat"], &env.cfg, &mux);

        // Unlock the leftover so the temp dir can be cleaned up.
        let leftover = ctx.path.with_file_name("feat.deleting").join("locked");
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_ne!(run.code, 0);
        assert!(!run.out.contains("removed"));
        assert_eq!(mux.killed(), ["feat"]);
    }

    #[test]
    fn rm_keeps_the_session_when_the_context_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;

        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        mux.state().running.push("feat".to_string());
        // Nothing can be renamed in a read-only directory.
        let parent = ctx.path.parent().unwrap();
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o555)).unwrap();

        let run = invoke(&["rm", "--force", "feat"], &env.cfg, &mux);

        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_ne!(run.code, 0);
        assert!(mux.killed().is_empty());
        assert!(contexts::find_context(&env.cfg, "feat").is_ok());
    }

    #[test]
    fn rm_kills_the_session_even_when_the_echo_fails() {
        // A broken stdout (e.g. `ctx rm a | head -0`) must not skip the kill.
        struct BrokenPipe;
        impl Write for BrokenPipe {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (env, mux) = registered();
        create(&env, "feat");
        mux.state().running.push("feat".to_string());
        let (mut out, mut err) = (BrokenPipe, Vec::new());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };

        let result = remove_one(&env.cfg, &lifecycle(&env.cfg, &mux), &mut io, "feat", false);

        assert!(result.is_err(), "the broken pipe must still surface");
        assert_eq!(mux.killed(), ["feat"]);
    }

    #[test]
    fn rm_refuses_unpushed_work() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("unpushed commit"));
        assert!(ctx.path.exists());
    }

    #[test]
    fn rm_force_overrides_the_guard() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");

        let run = invoke(&["rm", "--force", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(!ctx.path.exists());
    }

    #[test]
    fn rm_archived_deletes_the_archived_checkout() {
        let (env, mux) = registered();
        let archived = create(&env, "feat");
        contexts::archive_context(&archived).unwrap();

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(!archived.path.exists());
    }

    #[test]
    fn rm_archived_kills_a_lingering_session() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "feat")).unwrap();
        mux.state().running.push("feat".to_string());

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(mux.killed(), ["feat"]);
    }

    #[test]
    fn rm_archived_refuses_unpushed_work() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");
        contexts::archive_context(&ctx).unwrap();

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("unpushed commit"));
    }

    #[test]
    fn rm_rejects_an_unknown_context() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["rm", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn archive_marks_the_context_and_kills_its_session() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        mux.state().running.push("feat".to_string());

        let run = invoke(&["archive", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("archived feat"));
        assert_eq!(mux.killed(), ["feat"]);
        assert_eq!(
            contexts::find_archived(&env.cfg, "feat").unwrap().path,
            ctx.path
        );
        assert!(contexts::find_context(&env.cfg, "feat").is_err());
    }

    #[test]
    fn archive_rejects_an_unknown_context() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["archive", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn list_archived_without_archived_contexts() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["list", "--archived"], &env.cfg, &mux);

        assert_eq!(run.out, "no archived contexts\n");
    }

    #[test]
    fn list_archived_shows_archived_contexts_only() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "cold")).unwrap();
        create(&env, "hot");

        let run = invoke(&["list", "--archived"], &env.cfg, &mux);

        let lines: Vec<&str> = run.out.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        let row: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(header, ["NAME", "REPO", "ARCHIVED", "STATUS"]);
        assert_eq!(&row[..4], ["cold", "origin", "Just", "now"]);
    }

    #[test]
    fn archive_empty_deletes_all_archived_contexts() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "cold")).unwrap();
        let kept = create(&env, "hot");

        let run = invoke(&["archive", "--empty"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("emptied archive (1 context(s))"));
        assert!(contexts::list_archived(&env.cfg).is_empty());
        assert!(kept.path.exists());
    }

    #[test]
    fn archive_empty_rejects_names() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["archive", "--empty", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 2);
    }

    #[test]
    fn prune_deletes_archives_past_the_cutoff() {
        let (env, mux) = registered();
        let old = create(&env, "old");
        contexts::archive_context(&old).unwrap();
        let fresh = create(&env, "fresh");
        contexts::archive_context(&fresh).unwrap();
        contexts::backdate_archived(&old, std::time::Duration::from_secs(31 * 24 * 60 * 60));

        let run = invoke(&["prune"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("pruned 1 archived context(s)"));
        assert_eq!(contexts::list_archived(&env.cfg), vec![fresh]);
    }

    #[test]
    fn unarchive_restores_the_context_without_opening() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "feat")).unwrap();

        let run = invoke(&["unarchive", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("unarchived feat"));
        assert!(mux.opened().is_empty());
        assert!(
            contexts::find_context(&env.cfg, "feat")
                .unwrap()
                .path
                .exists()
        );
    }

    #[test]
    fn unarchive_rejects_an_unknown_context() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["unarchive", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no archived context 'feat'"));
    }

    #[test]
    fn rename_keeps_the_directory_and_the_session() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        mux.state().running.push("feat".to_string());

        let run = invoke(&["rename", "feat", "better"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("renamed feat to better"));
        assert_eq!(mux.state().running, ["feat"]);
        assert!(mux.killed().is_empty());
        let renamed = contexts::find_context(&env.cfg, "better").unwrap();
        assert_eq!(renamed.path, ctx.path);
        assert_eq!(
            crate::checkout::current_branch(&renamed.checkouts[0].path),
            "feat"
        );
    }

    #[test]
    fn rm_of_a_renamed_context_kills_its_session() {
        let (env, mux) = registered();
        create(&env, "feat");
        mux.state().running.push("feat".to_string());
        assert_eq!(
            invoke(&["rename", "feat", "better"], &env.cfg, &mux).code,
            0
        );

        let run = invoke(&["rm", "--force", "better"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(mux.killed(), ["feat"]);
        assert!(mux.state().running.is_empty());
    }

    #[test]
    fn rename_works_on_archived_contexts() {
        let (env, mux) = registered();
        contexts::archive_context(&create(&env, "feat")).unwrap();

        let run = invoke(&["rename", "feat", "better"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(contexts::find_archived(&env.cfg, "better").is_ok());
        assert!(contexts::list_contexts(&env.cfg).is_empty());
    }

    #[test]
    fn rename_rejects_a_taken_name() {
        let (env, mux) = registered();
        let ctx = create(&env, "feat");
        create(&env, "other");

        let run = invoke(&["rename", "feat", "other"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("is already used"));
        assert!(ctx.path.exists());
    }

    #[test]
    fn rename_rejects_an_unknown_context() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["rename", "feat", "better"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn repo_add_registers() {
        let env = test_env();
        let origin = origin_repo(env.root());
        let mux = FakeMux::default();

        let run = invoke(&["repo", "add", &origin.to_string_lossy()], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("registered 'origin'"));
    }

    #[test]
    fn repo_add_asks_for_credentials_an_https_clone_needs() {
        let env = test_env();
        let origin = origin_repo(env.root());
        let _git = https_git(env.root(), &origin);
        let askpass = env.root().join("askpass");
        std::fs::write(&askpass, "#!/bin/sh\necho s3cret\n").unwrap();
        std::fs::set_permissions(
            &askpass,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let _askpass = crate::proc::push_env("GIT_ASKPASS", &askpass.to_string_lossy());
        let mux = FakeMux::default();

        let run = invoke(
            &["repo", "add", "https://git@example.com/proj"],
            &env.cfg,
            &mux,
        );

        assert_eq!(run.code, 0, "{}", run.err);
        assert!(run.out.contains("registered 'proj'"));
        assert_eq!(repos::repo_names(&env.cfg), ["proj"]);
    }

    #[test]
    fn repo_add_reports_a_clone_that_stays_unauthenticated() {
        let env = test_env();
        let origin = origin_repo(env.root());
        let _git = https_git(env.root(), &origin);
        let _prompt = crate::proc::push_env("GIT_TERMINAL_PROMPT", "0");
        let _askpass = crate::proc::push_env("GIT_ASKPASS", "");
        let mux = FakeMux::default();

        let run = invoke(
            &["repo", "add", "https://git@example.com/proj"],
            &env.cfg,
            &mux,
        );

        assert_ne!(run.code, 0);
        assert!(run.err.contains("terminal prompts disabled"), "{}", run.err);
        assert_eq!(repos::repo_names(&env.cfg), Vec::<String>::new());
    }

    #[test]
    fn repo_list_hides_passwords() {
        let env = test_env();
        let origin = origin_repo(env.root());
        let _git = https_git(env.root(), &origin);
        let mux = FakeMux::default();
        invoke(
            &["repo", "add", "https://git:s3cret@example.com/proj"],
            &env.cfg,
            &mux,
        );

        let run = invoke(&["repo", "list"], &env.cfg, &mux);

        assert!(!run.out.contains("s3cret"), "{}", run.out);
    }

    #[test]
    fn repo_list_shows_name_and_url() {
        let env = test_env();
        let origin = origin_repo(env.root());
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        let mux = FakeMux::default();

        let run = invoke(&["repo", "list"], &env.cfg, &mux);

        assert_eq!(run.out, format!("origin\t{}\n", origin.display()));
    }

    #[test]
    fn repo_rm_unregisters() {
        let (env, mux) = registered();

        let run = invoke(&["repo", "rm", "origin"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(invoke(&["repo", "list"], &env.cfg, &mux).out, "");
    }

    #[test]
    fn repo_rm_rejects_unregistered() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["repo", "rm", "nope"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("not registered"));
    }

    #[test]
    fn repo_default_sets_and_shows() {
        let (env, mux) = registered();

        let run = invoke(&["repo", "default", "origin"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(invoke(&["repo", "default"], &env.cfg, &mux).out, "origin\n");
    }

    #[test]
    fn repo_default_takes_several() {
        let (env, mux) = two_repos();

        let run = invoke(&["repo", "default", "tool,origin"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(run.out, "default repos: origin, tool\n");
        assert_eq!(
            invoke(&["repo", "default"], &env.cfg, &mux).out,
            "origin\ntool\n"
        );
    }

    #[test]
    fn new_adds_named_repos_to_the_defaults() {
        let (env, mux) = two_repos();
        invoke(&["repo", "default", "origin"], &env.cfg, &mux);

        let run = invoke(&["new", "feat", "-r", "tool@release"], &env.cfg, &mux);

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
    }

    #[test]
    fn new_no_defaults_leaves_the_defaults_out() {
        let (env, mux) = two_repos();
        invoke(&["repo", "default", "origin"], &env.cfg, &mux);

        invoke(&["new", "pad", "--no-defaults"], &env.cfg, &mux);
        invoke(
            &["new", "feat", "--no-defaults", "-r", "tool"],
            &env.cfg,
            &mux,
        );

        let repos = |name| contexts::find_context(&env.cfg, name).unwrap().repos();
        assert_eq!(repos("pad"), "");
        assert_eq!(repos("feat"), "tool");
    }

    #[test]
    fn new_without_repos_named_gets_the_defaults() {
        let (env, mux) = two_repos();
        invoke(&["repo", "default", "origin", "tool"], &env.cfg, &mux);

        let run = invoke(&["new", "feat"], &env.cfg, &mux);

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
    }

    #[test]
    fn repo_default_clear() {
        let (env, mux) = registered();
        invoke(&["repo", "default", "origin"], &env.cfg, &mux);

        let run = invoke(&["repo", "default", "--clear"], &env.cfg, &mux);

        assert_eq!(run.code, 0);
        assert_eq!(
            invoke(&["repo", "default"], &env.cfg, &mux).out,
            "no default repos\n"
        );
    }

    #[test]
    fn repo_default_rejects_unregistered() {
        let env = test_env();
        let mux = FakeMux::default();

        let run = invoke(&["repo", "default", "nope"], &env.cfg, &mux);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("not registered"));
    }

    #[test]
    fn the_command_lines_ctx_writes_for_itself_parse() {
        let line = crate::layout::repo_scoped_command("lazygit --debug");
        let cli = Cli::try_parse_from(line.split(' ')).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Internal(InternalCommands::InRepo { command }))
                if command == ["lazygit", "--debug"]
        ));

        let line = crate::builtins::own_command("echo", "trust --now");
        let cli = Cli::try_parse_from(line.split(' ')).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Builtin { name, args }) if name == "echo" && args == ["trust", "--now"]
        ));
    }
}
