use std::collections::HashMap;
use std::io::Write;
use std::time::SystemTime;

use clap::{Args, Parser, Subcommand};

use crate::config::{Config, ConfigError, load_config};
use crate::contexts;
use crate::dates;
use crate::errors::{CtxError, Result, msg};
use crate::layout::accepted_keys;
use crate::multiplexer::{Multiplexer, get_multiplexer};
use crate::repos;
use crate::status;
use crate::{claude_hook, claude_trust};

/// Injectable dependencies shared by all commands.
pub struct Deps {
    pub cfg: Config,
    pub mux: std::sync::Arc<dyn Multiplexer>,
}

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
    /// Pass a value to the layout's builtin panes (e.g. prompt=... for claude).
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
    /// List contexts with branch, dirtiness, and session state.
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
    /// Entry points backing the builtins.
    #[command(subcommand, hide = true)]
    Builtin(BuiltinCommands),
    /// Manage registered repositories.
    #[command(subcommand)]
    Repo(RepoCommands),
}

#[derive(Subcommand)]
enum BuiltinCommands {
    /// Adapters for Claude Code.
    #[command(subcommand)]
    Claude(ClaudeCommands),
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
enum ClaudeCommands {
    /// Feed the agent status column from a Claude Code hook event on stdin.
    StatusHook,
    /// Mark directories as trusted so Claude Code skips its trust dialogs:
    /// inside a context, the context's directory and its checkouts;
    /// otherwise the current directory.
    Trust,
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
fn parse_specs(repos: &[String]) -> Vec<contexts::RepoSpec> {
    repos
        .iter()
        .flat_map(|list| list.split(','))
        .map(contexts::RepoSpec::parse)
        .collect()
}

fn create_and_open(
    deps: &Deps,
    io: &mut Io,
    specs: &[contexts::RepoSpec],
    name: Option<String>,
    session: SessionArgs,
) -> Result<()> {
    let values = parse_assignments(&deps.cfg, &session.assignments)?;
    let name = match name {
        Some(name) => name,
        None => contexts::random_name(&deps.cfg)?,
    };
    let ctx = contexts::create(&deps.cfg, specs, &name, &contexts::Refreshes::new())?;
    writeln!(io.out, "created {} at {}", ctx.name, ctx.path.display())?;
    if session.detach {
        deps.mux.create(&ctx, Some(&values))?;
    } else {
        deps.mux.open(&ctx, Some(&values))?;
    }
    Ok(())
}

fn cmd_add(deps: &Deps, io: &mut Io, name: &str, repos: &str) -> Result<()> {
    let ctx = contexts::find_context(&deps.cfg, name)?;
    let specs = parse_specs(&[repos.to_string()]);
    contexts::add_checkouts(&deps.cfg, &ctx, &specs, &contexts::Refreshes::new())?;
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

fn cmd_open(deps: &Deps, io: &mut Io, name: &str) -> Result<()> {
    let ctx = contexts::find_any(&deps.cfg, name)?;
    if contexts::is_archived(&ctx) {
        contexts::unarchive_context(&ctx)?;
        writeln!(io.out, "unarchived {}", ctx.name)?;
    }
    deps.mux.open(&ctx, None)?;
    Ok(())
}

type ListRow<'a> = (&'a contexts::Context, Option<&'a contexts::Checkout>);

/// Every row's status cells, fetched concurrently.
fn all_status_cells(cfg: &Config, rows: &[ListRow]) -> Vec<Vec<String>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = rows
            .iter()
            .map(|(ctx, checkout)| scope.spawn(move || status::status_cells(cfg, ctx, *checkout)))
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

fn cmd_list(deps: &Deps, io: &mut Io, archived: bool) -> Result<()> {
    let all_contexts = if archived {
        contexts::list_archived(&deps.cfg)
    } else {
        contexts::list_contexts(&deps.cfg)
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
    header.extend(deps.cfg.status.iter().map(|s| s.name.to_uppercase()));
    let mut rows = vec![header];
    // One line per checkout. Every line repeats the context's values so the
    // output can be grepped.
    let list_rows: Vec<ListRow> = all_contexts
        .iter()
        .flat_map(|ctx| ctx.rows().into_iter().map(move |checkout| (ctx, checkout)))
        .collect();
    for ((ctx, checkout), cells) in list_rows
        .iter()
        .zip(all_status_cells(&deps.cfg, &list_rows))
    {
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

fn cmd_rm(deps: &Deps, io: &mut Io, names: &[String], force: bool) -> Result<i32> {
    let mut failed = false;
    for name in names {
        if let Err(error) = remove_one(deps, io, name, force) {
            writeln!(io.err, "error: {error}")?;
            failed = true;
        }
    }
    Ok(if failed { 1 } else { 0 })
}

/// Delete one context, reporting problems as errors instead of proceeding.
fn remove_one(deps: &Deps, io: &mut Io, name: &str, force: bool) -> Result<()> {
    let ctx = contexts::find_any(&deps.cfg, name)?;
    if !force {
        let mut problems = Vec::new();
        for checkout in &ctx.checkouts {
            if crate::checkout::is_dirty(&checkout.path)? {
                problems.push(format!("uncommitted changes in {}", checkout.repo));
            }
            let unpushed = crate::checkout::unpushed_commits(&checkout.path)?;
            if !unpushed.is_empty() {
                problems.push(format!(
                    "{} unpushed commit(s) in {}",
                    unpushed.len(),
                    checkout.repo
                ));
            }
        }
        if !problems.is_empty() {
            return msg(format!(
                "{} has {}; use --force to delete anyway",
                ctx.name,
                problems.join(" and ")
            ));
        }
    }
    // If this fails, the context is unchanged and keeps its session.
    let doomed = contexts::stage_removal(&ctx)?;
    // Kill last: killing our own session takes this process down with it,
    // so nothing after the kill is guaranteed to run. Kill even when the
    // deletion (or the echo, e.g. a broken pipe) fails half-way; the
    // startup sweep finishes the deletion.
    let removed = contexts::finish_removal(&doomed);
    let echoed = match &removed {
        Ok(()) => writeln!(io.out, "removed {}", ctx.name),
        Err(_) => Ok(()),
    };
    if deps.mux.exists(&ctx) {
        deps.mux.kill(&ctx)?;
    }
    echoed?;
    removed
}

fn cmd_archive(deps: &Deps, io: &mut Io, names: &[String], empty: bool) -> Result<i32> {
    if empty {
        if !names.is_empty() {
            writeln!(io.err, "error: --empty takes no context names")?;
            return Ok(2);
        }
        let count = contexts::list_archived(&deps.cfg).len();
        contexts::empty_archive(&deps.cfg)?;
        writeln!(io.out, "emptied archive ({count} context(s))")?;
        return Ok(0);
    }
    if names.is_empty() {
        writeln!(io.err, "error: provide context names or --empty")?;
        return Ok(2);
    }
    let mut failed = false;
    for name in names {
        if let Err(error) = archive_one(deps, io, name) {
            writeln!(io.err, "error: {error}")?;
            failed = true;
        }
    }
    Ok(if failed { 1 } else { 0 })
}

/// Archive one context, reporting problems as errors instead of proceeding.
fn archive_one(deps: &Deps, io: &mut Io, name: &str) -> Result<()> {
    let ctx = contexts::find_context(&deps.cfg, name)?;
    contexts::archive_context(&ctx)?;
    if deps.mux.exists(&ctx) {
        deps.mux.kill(&ctx)?;
    }
    writeln!(io.out, "archived {}", ctx.name)?;
    Ok(())
}

fn cmd_prune(deps: &Deps, io: &mut Io) -> Result<()> {
    let count = contexts::prune_archive(&deps.cfg, std::time::SystemTime::now())?;
    writeln!(io.out, "pruned {count} archived context(s)")?;
    Ok(())
}

fn cmd_unarchive(deps: &Deps, io: &mut Io, name: &str) -> Result<()> {
    let ctx = contexts::find_archived(&deps.cfg, name)?;
    contexts::unarchive_context(&ctx)?;
    writeln!(io.out, "unarchived {}", ctx.name)?;
    Ok(())
}

fn cmd_rename(deps: &Deps, io: &mut Io, name: &str, new_name: &str) -> Result<()> {
    let ctx = contexts::find_any(&deps.cfg, name)?;
    let renamed = contexts::rename_context(&deps.cfg, &ctx, new_name)?;
    writeln!(io.out, "renamed {} to {}", ctx.name, renamed.name)?;
    Ok(())
}

fn cmd_migrate(deps: &Deps, io: &mut Io) -> Result<i32> {
    let outcome = crate::migrate::migrate(&deps.cfg)?;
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

fn cmd_tui(deps: &Deps, io: &mut Io, exit_on_open: bool) -> Result<()> {
    // When the multiplexer can open sessions in place (e.g. inside tmux),
    // the TUI handles everything itself and exits with no request. The
    // requests below are the fallback for terminal-takeover attaches.
    let app = crate::tui::CtxTui::new(deps.cfg.clone(), deps.mux.clone(), exit_on_open);
    app.check_for_update();
    match app.run()? {
        Some(crate::tui::Request::Open { name }) => {
            let ctx = contexts::find_context(&deps.cfg, &name)?;
            deps.mux.open(&ctx, None)?;
        }
        Some(crate::tui::Request::New { repos, name }) => {
            create_and_open(deps, io, &repos, Some(name), SessionArgs::default())?;
        }
        None => {}
    }
    Ok(())
}

fn cmd_repo(deps: &Deps, io: &mut Io, command: &RepoCommands) -> Result<i32> {
    match command {
        RepoCommands::Add { url, name } => {
            writeln!(io.out, "cloning {url}")?;
            let registered = match repos::add_repo(&deps.cfg, url, name.as_deref()) {
                Err(err) if repos::needs_credentials(&err) => {
                    let (username, password) = crate::git::fill_credentials(url)?;
                    let url = repos::with_credentials(url, &username, &password);
                    repos::add_repo(&deps.cfg, &url, name.as_deref())?
                }
                result => result?,
            };
            writeln!(io.out, "registered '{registered}'")?;
        }
        RepoCommands::List => {
            for name in repos::repo_names(&deps.cfg) {
                let url = repos::repo_url(&deps.cfg, &name)?;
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
                repos::set_default_repos(&deps.cfg, &[])?;
                writeln!(io.out, "cleared default repos")?;
                return Ok(0);
            }
            if names.is_empty() {
                let current = repos::default_repos(&deps.cfg);
                if current.is_empty() {
                    writeln!(io.out, "no default repos")?;
                }
                for name in current {
                    writeln!(io.out, "{name}")?;
                }
            } else {
                repos::set_default_repos(&deps.cfg, &names)?;
                writeln!(
                    io.out,
                    "default repos: {}",
                    repos::default_repos(&deps.cfg).join(", ")
                )?;
            }
        }
        RepoCommands::Rm { names } => {
            let mut failed = false;
            for name in names {
                match repos::remove_repo(&deps.cfg, name) {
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

fn dispatch(cli: Cli, deps: &Deps, io: &mut Io) -> Result<i32> {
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
            | Commands::Builtin(_)
            | Commands::Internal(_)
    );
    if reads_contexts && crate::migrate::pending(&deps.cfg) {
        return msg(
            "some contexts use the directory layout from before ctx 3.0; run `ctx migrate`",
        );
    }
    match command {
        Commands::Migrate => return cmd_migrate(deps, io),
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
                let defaults: Vec<String> = repos::default_repos(&deps.cfg)
                    .into_iter()
                    .filter(|default| specs.iter().all(|spec| spec.repo != *default))
                    .collect();
                specs.splice(0..0, parse_specs(&defaults));
            }
            create_and_open(deps, io, &specs, name, session)?
        }
        Commands::Add { name, repos } => cmd_add(deps, io, &name, &repos)?,
        Commands::Open { name } => cmd_open(deps, io, &name)?,
        Commands::List { archived } => cmd_list(deps, io, archived)?,
        Commands::Rm { names, force } => return cmd_rm(deps, io, &names, force),
        Commands::Archive { names, empty } => return cmd_archive(deps, io, &names, empty),
        Commands::Unarchive { name } => cmd_unarchive(deps, io, &name)?,
        Commands::Prune => cmd_prune(deps, io)?,
        Commands::Rename { name, new_name } => cmd_rename(deps, io, &name, &new_name)?,
        Commands::Tui { exit_on_open } => cmd_tui(deps, io, exit_on_open)?,
        Commands::AgentDocs => {
            write!(io.out, "{}", include_str!("agent_docs.md"))?;
        }
        Commands::Changelog => {
            write!(io.out, "{}", include_str!("../CHANGELOG.md"))?;
        }
        Commands::Internal(InternalCommands::InRepo { command }) => {
            crate::picker::run(&std::env::current_dir()?, &deps.cfg.theme, &command)?;
        }
        Commands::Builtin(BuiltinCommands::Claude(command)) => {
            let cwd = std::env::current_dir()?;
            match command {
                ClaudeCommands::StatusHook => {
                    let mut raw = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw)?;
                    claude_hook::handle(&raw, &cwd);
                }
                ClaudeCommands::Trust => {
                    // In a context, trust the checkouts too, not only the directory
                    // the agent starts in.
                    let dirs = match contexts::containing(&cwd) {
                        Some(ctx) => std::iter::once(ctx.path)
                            .chain(ctx.checkouts.into_iter().map(|checkout| checkout.path))
                            .collect(),
                        None => vec![cwd],
                    };
                    claude_trust::trust(&dirs)
                }
            }
        }
        Commands::Repo(command) => return cmd_repo(deps, io, &command),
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
    let mux = get_multiplexer(cfg.multiplexer, cfg.layout.clone());
    let deps = Deps { cfg, mux };
    match dispatch(cli, &deps, &mut io) {
        Ok(code) => code,
        Err(error) => report(&error, &mut io),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::contexts::Context;
    use crate::multiplexer::MultiplexerError;
    use crate::testutil::{TestEnv, commit_file, test_env};

    /// Spy double: canned exists() answers plus a record of open/kill calls.
    #[derive(Default)]
    struct SpyState {
        running: Vec<String>,
        current: Option<String>,
        opened: Vec<String>,
        created: Vec<String>,
        killed: Vec<String>,
        path_present_at_kill: Option<bool>,
        values: Vec<Option<HashMap<String, String>>>,
    }

    #[derive(Clone, Default)]
    struct SpyMultiplexer(Arc<Mutex<SpyState>>);

    impl SpyMultiplexer {
        fn state(&self) -> std::sync::MutexGuard<'_, SpyState> {
            self.0.lock().unwrap()
        }
    }

    impl Multiplexer for SpyMultiplexer {
        fn can_open_in_place(&self) -> bool {
            true
        }

        fn exists(&self, ctx: &Context) -> bool {
            self.state().running.contains(&ctx.dir_name())
        }

        fn is_current(&self, ctx: &Context) -> bool {
            self.state().current.as_deref() == Some(ctx.dir_name().as_str())
        }

        fn create(
            &self,
            ctx: &Context,
            values: Option<&HashMap<String, String>>,
        ) -> std::result::Result<(), MultiplexerError> {
            let mut state = self.state();
            state.created.push(ctx.name.clone());
            state.values.push(values.cloned());
            Ok(())
        }

        fn attach(
            &self,
            ctx: &Context,
            values: Option<&HashMap<String, String>>,
        ) -> std::result::Result<(), MultiplexerError> {
            let mut state = self.state();
            state.opened.push(ctx.name.clone());
            state.values.push(values.cloned());
            Ok(())
        }

        fn kill(&self, ctx: &Context) -> std::result::Result<(), MultiplexerError> {
            let mut state = self.state();
            state.path_present_at_kill = Some(ctx.path.exists());
            state.killed.push(ctx.name.clone());
            Ok(())
        }
    }

    struct Run {
        code: i32,
        out: String,
        err: String,
    }

    fn invoke(args: &[&str], deps: &Deps) -> Run {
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
        let code = match dispatch(cli, deps, &mut io) {
            Ok(code) => code,
            Err(error) => report(&error, &mut io),
        };
        Run {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    fn deps_for(env: &TestEnv) -> (Deps, SpyMultiplexer) {
        let mux = SpyMultiplexer::default();
        (
            Deps {
                cfg: env.cfg.clone(),
                mux: std::sync::Arc::new(mux.clone()),
            },
            mux,
        )
    }

    fn registered() -> (TestEnv, Deps, SpyMultiplexer) {
        let env = test_env();
        let origin = env.origin();
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        let (deps, mux) = deps_for(&env);
        (env, deps, mux)
    }

    fn create(deps: &Deps, name: &str) -> Context {
        contexts::create_context(&deps.cfg, "origin", name, None).unwrap()
    }

    #[test]
    fn help() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["--help"], &deps);

        assert_eq!(run.code, 0);
    }

    #[test]
    fn version() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["--version"], &deps);

        assert_eq!(run.code, 0);
    }

    #[test]
    fn agent_docs_prints_the_spin_off_flow() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["agent-docs"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("ctx new <name> -r <repo> --detach"));
        assert!(run.out.contains("--set prompt=\""));
    }

    #[test]
    fn changelog_prints_release_sections() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["changelog"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.starts_with("# Changelog"));
        assert!(run.out.contains("## [0"));
    }

    #[test]
    fn commands_wait_for_contexts_from_the_earlier_layout_to_migrate() {
        let (env, deps, _mux) = registered();
        let old = env.cfg.contexts_dir.join("origin").join("feat");
        crate::checkout::clone(&env.cfg, "origin", &old, "feat", None, None).unwrap();

        let run = invoke(&["list"], &deps);
        assert_eq!(run.code, 1);
        assert!(run.err.contains("ctx migrate"));

        let run = invoke(&["migrate"], &deps);
        assert_eq!(run.code, 0);
        assert!(run.out.contains("migrated 1 context(s)"));

        let run = invoke(&["list"], &deps);
        assert_eq!(run.code, 0);
        assert!(run.out.contains("feat"));
    }

    #[test]
    fn new_reports_the_created_context() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["new", "feat", "-r", "origin"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created feat"));
    }

    fn two_repos() -> (TestEnv, Deps, SpyMultiplexer) {
        let (env, deps, mux) = registered();
        let tool = env.make_origin("tool", false);
        crate::testutil::git(&["branch", "release"], &tool);
        commit_file(&tool, "on-main.txt", "x\n");
        repos::add_repo(&deps.cfg, &tool.to_string_lossy(), None).unwrap();
        (env, deps, mux)
    }

    #[test]
    fn new_checks_out_every_repo_listed() {
        let (_env, deps, mux) = two_repos();

        let run = invoke(
            &["new", "feat", "-r", "origin", "-r", "tool@release"],
            &deps,
        );

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&deps.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
        assert_eq!(mux.state().opened, ["feat"]);
    }

    #[test]
    fn add_checks_out_a_repo_in_a_running_context() {
        let (_env, deps, mux) = two_repos();
        create(&deps, "feat");
        mux.state().running.push("feat".to_string());

        let run = invoke(&["add", "feat", "tool@release"], &deps);

        assert_eq!(run.code, 0, "{}", run.err);
        assert!(run.out.contains("added tool to feat at "));
        let ctx = contexts::find_context(&deps.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        // The session is not touched.
        let state = mux.state();
        assert!(state.killed.is_empty() && state.opened.is_empty() && state.created.is_empty());
    }

    #[test]
    fn add_rejects_an_archived_context() {
        let (_env, deps, _mux) = two_repos();
        contexts::archive_context(&create(&deps, "feat")).unwrap();

        let run = invoke(&["add", "feat", "tool"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn new_bases_a_repo_on_the_branch_after_its_at() {
        let (_env, deps, _mux) = two_repos();

        let run = invoke(&["new", "feat", "-r", "tool@release"], &deps);

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&deps.cfg, "feat").unwrap();
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
    }

    #[test]
    fn new_without_a_name_generates_one() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["new", "-r", "origin"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created "));
    }

    #[test]
    fn new_opens_a_session() {
        let (_env, deps, mux) = registered();

        invoke(&["new", "feat", "-r", "origin"], &deps);

        assert_eq!(mux.state().opened, ["feat"]);
    }

    #[test]
    fn new_rejects_an_unregistered_repo() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["new", "feat", "-r", "nope"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("not registered"));
    }

    #[test]
    fn new_detach_creates_the_session_without_opening() {
        let (_env, deps, mux) = registered();

        let run = invoke(&["new", "feat", "-r", "origin", "--detach"], &deps);

        assert_eq!(run.code, 0);
        let state = mux.state();
        assert_eq!(state.created, ["feat"]);
        assert!(state.opened.is_empty());
        assert_eq!(state.values, [Some(HashMap::new())]);
    }

    #[test]
    fn new_without_repos_reports_the_created_context() {
        let env = test_env();
        let (deps, mux) = deps_for(&env);

        let run = invoke(&["new", "pad"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created pad at"));
        assert!(env.cfg.contexts_dir.join("pad/.ctx").is_dir());
        let state = mux.state();
        assert_eq!(state.opened, ["pad"]);
        assert_eq!(state.values, [Some(HashMap::new())]);
    }

    #[test]
    fn new_without_repos_or_a_name_generates_one() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["new"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("created "));
        assert_eq!(contexts::list_contexts(&env.cfg).len(), 1);
    }

    #[test]
    fn new_without_repos_detach_creates_the_session_without_opening() {
        let env = test_env();
        let (deps, mux) = deps_for(&env);

        let run = invoke(&["new", "pad", "--detach"], &deps);

        assert_eq!(run.code, 0);
        let state = mux.state();
        assert_eq!(state.created, ["pad"]);
        assert!(state.opened.is_empty());
    }

    #[test]
    fn new_without_repos_set_passes_values_to_the_session() {
        let env = test_env();
        let (deps, mux) = deps_for(&env);
        let deps = with_claude_layout(deps);

        let run = invoke(&["new", "pad", "--set", "prompt=explore x"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(
            mux.state().values,
            [Some(HashMap::from([(
                "prompt".to_string(),
                "explore x".to_string()
            )]))]
        );
    }

    #[test]
    fn new_without_repos_rejects_a_taken_name() {
        let (_env, deps, _mux) = registered();
        create(&deps, "feat");

        let run = invoke(&["new", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("is already used"));
    }

    #[test]
    fn new_takes_repos_by_flag_only() {
        let (_env, deps, _mux) = registered();

        // Argument order used before 3.0. A second positional is rejected now.
        let run = invoke(&["new", "origin", "pad"], &deps);

        assert_ne!(run.code, 0);
        assert!(contexts::list_contexts(&deps.cfg).is_empty());
    }

    #[test]
    fn new_marks_the_session_as_fresh() {
        let (_env, deps, mux) = registered();

        invoke(&["new", "feat", "-r", "origin"], &deps);

        assert_eq!(mux.state().values, [Some(HashMap::new())]);
    }

    #[test]
    fn open_marks_the_session_as_recreated() {
        let (_env, deps, mux) = registered();
        create(&deps, "feat");

        invoke(&["open", "feat"], &deps);

        assert_eq!(mux.state().values, [None]);
    }

    fn with_claude_layout(deps: Deps) -> Deps {
        let mut cfg = deps.cfg;
        cfg.layout = crate::layout::Node::Pane(crate::layout::Pane {
            builtin: Some("claude".to_string()),
            ..crate::layout::Pane::default()
        });
        Deps { cfg, mux: deps.mux }
    }

    #[test]
    fn new_set_passes_values_to_the_session() {
        let (_env, deps, mux) = registered();
        let deps = with_claude_layout(deps);

        let run = invoke(
            &["new", "feat", "-r", "origin", "--set", "prompt=explore x"],
            &deps,
        );

        assert_eq!(run.code, 0);
        assert_eq!(
            mux.state().values,
            [Some(HashMap::from([(
                "prompt".to_string(),
                "explore x".to_string()
            )]))]
        );
    }

    #[test]
    fn new_set_rejects_a_key_no_builtin_accepts() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["new", "feat", "-r", "origin", "--set", "prompt=x"], &deps);

        assert_eq!(run.code, 1);
        assert!(
            run.err
                .contains("no builtin pane in the layout accepts 'prompt'")
        );
    }

    #[test]
    fn new_set_rejects_a_malformed_assignment() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["new", "feat", "-r", "origin", "--set", "prompt"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("--set needs KEY=VALUE"));
    }

    #[test]
    fn new_set_rejects_a_repeated_key() {
        let (_env, deps, _mux) = registered();
        let deps = with_claude_layout(deps);

        let run = invoke(
            &[
                "new", "feat", "-r", "origin", "--set", "prompt=a", "--set", "prompt=b",
            ],
            &deps,
        );

        assert_eq!(run.code, 1);
        assert!(run.err.contains("'prompt' twice"));
    }

    #[test]
    fn new_rejects_an_invalid_name() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["new", "feat~1", "-r", "origin"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("valid branch name"));
    }

    #[test]
    fn open_opens_the_context_session() {
        let (_env, deps, mux) = registered();
        create(&deps, "feat");

        let run = invoke(&["open", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(mux.state().opened, ["feat"]);
    }

    #[test]
    fn open_unarchives_an_archived_context() {
        let (_env, deps, mux) = registered();
        contexts::archive_context(&create(&deps, "feat")).unwrap();

        let run = invoke(&["open", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("unarchived feat"));
        assert_eq!(mux.state().opened, ["feat"]);
        assert!(contexts::list_archived(&deps.cfg).is_empty());
        assert!(
            contexts::find_context(&deps.cfg, "feat")
                .unwrap()
                .path
                .exists()
        );
    }

    #[test]
    fn open_rejects_an_unknown_context() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["open", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn list_without_contexts() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["list"], &deps);

        assert_eq!(run.out, "no contexts\n");
    }

    #[test]
    fn list_shows_each_context() {
        let (_env, deps, _mux) = registered();
        create(&deps, "feat");

        let run = invoke(&["list"], &deps);

        let lines: Vec<&str> = run.out.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        let row: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(header, ["NAME", "REPO", "BRANCH", "STATUS"]);
        assert_eq!(row, ["feat", "origin", "feat"]);
    }

    #[test]
    fn list_adds_a_column_per_status_column() {
        let (_env, mut deps, _mux) = registered();
        deps.cfg.status = vec![crate::config::StatusColumn {
            name: "claude".to_string(),
            command: Some("echo working".to_string()),
            builtin: None,
            interval: None,
        }];
        create(&deps, "feat");

        let run = invoke(&["list"], &deps);

        let lines: Vec<&str> = run.out.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        let row: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(header, ["NAME", "REPO", "BRANCH", "STATUS", "CLAUDE"]);
        assert_eq!(row, ["feat", "origin", "feat", "working"]);
    }

    #[test]
    fn list_gives_each_checkout_a_line() {
        let (env, deps, _mux) = registered();
        let tool = env.make_origin("tool", false);
        repos::add_repo(&deps.cfg, &tool.to_string_lossy(), None).unwrap();
        let ctx = create(&deps, "feat");
        crate::checkout::clone(
            &deps.cfg,
            "tool",
            &ctx.path.join("tool"),
            "feat",
            None,
            None,
        )
        .unwrap();
        invoke(&["new", "pad"], &deps);

        let run = invoke(&["list"], &deps);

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
        let (_env, deps, _mux) = registered();
        let ctx = create(&deps, "feat");
        std::fs::write(ctx.checkouts[0].path.join("scratch.txt"), "x\n").unwrap();

        let run = invoke(&["list"], &deps);

        assert!(run.out.contains('*'));
    }

    #[test]
    fn rm_deletes_the_checkout() {
        let (_env, deps, _mux) = registered();
        let ctx = create(&deps, "feat");

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("removed feat"));
        assert!(!ctx.path.exists());
    }

    #[test]
    fn rm_kills_a_running_session() {
        let (_env, deps, mux) = registered();
        create(&deps, "feat");
        mux.state().running.push("feat".to_string());

        invoke(&["rm", "feat"], &deps);

        assert_eq!(mux.state().killed, ["feat"]);
    }

    #[test]
    fn rm_of_the_current_context_removes_before_the_kill() {
        // Killing our own session ends this process; the removal must land first.
        let (_env, deps, mux) = registered();
        let ctx = create(&deps, "feat");
        {
            let mut state = mux.state();
            state.running.push("feat".to_string());
            state.current = Some("feat".to_string());
        }

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(!ctx.path.exists());
        let state = mux.state();
        assert_eq!(state.killed, ["feat"]);
        assert_eq!(state.path_present_at_kill, Some(false));
    }

    #[test]
    fn rm_kills_the_session_even_when_removal_fails() {
        use std::os::unix::fs::PermissionsExt;

        let (_env, deps, mux) = registered();
        let ctx = create(&deps, "feat");
        mux.state().running.push("feat".to_string());
        // A read-only directory inside the checkout makes the delete fail
        // half-way: its contents cannot be unlinked.
        let locked = ctx.path.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("pin"), "x\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let run = invoke(&["rm", "--force", "feat"], &deps);

        // Unlock the leftover so the temp dir can be cleaned up.
        let leftover = ctx.path.with_file_name("feat.deleting").join("locked");
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_ne!(run.code, 0);
        assert_eq!(mux.state().killed, ["feat"]);
    }

    #[test]
    fn rm_keeps_the_session_when_the_context_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;

        let (_env, deps, mux) = registered();
        let ctx = create(&deps, "feat");
        mux.state().running.push("feat".to_string());
        // Nothing can be renamed in a read-only directory.
        let parent = ctx.path.parent().unwrap();
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o555)).unwrap();

        let run = invoke(&["rm", "--force", "feat"], &deps);

        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_ne!(run.code, 0);
        assert!(mux.state().killed.is_empty());
        assert!(contexts::find_context(&deps.cfg, "feat").is_ok());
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

        let (_env, deps, mux) = registered();
        create(&deps, "feat");
        mux.state().running.push("feat".to_string());
        let (mut out, mut err) = (BrokenPipe, Vec::new());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };

        let result = remove_one(&deps, &mut io, "feat", false);

        assert!(result.is_err(), "the broken pipe must still surface");
        assert_eq!(mux.state().killed, ["feat"]);
    }

    #[test]
    fn rm_refuses_unpushed_work() {
        let (_env, deps, _mux) = registered();
        let ctx = create(&deps, "feat");
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("unpushed commit"));
        assert!(ctx.path.exists());
    }

    #[test]
    fn rm_force_overrides_the_guard() {
        let (_env, deps, _mux) = registered();
        let ctx = create(&deps, "feat");
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");

        let run = invoke(&["rm", "--force", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(!ctx.path.exists());
    }

    #[test]
    fn rm_archived_deletes_the_archived_checkout() {
        let (_env, deps, _mux) = registered();
        let archived = create(&deps, "feat");
        contexts::archive_context(&archived).unwrap();

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(!archived.path.exists());
    }

    #[test]
    fn rm_archived_kills_a_lingering_session() {
        let (_env, deps, mux) = registered();
        contexts::archive_context(&create(&deps, "feat")).unwrap();
        mux.state().running.push("feat".to_string());

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(mux.state().killed, ["feat"]);
    }

    #[test]
    fn rm_archived_refuses_unpushed_work() {
        let (_env, deps, _mux) = registered();
        let ctx = create(&deps, "feat");
        commit_file(&ctx.checkouts[0].path, "work.txt", "x\n");
        contexts::archive_context(&ctx).unwrap();

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("unpushed commit"));
    }

    #[test]
    fn rm_rejects_an_unknown_context() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["rm", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn archive_marks_the_context_and_kills_its_session() {
        let (_env, deps, mux) = registered();
        let ctx = create(&deps, "feat");
        mux.state().running.push("feat".to_string());

        let run = invoke(&["archive", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("archived feat"));
        assert_eq!(mux.state().killed, ["feat"]);
        assert_eq!(
            contexts::find_archived(&deps.cfg, "feat").unwrap().path,
            ctx.path
        );
        assert!(contexts::find_context(&deps.cfg, "feat").is_err());
    }

    #[test]
    fn archive_rejects_an_unknown_context() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["archive", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn list_archived_without_archived_contexts() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["list", "--archived"], &deps);

        assert_eq!(run.out, "no archived contexts\n");
    }

    #[test]
    fn list_archived_shows_archived_contexts_only() {
        let (_env, deps, _mux) = registered();
        contexts::archive_context(&create(&deps, "cold")).unwrap();
        create(&deps, "hot");

        let run = invoke(&["list", "--archived"], &deps);

        let lines: Vec<&str> = run.out.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        let row: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(header, ["NAME", "REPO", "ARCHIVED", "STATUS"]);
        assert_eq!(&row[..4], ["cold", "origin", "Just", "now"]);
    }

    #[test]
    fn archive_empty_deletes_all_archived_contexts() {
        let (_env, deps, _mux) = registered();
        contexts::archive_context(&create(&deps, "cold")).unwrap();
        let kept = create(&deps, "hot");

        let run = invoke(&["archive", "--empty"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("emptied archive (1 context(s))"));
        assert!(contexts::list_archived(&deps.cfg).is_empty());
        assert!(kept.path.exists());
    }

    #[test]
    fn archive_empty_rejects_names() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["archive", "--empty", "feat"], &deps);

        assert_eq!(run.code, 2);
    }

    #[test]
    fn prune_deletes_archives_past_the_cutoff() {
        let (_env, deps, _mux) = registered();
        let old = create(&deps, "old");
        contexts::archive_context(&old).unwrap();
        let fresh = create(&deps, "fresh");
        contexts::archive_context(&fresh).unwrap();
        contexts::backdate_archived(&old, std::time::Duration::from_secs(31 * 24 * 60 * 60));

        let run = invoke(&["prune"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("pruned 1 archived context(s)"));
        assert_eq!(contexts::list_archived(&deps.cfg), vec![fresh]);
    }

    #[test]
    fn unarchive_restores_the_context_without_opening() {
        let (_env, deps, mux) = registered();
        contexts::archive_context(&create(&deps, "feat")).unwrap();

        let run = invoke(&["unarchive", "feat"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("unarchived feat"));
        assert!(mux.state().opened.is_empty());
        assert!(
            contexts::find_context(&deps.cfg, "feat")
                .unwrap()
                .path
                .exists()
        );
    }

    #[test]
    fn unarchive_rejects_an_unknown_context() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["unarchive", "feat"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no archived context 'feat'"));
    }

    #[test]
    fn rename_keeps_the_directory_and_the_session() {
        let (_env, deps, mux) = registered();
        let ctx = create(&deps, "feat");
        mux.state().running.push("feat".to_string());

        let run = invoke(&["rename", "feat", "better"], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("renamed feat to better"));
        assert_eq!(mux.state().running, ["feat"]);
        assert!(mux.state().killed.is_empty());
        let renamed = contexts::find_context(&deps.cfg, "better").unwrap();
        assert_eq!(renamed.path, ctx.path);
        assert_eq!(
            crate::checkout::current_branch(&renamed.checkouts[0].path),
            "feat"
        );
    }

    #[test]
    fn rename_works_on_archived_contexts() {
        let (_env, deps, _mux) = registered();
        contexts::archive_context(&create(&deps, "feat")).unwrap();

        let run = invoke(&["rename", "feat", "better"], &deps);

        assert_eq!(run.code, 0);
        assert!(contexts::find_archived(&deps.cfg, "better").is_ok());
        assert!(contexts::list_contexts(&deps.cfg).is_empty());
    }

    #[test]
    fn rename_rejects_a_taken_name() {
        let (_env, deps, _mux) = registered();
        let ctx = create(&deps, "feat");
        create(&deps, "other");

        let run = invoke(&["rename", "feat", "other"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("is already used"));
        assert!(ctx.path.exists());
    }

    #[test]
    fn rename_rejects_an_unknown_context() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["rename", "feat", "better"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("no context 'feat'"));
    }

    #[test]
    fn repo_add_registers() {
        let env = test_env();
        let origin = env.origin();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["repo", "add", &origin.to_string_lossy()], &deps);

        assert_eq!(run.code, 0);
        assert!(run.out.contains("registered 'origin'"));
    }

    #[test]
    fn repo_add_asks_for_credentials_an_https_clone_needs() {
        let env = test_env();
        let origin = env.origin();
        let _git = env.https_git(&origin);
        let askpass = env.root().join("askpass");
        std::fs::write(&askpass, "#!/bin/sh\necho s3cret\n").unwrap();
        std::fs::set_permissions(
            &askpass,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let _askpass = crate::testutil::push_env("GIT_ASKPASS", &askpass.to_string_lossy());
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["repo", "add", "https://git@example.com/proj"], &deps);

        assert_eq!(run.code, 0, "{}", run.err);
        assert!(run.out.contains("registered 'proj'"));
        assert_eq!(repos::repo_names(&env.cfg), ["proj"]);
    }

    #[test]
    fn repo_add_reports_a_clone_that_stays_unauthenticated() {
        let env = test_env();
        let origin = env.origin();
        let _git = env.https_git(&origin);
        let _prompt = crate::testutil::push_env("GIT_TERMINAL_PROMPT", "0");
        let _askpass = crate::testutil::push_env("GIT_ASKPASS", "");
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["repo", "add", "https://git@example.com/proj"], &deps);

        assert_ne!(run.code, 0);
        assert!(run.err.contains("terminal prompts disabled"), "{}", run.err);
        assert_eq!(repos::repo_names(&env.cfg), Vec::<String>::new());
    }

    #[test]
    fn repo_list_hides_passwords() {
        let env = test_env();
        let origin = env.origin();
        let _git = env.https_git(&origin);
        let (deps, _mux) = deps_for(&env);
        invoke(
            &["repo", "add", "https://git:s3cret@example.com/proj"],
            &deps,
        );

        let run = invoke(&["repo", "list"], &deps);

        assert!(!run.out.contains("s3cret"), "{}", run.out);
    }

    #[test]
    fn repo_list_shows_name_and_url() {
        let env = test_env();
        let origin = env.origin();
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["repo", "list"], &deps);

        assert_eq!(run.out, format!("origin\t{}\n", origin.display()));
    }

    #[test]
    fn repo_rm_unregisters() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["repo", "rm", "origin"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(invoke(&["repo", "list"], &deps).out, "");
    }

    #[test]
    fn repo_rm_rejects_unregistered() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["repo", "rm", "nope"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("not registered"));
    }

    #[test]
    fn repo_default_sets_and_shows() {
        let (_env, deps, _mux) = registered();

        let run = invoke(&["repo", "default", "origin"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(invoke(&["repo", "default"], &deps).out, "origin\n");
    }

    #[test]
    fn repo_default_takes_several() {
        let (_env, deps, _mux) = two_repos();

        let run = invoke(&["repo", "default", "tool,origin"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(run.out, "default repos: origin, tool\n");
        assert_eq!(invoke(&["repo", "default"], &deps).out, "origin\ntool\n");
    }

    #[test]
    fn new_adds_named_repos_to_the_defaults() {
        let (_env, deps, _mux) = two_repos();
        invoke(&["repo", "default", "origin"], &deps);

        let run = invoke(&["new", "feat", "-r", "tool@release"], &deps);

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&deps.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
    }

    #[test]
    fn new_no_defaults_leaves_the_defaults_out() {
        let (_env, deps, _mux) = two_repos();
        invoke(&["repo", "default", "origin"], &deps);

        invoke(&["new", "pad", "--no-defaults"], &deps);
        invoke(&["new", "feat", "--no-defaults", "-r", "tool"], &deps);

        let repos = |name| contexts::find_context(&deps.cfg, name).unwrap().repos();
        assert_eq!(repos("pad"), "");
        assert_eq!(repos("feat"), "tool");
    }

    #[test]
    fn new_without_repos_named_gets_the_defaults() {
        let (_env, deps, _mux) = two_repos();
        invoke(&["repo", "default", "origin", "tool"], &deps);

        let run = invoke(&["new", "feat"], &deps);

        assert_eq!(run.code, 0, "{}", run.err);
        let ctx = contexts::find_context(&deps.cfg, "feat").unwrap();
        assert_eq!(ctx.repos(), "origin, tool");
    }

    #[test]
    fn repo_default_clear() {
        let (_env, deps, _mux) = registered();
        invoke(&["repo", "default", "origin"], &deps);

        let run = invoke(&["repo", "default", "--clear"], &deps);

        assert_eq!(run.code, 0);
        assert_eq!(
            invoke(&["repo", "default"], &deps).out,
            "no default repos\n"
        );
    }

    #[test]
    fn repo_default_rejects_unregistered() {
        let env = test_env();
        let (deps, _mux) = deps_for(&env);

        let run = invoke(&["repo", "default", "nope"], &deps);

        assert_eq!(run.code, 1);
        assert!(run.err.contains("not registered"));
    }
}
