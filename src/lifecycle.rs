//! Operations on a context that involve its checkouts or its session:
//! create, add repos, open, archive, delete. The multiplexer is reached
//! only through the `Multiplexer` trait.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::builtins::Place;
use crate::checkout;
use crate::config::Config;
use crate::contexts::{self, Context};
use crate::errors::{Result, msg};
use crate::multiplexer::{Multiplexer, Session};

pub use crate::builtins::Launch;
use crate::proc::carry_env;
use crate::repos;

/// A repo to check out in a context, with an optional base branch for
/// its work branch (default: the repo's default branch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSpec {
    pub repo: String,
    pub base: Option<String>,
}

impl RepoSpec {
    /// Parse `<repo>` or `<repo>@<base>`.
    pub fn parse(raw: &str) -> RepoSpec {
        let (repo, base) = match raw.split_once('@') {
            Some((repo, base)) => (repo, Some(base.to_string())),
            None => (raw, None),
        };
        RepoSpec {
            repo: repo.to_string(),
            base,
        }
    }
}

/// Mirror refreshes that are already running, keyed by repo.
pub type Refreshes = HashMap<String, repos::Refresh>;

/// Work in a checkout that exists nowhere else. Deleting the context
/// loses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsaved {
    Uncommitted { repo: String },
    Unpushed { repo: String, commits: usize },
}

impl std::fmt::Display for Unsaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsaved::Uncommitted { repo } => write!(f, "uncommitted changes in {repo}"),
            Unsaved::Unpushed { repo, commits } => {
                write!(f, "{commits} unpushed commit(s) in {repo}")
            }
        }
    }
}

/// The unsaved work in every checkout of the context.
pub fn unsaved_work(ctx: &Context) -> Result<Vec<Unsaved>> {
    let mut unsaved = Vec::new();
    for checkout in &ctx.checkouts {
        let repo = &checkout.repo;
        if checkout::is_dirty(&checkout.path)? {
            unsaved.push(Unsaved::Uncommitted { repo: repo.clone() });
        }
        let commits = checkout::unpushed_commits(&checkout.path)?.len();
        if commits > 0 {
            unsaved.push(Unsaved::Unpushed {
                repo: repo.clone(),
                commits,
            });
        }
    }
    Ok(unsaved)
}

/// The context as a builtin sees it.
pub fn place(ctx: &Context) -> Place {
    Place {
        dir: ctx.path.clone(),
        checkouts: ctx.checkouts.iter().map(|c| c.path.clone()).collect(),
        env_file: crate::envfile::context_file(&ctx.path),
    }
}

/// A context whose deletion has begun: listings no longer show it, but its
/// files and its session still exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    ctx: Context,
    doomed: PathBuf,
}

/// The operations on a context that involve its checkouts or its session.
#[derive(Clone)]
pub struct ContextLifecycle {
    cfg: Arc<Config>,
    mux: Arc<dyn Multiplexer>,
}

impl ContextLifecycle {
    pub fn new(cfg: Arc<Config>, mux: Arc<dyn Multiplexer>) -> ContextLifecycle {
        ContextLifecycle { cfg, mux }
    }

    /// Whether opening a context returns control instead of taking over
    /// the terminal.
    pub fn opens_in_place(&self) -> bool {
        self.mux.can_open_in_place()
    }

    /// Create a context with one checkout per spec; `specs` may be empty.
    /// `refreshes` is used as in `checkout::clone`. The context has no
    /// session yet.
    pub fn create(&self, specs: &[RepoSpec], name: &str, refreshes: &Refreshes) -> Result<Context> {
        self.check_specs(specs)?;
        let (ctx, branch) = contexts::claim(&self.cfg, name)?;
        if let Err(err) = self.clone_all(&ctx.path, &branch, specs, refreshes) {
            // Remove a partial context so the name is free for a retry.
            let _ = contexts::remove_context(&ctx);
            return Err(err);
        }
        let ctx = contexts::reload(&ctx);
        crate::envfile::write(&self.cfg, &ctx)?;
        contexts::touch(&ctx);
        Ok(ctx)
    }

    /// Check out more repos in a live context, on the branch its existing
    /// checkouts are on, and tell the layout's builtins about them.
    pub fn add_repos(
        &self,
        ctx: &Context,
        specs: &[RepoSpec],
        refreshes: &Refreshes,
    ) -> Result<Context> {
        self.check_specs(specs)?;
        for spec in specs {
            if ctx.path.join(&spec.repo).exists() {
                return msg(format!("'{}' already has '{}'", ctx.name, spec.repo));
            }
        }
        // Use the branch the existing checkouts are on: the user may have
        // moved them off the branch they were created on.
        let branch = ctx
            .checkouts
            .iter()
            .map(|checkout| checkout::current_branch(&checkout.path))
            .find(|branch| !branch.is_empty())
            .unwrap_or_else(|| contexts::first_branch(&self.cfg, ctx));
        // A failed clone removes its own directory. Successful clones are kept.
        let cloned = self.clone_all(&ctx.path, &branch, specs, refreshes);
        let grown = contexts::reload(ctx);
        crate::envfile::write(&self.cfg, &grown)?;
        // Include the clones that succeeded even if another clone failed.
        let added: Vec<PathBuf> = grown
            .checkouts
            .iter()
            .filter(|checkout| specs.iter().any(|spec| spec.repo == checkout.repo))
            .map(|checkout| checkout.path.clone())
            .collect();
        for builtin in crate::layout::builtins_used(&self.cfg.layout) {
            builtin.checkouts_added(&added);
        }
        cloned?;
        Ok(grown)
    }

    /// Open the context's session, creating it if it does not exist.
    /// `launch` only has an effect when this call creates the session.
    ///
    /// An archived context is unarchived first, and `on_unarchived` is
    /// called before the session opens: opening may not return until the
    /// user leaves the session, or at all.
    pub fn open(&self, ctx: &Context, launch: Launch, on_unarchived: impl FnOnce()) -> Result<()> {
        if contexts::is_archived(ctx) {
            contexts::unarchive_context(ctx)?;
            on_unarchived();
        }
        self.enter(ctx, launch)
    }

    /// Create the context's session without attaching to it.
    pub fn start(&self, ctx: &Context, launch: Launch) -> Result<()> {
        self.forget_dead_session(ctx);
        self.mux.create(&self.session(ctx, launch))?;
        Ok(())
    }

    /// A session that ended without its tool noticing leaves the tool's
    /// last status behind. It must not show as the status of a new session.
    fn forget_dead_session(&self, ctx: &Context) {
        if !self.mux.is_running(&ctx.dir_name()) {
            crate::status::set_agent_status(&ctx.path, None);
        }
    }

    /// Which of the contexts has the session this process runs inside.
    pub fn current(&self, ctxs: &[Context]) -> Option<usize> {
        let keys: Vec<String> = ctxs.iter().map(Context::dir_name).collect();
        self.mux.current(&keys)
    }

    fn is_current(&self, key: &str) -> bool {
        self.mux.current(&[key.to_string()]).is_some()
    }

    fn enter(&self, ctx: &Context, launch: Launch) -> Result<()> {
        // Before, not after: an attach that takes over the terminal only
        // returns when the user detaches.
        contexts::touch(ctx);
        self.forget_dead_session(ctx);
        self.mux.open(&self.session(ctx, launch))?;
        Ok(())
    }

    /// The session of the context.
    fn session(&self, ctx: &Context, launch: Launch) -> Session {
        let mut env = vec![(
            crate::envfile::SESSION_VARIABLE.to_string(),
            crate::envfile::context_file(&ctx.path)
                .to_string_lossy()
                .into_owned(),
        )];
        // ctx commands run inside the session must read the same config file
        // as this process.
        if let Some(config) = crate::proc::env_var(crate::config::CONFIG_VARIABLE)
            && !config.is_empty()
        {
            env.push((crate::config::CONFIG_VARIABLE.to_string(), config));
        }
        let place = place(ctx);
        Session {
            // The directory name, so that a rename leaves the session alone.
            key: ctx.dir_name(),
            cwd: ctx.path.clone(),
            scratch: contexts::meta_dir(&ctx.path).join("session"),
            env,
            panes: crate::layout::resolve_layout(&self.cfg.layout, launch, &place),
        }
    }

    /// Archive the context and end its session.
    pub fn archive(&self, ctx: &Context) -> Result<()> {
        contexts::archive_context(ctx)?;
        if self.mux.exists(&ctx.dir_name()) {
            if self.is_current(&ctx.dir_name()) {
                self.switch_away(ctx);
            }
            // Kill last: killing our own session ends this process, so
            // nothing after the kill is guaranteed to run.
            self.mux.kill(&ctx.dir_name())?;
        }
        Ok(())
    }

    /// Take the context out of the listings. This is instant; deleting the
    /// files is not, so it is `finish_delete`'s part.
    pub fn begin_delete(&self, ctx: &Context) -> Result<Deletion> {
        let doomed = contexts::stage_removal(ctx)?;
        Ok(Deletion {
            ctx: ctx.clone(),
            doomed,
        })
    }

    /// Delete the context, its files and its session.
    pub fn delete(&self, ctx: &Context) -> Result<()> {
        self.finish_delete(self.begin_delete(ctx)?, || {})
    }

    /// Delete the context's files and end its session. `on_deleted` runs
    /// once the files are gone. Ending the session can end this process,
    /// so code after this call may not run.
    pub fn finish_delete(&self, deletion: Deletion, on_deleted: impl FnOnce()) -> Result<()> {
        let Deletion { ctx, doomed } = deletion;
        let key = ctx.dir_name();
        let session = self.mux.exists(&key);
        let own = session && self.is_current(&key);
        // End another session first, so that nothing in it writes into the
        // directory while it is deleted.
        let killed = if session && !own {
            self.mux.kill(&key)
        } else {
            Ok(())
        };
        // Delete the files even if ending the session failed.
        let deleted = contexts::finish_removal(&doomed);
        if deleted.is_ok() {
            on_deleted();
        }
        if own {
            self.switch_away(&ctx);
            // Kill even if deleting the files failed.
            self.mux.kill(&key)?;
        }
        deleted?;
        killed?;
        Ok(())
    }

    /// Take every archived context out of the listings, see `begin_delete`.
    pub fn begin_empty_archive(&self) -> Result<Vec<Deletion>> {
        self.begin_delete_all(&contexts::list_archived(&self.cfg))
    }

    /// Take the archived contexts that are old enough to prune as of `now`
    /// out of the listings, see `begin_delete`.
    pub fn begin_prune(&self, now: SystemTime) -> Result<Vec<Deletion>> {
        self.begin_delete_all(&contexts::prunable(&self.cfg, now))
    }

    /// Delete every archived context; how many went.
    pub fn empty_archive(&self) -> Result<usize> {
        self.finish_delete_all(self.begin_empty_archive()?)
    }

    /// Delete the archived contexts that are old enough to prune as of
    /// `now`; how many went.
    pub fn prune_archive(&self, now: SystemTime) -> Result<usize> {
        self.finish_delete_all(self.begin_prune(now)?)
    }

    fn begin_delete_all(&self, ctxs: &[Context]) -> Result<Vec<Deletion>> {
        ctxs.iter().map(|ctx| self.begin_delete(ctx)).collect()
    }

    fn finish_delete_all(&self, deletions: Vec<Deletion>) -> Result<usize> {
        let count = deletions.len();
        // Listings show none of them any more, so finish them all even if
        // one fails.
        let mut failed = Ok(());
        for deletion in deletions {
            let done = self.finish_delete(deletion, || {});
            failed = failed.and(done);
        }
        failed.map(|()| count)
    }

    /// Move the client to the most recent other context, preferring one
    /// with a running session over starting one.
    /// Killing the session a client is attached to would close the client.
    fn switch_away(&self, ctx: &Context) {
        let mut stopped = None;
        for other in contexts::list_contexts(&self.cfg) {
            if other.path == ctx.path {
                continue;
            }
            if !self.mux.is_running(&other.dir_name()) {
                stopped.get_or_insert(other);
            } else if self.enter(&other, Launch::Resume).is_ok() {
                return;
            }
        }
        // Start one at most: a switch that keeps failing would otherwise
        // leave a new session behind for every context.
        if let Some(other) = stopped {
            let _ = self.enter(&other, Launch::Resume);
        }
    }

    fn check_specs(&self, specs: &[RepoSpec]) -> Result<()> {
        for (index, spec) in specs.iter().enumerate() {
            if spec.repo.is_empty() || spec.base.as_deref() == Some("") {
                return msg("a repo is written <repo> or <repo>@<branch>, with neither part empty");
            }
            repos::registered(&self.cfg, &spec.repo)?;
            if specs[..index].iter().any(|other| other.repo == spec.repo) {
                return msg(format!("repo '{}' is given twice", spec.repo));
            }
        }
        Ok(())
    }

    /// Clone every spec's repo into the context at `path`, in parallel.
    /// Each clone mostly waits on its own remote.
    fn clone_all(
        &self,
        path: &Path,
        branch: &str,
        specs: &[RepoSpec],
        refreshes: &Refreshes,
    ) -> Result<()> {
        let cfg = &self.cfg;
        std::thread::scope(|scope| {
            let clones: Vec<_> = specs
                .iter()
                .map(|spec| {
                    scope.spawn(carry_env(move || {
                        checkout::clone(
                            cfg,
                            &spec.repo,
                            &path.join(&spec.repo),
                            branch,
                            spec.base.as_deref(),
                            refreshes.get(&spec.repo),
                        )
                    }))
                })
                .collect();
            clones.into_iter().try_for_each(|clone| {
                clone
                    .join()
                    .unwrap_or_else(|_| msg("a checkout failed unexpectedly"))
            })
        })
    }
}

/// Contexts for tests where the session does not matter.
#[cfg(test)]
pub mod fixtures {
    use super::*;

    /// `ContextLifecycle::create`.
    pub fn create(
        cfg: &Config,
        specs: &[RepoSpec],
        name: &str,
        refreshes: &Refreshes,
    ) -> Result<Context> {
        let mux = crate::multiplexers::fake::FakeMux::default();
        ContextLifecycle::new(Arc::new(cfg.clone()), Arc::new(mux)).create(specs, name, refreshes)
    }

    /// `ContextLifecycle::add_repos`.
    pub fn add_repos(
        cfg: &Config,
        ctx: &Context,
        specs: &[RepoSpec],
        refreshes: &Refreshes,
    ) -> Result<Context> {
        let mux = crate::multiplexers::fake::FakeMux::default();
        ContextLifecycle::new(Arc::new(cfg.clone()), Arc::new(mux)).add_repos(ctx, specs, refreshes)
    }

    /// A test config with the repo `origin` registered and the context
    /// `feat`, which has a checkout of it.
    pub fn one_context() -> (crate::config::fixtures::TestEnv, Context) {
        let (env, _origin) = crate::repos::fixtures::registered();
        let ctx = create_context(&env.cfg, "origin", "feat", None).unwrap();
        (env, ctx)
    }

    /// The context `name` with a checkout of `repo`.
    pub fn context(env: &crate::config::fixtures::TestEnv, repo: &str, name: &str) -> Context {
        create_context(&env.cfg, repo, name, None).unwrap()
    }

    /// The path of the context's only checkout.
    pub fn co(ctx: &Context) -> &std::path::Path {
        let [checkout] = ctx.checkouts.as_slice() else {
            panic!("{} holds {} checkouts", ctx.name, ctx.checkouts.len());
        };
        &checkout.path
    }

    /// A context with one repo.
    pub fn create_context(
        cfg: &Config,
        repo: &str,
        name: &str,
        base: Option<&str>,
    ) -> Result<Context> {
        let spec = RepoSpec {
            repo: repo.to_string(),
            base: base.map(str::to_string),
        };
        create(cfg, &[spec], name, &Refreshes::new())
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::fixtures::{co, context};
    use super::*;
    use crate::config::fixtures::{TestEnv, test_env};
    use crate::contexts::*;
    use crate::errors::CtxError;
    use crate::git::fixtures::{
        commit_file, commit_lfs_file, git, lfs_available, make_origin, origin_repo,
    };
    use crate::multiplexers::fake::{Call, FakeMux};
    use crate::repos::fixtures::{registered, two_repos};

    fn specs(raw: &[&str]) -> Vec<RepoSpec> {
        raw.iter().map(|raw| RepoSpec::parse(raw)).collect()
    }

    #[test]
    fn create_checks_out_the_repo() {
        let (env, _origin) = registered();

        let ctx = context(&env, "origin", "feat");

        assert_eq!(ctx.path, env.cfg.contexts_dir.join("feat"));
        assert_eq!(co(&ctx), ctx.path.join("origin"));
        assert!(co(&ctx).join("README.md").exists());
    }

    #[test]
    fn create_starts_a_branch_named_after_the_context() {
        let (env, _origin) = registered();

        let ctx = context(&env, "origin", "feat");

        assert_eq!(checkout::current_branch(co(&ctx)), "feat");
    }

    #[test]
    fn create_adopts_an_existing_local_branch() {
        // "main" already exists in the fresh clone as its default branch. The
        // context checks it out instead of failing to create a branch of that name.
        let (env, _origin) = registered();

        let ctx = context(&env, "origin", "main");

        assert_eq!(checkout::current_branch(co(&ctx)), "main");
        // No second branch was forked; the existing one is all there is.
        assert_eq!(
            git(&["branch", "--format=%(refname:short)"], co(&ctx)),
            "main"
        );
    }

    #[test]
    fn create_applies_the_branch_prefix() {
        let (mut env, _origin) = registered();
        env.cfg.branch_prefix = "mb/".to_string();

        let ctx = context(&env, "origin", "feat");

        assert_eq!(checkout::current_branch(co(&ctx)), "mb/feat");
    }

    #[test]
    fn create_slugs_whitespace_in_the_name() {
        let (env, _origin) = registered();

        let ctx = context(&env, "origin", " two \t words ");

        assert_eq!(ctx.name, "two-words");
        assert_eq!(ctx.path, env.cfg.contexts_dir.join("two-words"));
        assert_eq!(checkout::current_branch(co(&ctx)), "two-words");
        // The name as typed still resolves the context.
        assert_eq!(find_context(&env.cfg, "two words").unwrap(), ctx);
        assert_eq!(find_any(&env.cfg, "two words").unwrap(), ctx);
    }

    #[test]
    fn create_rejects_a_name_slugging_to_a_taken_one() {
        let (env, _origin) = registered();
        context(&env, "origin", "two-words");

        let err = create_context(&env.cfg, "origin", "two words", None).expect_err("must reject");

        assert!(err.to_string().contains("'two-words' is already used"));
    }

    #[test]
    fn create_smudges_lfs_files_from_the_mirror() {
        if !lfs_available() {
            return;
        }
        let env = test_env();
        let origin = origin_repo(env.root());
        commit_lfs_file(&origin, "data.bin", "payload\n");
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        // Only the mirror's LFS store may serve the checkout.
        std::fs::remove_dir_all(origin.join(".git").join("lfs")).unwrap();

        let ctx = context(&env, "origin", "feat");

        assert_eq!(
            std::fs::read_to_string(co(&ctx).join("data.bin")).unwrap(),
            "payload\n"
        );
    }

    #[test]
    fn failed_clone_leaves_nothing_behind() {
        if !lfs_available() {
            return;
        }
        let env = test_env();
        let origin = origin_repo(env.root());
        commit_lfs_file(&origin, "data.bin", "x\n");
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        // A mirror missing LFS objects fails the clone's checkout; the explicit
        // base skips the mirror update that would repopulate the store.
        std::fs::remove_dir_all(repos::repo_path(&env.cfg, "origin").join("lfs")).unwrap();

        let result = create_context(&env.cfg, "origin", "feat", Some("main"));

        assert!(matches!(result, Err(CtxError::Git(_))));
        assert!(!env.cfg.contexts_dir.join("feat").exists());
    }

    #[test]
    fn create_refuses_a_directory_in_the_way() {
        let (env, _origin) = registered();
        let path = env.cfg.contexts_dir.join("feat");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("keep.txt"), "x\n").unwrap();

        let err = create_context(&env.cfg, "origin", "feat", None).expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert!(path.join("keep.txt").exists());
        assert!(!meta_dir(&path).exists());
    }

    #[test]
    fn a_renamed_context_without_repos_gets_the_branch_of_its_first_name() {
        let (env, _origin) = registered();
        let empty = super::fixtures::create(&env.cfg, &[], "feat", &Refreshes::new()).unwrap();
        let renamed = rename_context(&env.cfg, &empty, "better").unwrap();
        let spec = RepoSpec {
            repo: "origin".to_string(),
            base: None,
        };

        let grown = add_repos(&env.cfg, &renamed, &[spec], &Refreshes::new()).unwrap();

        assert_eq!(checkout::current_branch(co(&grown)), "feat");
    }

    #[test]
    fn the_first_name_of_a_renamed_context_stays_taken() {
        let (env, _origin) = registered();
        let first = context(&env, "origin", "feat");
        let other = context(&env, "origin", "other");
        let renamed = rename_context(&env.cfg, &first, "better").unwrap();

        let created = create_context(&env.cfg, "origin", "feat", None).expect_err("must reject");
        let moved = rename_context(&env.cfg, &other, "feat").expect_err("must reject");

        for err in [created, moved] {
            assert_eq!(
                err.to_string(),
                "'feat' is the directory of context 'better'"
            );
        }
        // The context itself can take its first name back.
        assert_eq!(rename_context(&env.cfg, &renamed, "feat").unwrap(), first);
    }

    #[test]
    fn create_rejects_an_empty_name() {
        let (env, _origin) = registered();

        for name in ["", "   "] {
            let err = create_context(&env.cfg, "origin", name, None).expect_err("must reject");
            assert!(err.to_string().contains("must not be empty"));
        }
    }

    #[test]
    fn create_rejects_path_like_names() {
        let (env, _origin) = registered();

        for name in ["a/b", ".", ".."] {
            let err = create_context(&env.cfg, "origin", name, None).expect_err("must reject");
            assert!(err.to_string().contains("single path component"));
        }
        assert_eq!(list_contexts(&env.cfg), vec![]);
    }

    #[test]
    fn create_rejects_an_option_like_name() {
        let (env, _origin) = registered();

        for name in ["-feat", ".hidden"] {
            let err = create_context(&env.cfg, "origin", name, None).expect_err("must reject");
            assert!(err.to_string().contains("must not start with '-' or '.'"));
        }
    }

    #[test]
    fn create_rejects_names_unfit_for_branches() {
        let (env, _origin) = registered();

        for name in ["feat~1", "a..b", "what?", "feat.lock"] {
            let err = create_context(&env.cfg, "origin", name, None).expect_err("must reject");
            assert!(err.to_string().contains("valid branch name"));
        }
        assert_eq!(list_contexts(&env.cfg), vec![]);
    }

    #[test]
    fn create_points_the_remote_at_the_registered_url() {
        let (env, origin) = registered();

        let ctx = context(&env, "origin", "feat");

        assert_eq!(
            git(&["remote", "get-url", "origin"], co(&ctx)),
            origin.to_string_lossy()
        );
    }

    #[test]
    fn create_includes_the_latest_origin_commits() {
        let (env, origin) = registered();
        commit_file(&origin, "new.txt", "x\n");

        let ctx = context(&env, "origin", "feat");

        assert!(co(&ctx).join("new.txt").exists());
    }

    #[test]
    fn create_with_a_finished_refresh_does_not_fetch() {
        let (env, origin) = registered();
        commit_file(&origin, "new.txt", "x\n");
        let refresh = repos::Refresh::default();
        refresh.finish(Ok(()));
        let refreshes = Refreshes::from([("origin".to_string(), refresh)]);

        let ctx =
            super::fixtures::create(&env.cfg, &[RepoSpec::parse("origin")], "feat", &refreshes)
                .unwrap();

        assert!(!co(&ctx).join("new.txt").exists());
    }

    #[test]
    fn create_reports_a_failed_refresh() {
        let (env, _origin) = registered();
        let refresh = repos::Refresh::default();
        refresh.finish(msg("boom"));
        let refreshes = Refreshes::from([("origin".to_string(), refresh)]);

        let err =
            super::fixtures::create(&env.cfg, &[RepoSpec::parse("origin")], "feat", &refreshes)
                .expect_err("a failed refresh must fail the create");

        assert_eq!(err.to_string(), "boom");
        assert!(!env.cfg.contexts_dir.join("feat").exists());
    }

    #[test]
    fn create_from_a_base_branch() {
        let (env, origin) = registered();
        git(&["branch", "other"], &origin);
        commit_file(&origin, "on-main.txt", "x\n");

        let ctx = create_context(&env.cfg, "origin", "feat", Some("other")).unwrap();

        assert_eq!(checkout::current_branch(co(&ctx)), "feat");
        assert!(!co(&ctx).join("on-main.txt").exists());
    }

    #[test]
    fn create_with_a_missing_base_fails_cleanly() {
        let (env, _origin) = registered();

        let err =
            create_context(&env.cfg, "origin", "feat", Some("nope")).expect_err("must reject");

        assert!(err.to_string().contains("branch 'nope' not found"));
        assert_eq!(list_contexts(&env.cfg), vec![]);
    }

    #[test]
    fn create_rejects_a_taken_name() {
        let (env, _origin) = registered();
        context(&env, "origin", "feat");

        let err = create_context(&env.cfg, "origin", "feat", None).expect_err("must reject");

        assert!(err.to_string().contains("is already used"));
    }

    #[test]
    fn create_rejects_an_unregistered_repo() {
        let env = test_env();

        let err = create_context(&env.cfg, "nope", "feat", None).expect_err("must reject");

        assert!(err.to_string().contains("not registered"));
    }

    #[test]
    fn create_from_an_empty_repo() {
        let env = test_env();
        let origin = make_origin(env.root(), "empty", true);
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        let ctx = context(&env, "empty", "feat");

        assert_eq!(checkout::current_branch(co(&ctx)), "feat");
        // Listing must not choke on the missing reflog/index of an unborn branch.
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn create_without_a_repo_makes_a_directory_holding_no_checkout() {
        let env = test_env();

        let ctx = super::fixtures::create(&env.cfg, &[], "pad", &Refreshes::new()).unwrap();

        assert_eq!(ctx.path, env.cfg.contexts_dir.join("pad"));
        assert!(ctx.checkouts.is_empty());
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn contexts_share_one_name_pool_with_or_without_a_repo() {
        let (env, _origin) = registered();
        context(&env, "origin", "feat");

        let err = super::fixtures::create(&env.cfg, &[], "feat", &Refreshes::new())
            .expect_err("must reject");
        assert!(err.to_string().contains("is already used"));

        super::fixtures::create(&env.cfg, &[], "pad", &Refreshes::new()).unwrap();
        let err = create_context(&env.cfg, "origin", "pad", None).expect_err("must reject");
        assert!(err.to_string().contains("is already used"));
    }

    #[test]
    fn create_checks_out_every_repo_on_the_context_s_branch() {
        let env = two_repos();

        let ctx = super::fixtures::create(
            &env.cfg,
            &specs(&["tool", "origin"]),
            "feat",
            &Refreshes::new(),
        )
        .unwrap();

        let repos: Vec<&str> = ctx.checkouts.iter().map(|c| c.repo.as_str()).collect();
        assert_eq!(repos, ["origin", "tool"]);
        for checkout in &ctx.checkouts {
            assert_eq!(checkout.path, ctx.path.join(&checkout.repo));
            assert_eq!(checkout::current_branch(&checkout.path), "feat");
        }
    }

    #[test]
    fn create_bases_each_repo_on_its_own_branch() {
        let env = two_repos();

        let ctx = super::fixtures::create(
            &env.cfg,
            &specs(&["origin", "tool@release"]),
            "feat",
            &Refreshes::new(),
        )
        .unwrap();

        assert!(ctx.path.join("origin").join("README.md").exists());
        assert!(!ctx.path.join("tool").join("on-main.txt").exists());
    }

    #[test]
    fn create_with_one_failing_repo_leaves_nothing_behind() {
        let env = two_repos();

        let err = super::fixtures::create(
            &env.cfg,
            &specs(&["origin", "tool@nope"]),
            "feat",
            &Refreshes::new(),
        )
        .expect_err("must reject");

        assert!(err.to_string().contains("branch 'nope' not found"));
        assert!(!env.cfg.contexts_dir.join("feat").exists());
    }

    #[test]
    fn add_checks_out_a_further_repo_beside_the_first() {
        let env = two_repos();
        let ctx = context(&env, "origin", "feat");
        std::fs::write(co(&ctx).join("wip.txt"), "x\n").unwrap();

        let grown = add_repos(&env.cfg, &ctx, &specs(&["tool"]), &Refreshes::new()).unwrap();

        assert_eq!(grown.repos(), "origin, tool");
        assert_eq!(checkout::current_branch(&grown.checkouts[1].path), "feat");
        assert!(co(&ctx).join("wip.txt").exists());
        assert_eq!(find_context(&env.cfg, "feat").unwrap(), grown);
    }

    #[test]
    fn add_gives_a_context_without_a_repo_its_first() {
        let env = two_repos();
        let ctx = super::fixtures::create(&env.cfg, &[], "pad", &Refreshes::new()).unwrap();

        let grown = add_repos(&env.cfg, &ctx, &specs(&["tool"]), &Refreshes::new()).unwrap();

        assert_eq!(checkout::current_branch(co(&grown)), "pad");
    }

    #[test]
    fn add_follows_the_branch_of_a_renamed_context() {
        let env = two_repos();
        let renamed = rename_context(&env.cfg, &context(&env, "origin", "feat"), "better").unwrap();

        let grown = add_repos(&env.cfg, &renamed, &specs(&["tool"]), &Refreshes::new()).unwrap();

        assert_eq!(checkout::current_branch(&grown.checkouts[1].path), "feat");
    }

    #[test]
    fn add_rejects_a_repo_the_context_holds() {
        let env = two_repos();
        let ctx = context(&env, "origin", "feat");

        let err = add_repos(&env.cfg, &ctx, &specs(&["origin"]), &Refreshes::new())
            .expect_err("must reject");

        assert!(err.to_string().contains("'feat' already has 'origin'"));
    }

    #[test]
    fn a_failed_add_leaves_the_context_as_it_was() {
        let env = two_repos();
        let ctx = context(&env, "origin", "feat");

        let err = add_repos(&env.cfg, &ctx, &specs(&["tool@nope"]), &Refreshes::new())
            .expect_err("must reject");

        assert!(err.to_string().contains("branch 'nope' not found"));
        assert_eq!(find_context(&env.cfg, "feat").unwrap(), ctx);
        assert!(!ctx.path.join("tool").exists());
    }

    #[test]
    fn create_rejects_an_empty_repo_or_base() {
        let env = two_repos();

        for spec in ["origin@", "@release", ""] {
            let err = super::fixtures::create(&env.cfg, &specs(&[spec]), "feat", &Refreshes::new())
                .expect_err("must reject");
            assert!(err.to_string().contains("neither part empty"), "{spec}");
        }
        assert!(!env.cfg.contexts_dir.join("feat").exists());
    }

    #[test]
    fn create_rejects_a_repo_given_twice() {
        let env = two_repos();

        let err = super::fixtures::create(
            &env.cfg,
            &specs(&["origin", "origin@release"]),
            "feat",
            &Refreshes::new(),
        )
        .expect_err("must reject");

        assert!(err.to_string().contains("'origin' is given twice"));
        assert!(!env.cfg.contexts_dir.join("feat").exists());
    }

    #[test]
    fn create_refuses_a_file_in_the_way() {
        let env = test_env();
        let path = env.cfg.contexts_dir.join("pad");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "keep").unwrap();

        let err = super::fixtures::create(&env.cfg, &[], "pad", &Refreshes::new())
            .expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
    }

    #[test]
    fn create_refuses_a_symlink_in_the_way() {
        let env = test_env();
        let path = env.cfg.contexts_dir.join("pad");
        let target = env.root().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let err = super::fixtures::create(&env.cfg, &[], "pad", &Refreshes::new())
            .expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert!(path.is_symlink());
        assert!(!meta_dir(&target).exists());
    }

    #[test]
    fn archive_keeps_the_context_name_reserved() {
        let (env, _origin) = registered();
        let archived = context(&env, "origin", "feat");
        archive_context(&archived).unwrap();

        let err = create_context(&env.cfg, "origin", "feat", None).expect_err("must reject");

        assert!(
            err.to_string()
                .contains("already used by an archived context")
        );
        assert_eq!(list_archived(&env.cfg), vec![archived]);
    }

    #[test]
    fn create_rejects_names_reserved_for_deletion() {
        let (env, _origin) = registered();

        let err =
            create_context(&env.cfg, "origin", "feat.deleting", None).expect_err("must reject");

        assert!(err.to_string().contains(".deleting"));
    }

    fn lifecycle(env: &TestEnv, mux: &FakeMux) -> ContextLifecycle {
        ContextLifecycle::new(Arc::new(env.cfg.clone()), Arc::new(mux.clone()))
    }

    /// A context with a session, and one more context with a session.
    fn two_sessions() -> (TestEnv, FakeMux, Context, Context) {
        let (env, _origin) = registered();
        let one = context(&env, "origin", "one");
        let two = context(&env, "origin", "two");
        let mux = FakeMux::default();
        mux.state().running = vec!["one".to_string(), "two".to_string()];
        (env, mux, one, two)
    }

    #[test]
    fn open_unarchives_an_archived_context() {
        let (env, _origin) = registered();
        let ctx = context(&env, "origin", "feat");
        archive_context(&ctx).unwrap();
        let mux = FakeMux::default();

        let mut unarchived = false;
        lifecycle(&env, &mux)
            .open(&ctx, Launch::Resume, || unarchived = true)
            .unwrap();

        assert!(unarchived);
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
        assert_eq!(mux.calls(), [Call::Open("feat".to_string())]);
    }

    #[test]
    fn archive_ends_the_session() {
        let (env, mux, one, _two) = two_sessions();

        lifecycle(&env, &mux).archive(&one).unwrap();

        assert!(is_archived(&one));
        assert_eq!(mux.calls(), [Call::Kill("one".to_string())]);
    }

    #[test]
    fn archive_of_the_current_session_moves_the_client_first() {
        let (env, mux, one, _two) = two_sessions();
        mux.state().current = Some("one".to_string());

        lifecycle(&env, &mux).archive(&one).unwrap();

        assert_eq!(
            mux.calls(),
            [Call::Open("two".to_string()), Call::Kill("one".to_string())]
        );
    }

    #[test]
    fn archive_of_the_only_running_session_starts_another() {
        let (env, mux, one, _two) = two_sessions();
        mux.state().running = vec!["one".to_string()];
        mux.state().current = Some("one".to_string());

        lifecycle(&env, &mux).archive(&one).unwrap();

        assert_eq!(
            mux.calls(),
            [Call::Open("two".to_string()), Call::Kill("one".to_string())]
        );
    }

    #[test]
    fn archive_of_the_current_session_prefers_a_running_one() {
        let (env, mux, one, two) = two_sessions();
        let three = context(&env, "origin", "three");
        backdate_touch(&one, std::time::Duration::from_secs(20));
        backdate_touch(&two, std::time::Duration::from_secs(10));
        mux.state().current = Some("one".to_string());
        assert_eq!(list_contexts(&env.cfg)[0], three);

        lifecycle(&env, &mux).archive(&one).unwrap();

        assert_eq!(mux.opened(), [two.dir_name()]);
    }

    #[test]
    fn a_failed_archive_keeps_the_session() {
        let (env, mux, one, _two) = two_sessions();
        archive_context(&one).unwrap();

        let err = lifecycle(&env, &mux).archive(&one);

        assert!(err.is_err());
        assert!(mux.calls().is_empty());
    }

    #[test]
    fn delete_removes_the_files_and_ends_the_session() {
        let (env, mux, one, two) = two_sessions();

        lifecycle(&env, &mux).delete(&one).unwrap();

        assert!(!one.path.exists());
        assert_eq!(list_contexts(&env.cfg).len(), 1);
        assert_eq!(mux.calls(), [Call::Kill("one".to_string())]);
        assert!(two.path.exists());
    }

    #[test]
    fn delete_of_the_current_session_kills_it_last() {
        let (env, mux, one, _two) = two_sessions();
        mux.state().current = Some("one".to_string());
        let lifecycle = lifecycle(&env, &mux);

        let deletion = lifecycle.begin_delete(&one).unwrap();
        assert!(mux.calls().is_empty());
        assert!(find_any(&env.cfg, "one").is_err());
        lifecycle.finish_delete(deletion, || {}).unwrap();

        assert_eq!(
            mux.calls(),
            [Call::Open("two".to_string()), Call::Kill("one".to_string())]
        );
    }

    #[test]
    fn unsaved_work_lists_uncommitted_changes_and_unpushed_commits() {
        let (env, _origin) = registered();
        let ctx = context(&env, "origin", "feat");
        assert_eq!(unsaved_work(&ctx).unwrap(), []);
        commit_file(co(&ctx), "new.txt", "x\n");
        std::fs::write(co(&ctx).join("README.md"), "changed\n").unwrap();

        let unsaved = unsaved_work(&ctx).unwrap();

        assert_eq!(
            unsaved,
            [
                Unsaved::Uncommitted {
                    repo: "origin".to_string()
                },
                Unsaved::Unpushed {
                    repo: "origin".to_string(),
                    commits: 1
                },
            ]
        );
        assert_eq!(unsaved[1].to_string(), "1 unpushed commit(s) in origin");
    }

    #[test]
    fn a_session_has_the_directory_name_as_its_key_after_a_rename() {
        let (env, _origin) = registered();
        let ctx = context(&env, "origin", "first");
        let renamed = rename_context(&env.cfg, &ctx, "second").unwrap();
        let mux = FakeMux::default();

        lifecycle(&env, &mux)
            .open(&renamed, Launch::Resume, || {})
            .unwrap();

        assert_eq!(mux.opened(), ["first"]);
    }

    #[test]
    fn a_session_starts_in_the_context_and_points_at_its_env_file() {
        let (env, _origin) = registered();
        let ctx = context(&env, "origin", "feat");
        let mux = FakeMux::default();

        lifecycle(&env, &mux).start(&ctx, Launch::Resume).unwrap();

        let session = mux.state().sessions[0].clone();
        assert_eq!(session.cwd, ctx.path);
        let env_file = crate::envfile::context_file(&ctx.path);
        assert!(session.env.contains(&(
            crate::envfile::SESSION_VARIABLE.to_string(),
            env_file.to_string_lossy().into_owned()
        )));
    }

    #[test]
    fn the_layout_s_builtins_are_told_of_new_checkouts() {
        let (mut env, _origin) = registered();
        env.cfg.layout = crate::layout::Node::Pane(crate::layout::Pane {
            builtin: crate::builtins::find("echo"),
            ..crate::layout::Pane::default()
        });
        let mux = FakeMux::default();
        let lifecycle = lifecycle(&env, &mux);
        let refreshes = Refreshes::default();
        let empty = lifecycle.create(&[], "feat", &refreshes).unwrap();
        crate::builtins::fake::told();

        let ctx = lifecycle
            .add_repos(&empty, &[RepoSpec::parse("origin")], &refreshes)
            .unwrap();

        assert_eq!(
            crate::builtins::fake::told(),
            [crate::builtins::fake::Told::CheckoutsAdded(vec![
                ctx.checkouts[0].path.clone()
            ])]
        );
    }

    #[test]
    fn a_session_runs_builtin_panes_as_commands() {
        let (mut env, _origin) = registered();
        env.cfg.layout = crate::layout::Node::Pane(crate::layout::Pane {
            builtin: crate::builtins::find("echo"),
            ..crate::layout::Pane::default()
        });
        let ctx = context(&env, "origin", "feat");
        let mux = FakeMux::default();
        let values = HashMap::from([("word".to_string(), "hi".to_string())]);

        lifecycle(&env, &mux)
            .open(&ctx, Launch::Fresh(&values), || {})
            .unwrap();

        assert_eq!(
            mux.commands(),
            [format!("echo hi {}", ctx.checkouts[0].path.display())]
        );
    }

    #[test]
    fn delete_removes_the_files_even_if_ending_the_session_fails() {
        let (env, mux, one, _two) = two_sessions();
        mux.state().kill_fails = true;

        let err = lifecycle(&env, &mux).delete(&one);

        assert!(err.is_err());
        let left: Vec<_> = std::fs::read_dir(&env.cfg.contexts_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["two"]);
    }

    #[test]
    fn delete_reports_the_files_gone_before_it_ends_its_own_session() {
        let (env, mux, one, _two) = two_sessions();
        mux.state().current = Some("one".to_string());
        let lifecycle = lifecycle(&env, &mux);
        let deletion = lifecycle.begin_delete(&one).unwrap();
        let mut kills_at_report = None;

        lifecycle
            .finish_delete(deletion, || kills_at_report = Some(mux.killed().len()))
            .unwrap();

        assert_eq!(kills_at_report, Some(0));
        assert_eq!(mux.killed(), ["one"]);
    }

    #[test]
    fn empty_archive_deletes_all_archived_contexts() {
        let (env, _origin) = registered();
        archive_context(&context(&env, "origin", "one")).unwrap();
        archive_context(&context(&env, "origin", "two")).unwrap();
        let kept = context(&env, "origin", "live");

        let mux = FakeMux::default();
        lifecycle(&env, &mux).empty_archive().unwrap();

        assert_eq!(list_archived(&env.cfg), vec![]);
        assert_eq!(list_contexts(&env.cfg), vec![kept]);
    }

    #[test]
    fn prune_deletes_only_archives_past_the_cutoff() {
        let (mut env, _origin) = registered();
        env.cfg.prune_after_days = 30;
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        let old = context(&env, "origin", "old");
        archive_context(&old).unwrap();
        let fresh = context(&env, "origin", "fresh");
        archive_context(&fresh).unwrap();
        let live = context(&env, "origin", "live");
        backdate_archived(&old, 31 * day);
        backdate_archived(&fresh, 29 * day);
        let now = SystemTime::now();

        assert_eq!(prunable(&env.cfg, now), vec![old.clone()]);
        let mux = FakeMux::default();
        assert_eq!(lifecycle(&env, &mux).prune_archive(now).unwrap(), 1);

        assert_eq!(list_archived(&env.cfg), vec![fresh]);
        assert_eq!(list_contexts(&env.cfg), vec![live]);
        assert!(!old.path.exists());
    }

    #[test]
    fn emptying_the_archive_ends_a_session_an_archived_context_still_has() {
        let (env, _origin) = registered();
        archive_context(&context(&env, "origin", "feat")).unwrap();
        let mux = FakeMux::default();
        mux.state().running.push("feat".to_string());

        lifecycle(&env, &mux).empty_archive().unwrap();

        assert_eq!(mux.killed(), ["feat"]);
    }

    #[test]
    fn emptying_the_archive_deletes_the_rest_when_ending_a_session_fails() {
        let (env, _origin) = registered();
        let contexts = [
            context(&env, "origin", "one"),
            context(&env, "origin", "two"),
        ];
        for ctx in &contexts {
            archive_context(ctx).unwrap();
        }
        let mux = FakeMux::default();
        mux.state().running.push("one".to_string());
        mux.state().running.push("two".to_string());
        mux.state().kill_fails = true;

        let emptied = lifecycle(&env, &mux).empty_archive();

        assert!(emptied.is_err());
        let left: Vec<_> = std::fs::read_dir(&env.cfg.contexts_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_new_session_starts_without_the_agent_status_of_a_dead_one() {
        let (env, _origin) = registered();
        let ctx = context(&env, "origin", "feat");
        crate::status::set_agent_status(&ctx.path, Some("working"));
        let mux = FakeMux::default();
        let lifecycle = lifecycle(&env, &mux);

        lifecycle.open(&ctx, Launch::Resume, || {}).unwrap();
        assert!(!crate::status::agent_status_file(&ctx.path).exists());

        // A session that exists keeps the status its tool wrote.
        crate::status::set_agent_status(&ctx.path, Some("idle"));
        lifecycle.open(&ctx, Launch::Resume, || {}).unwrap();
        assert!(crate::status::agent_status_file(&ctx.path).exists());
    }
}
