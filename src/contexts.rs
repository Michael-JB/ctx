use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::checkout;
use crate::config::Config;
use crate::errors::{CtxError, Result, msg};
use crate::git::{carry_env, new_command};
use crate::repos;

// A directory containing this is a context. ctx stores its state here.
const META_DIR: &str = ".ctx";

/// A full clone of a registered repo, inside a context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub repo: String,
    pub path: PathBuf,
}

/// A named directory with zero or more checkouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub name: String,
    pub path: PathBuf,
    pub checkouts: Vec<Checkout>,
}

impl Context {
    /// The rows a listing shows for this context: one per checkout, or one
    /// row without a checkout if the context has none.
    pub fn rows(&self) -> Vec<Option<&Checkout>> {
        if self.checkouts.is_empty() {
            return vec![None];
        }
        self.checkouts.iter().map(Some).collect()
    }

    /// The repos checked out here, for display.
    pub fn repos(&self) -> String {
        self.checkouts
            .iter()
            .map(|checkout| checkout.repo.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// Directories are renamed to this suffix before removal, so an interrupted
// delete leaves a marked corpse rather than a live-looking, half-gutted
// context. `sweep_deleting` finishes such leftovers.
pub(crate) const DELETING_SUFFIX: &str = ".deleting";

pub fn context_path(cfg: &Config, name: &str) -> PathBuf {
    cfg.contexts_dir.join(name)
}

pub fn meta_dir(root: &Path) -> PathBuf {
    root.join(META_DIR)
}

/// The root directory of the context that contains `from`, if any.
pub fn find_root(from: &Path) -> Option<&Path> {
    from.ancestors().find(|dir| meta_dir(dir).is_dir())
}

/// The context that contains `from`, if any.
pub fn containing(from: &Path) -> Option<Context> {
    find_root(from).map(load)
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

fn touched_marker(ctx: &Context) -> PathBuf {
    meta_dir(&ctx.path).join("touched")
}

/// Record the context being brought into play, by creation or by opening;
/// the marker's mtime is the timestamp.
pub fn touch(ctx: &Context) {
    // Listing order is not worth failing the operation over.
    let _ = std::fs::File::create(touched_marker(ctx))
        .and_then(|file| file.set_modified(SystemTime::now()));
}

/// When the context was last created or opened, if known.
pub fn last_touched(ctx: &Context) -> Option<SystemTime> {
    mtime(&touched_marker(ctx))
}

/// Whether the context has gone a day or more untouched.
pub fn is_stale(ctx: &Context, now: SystemTime) -> bool {
    const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    last_touched(ctx).is_none_or(|at| now.duration_since(at).unwrap_or_default() >= STALE_AFTER)
}

/// Move the context's last touch `ago` into the past.
#[cfg(test)]
pub fn backdate_touch(ctx: &Context, ago: std::time::Duration) {
    let file = std::fs::File::open(touched_marker(ctx)).unwrap();
    file.set_modified(SystemTime::now() - ago).unwrap();
}

fn archived_marker(ctx: &Context) -> PathBuf {
    meta_dir(&ctx.path).join("archived")
}

/// Record the context being archived; the marker's mtime is the timestamp.
fn mark_archived(ctx: &Context) {
    // The date is informational; not worth failing the archive over.
    let _ = std::fs::File::create(archived_marker(ctx))
        .and_then(|file| file.set_modified(SystemTime::now()));
}

/// When the context was archived, if known.
pub fn archived_at(ctx: &Context) -> Option<SystemTime> {
    mtime(&archived_marker(ctx))
}

/// Move the context's archive date `ago` into the past.
#[cfg(test)]
pub fn backdate_archived(ctx: &Context, ago: std::time::Duration) {
    let file = std::fs::File::open(archived_marker(ctx)).unwrap();
    file.set_modified(SystemTime::now() - ago).unwrap();
}

/// Whether a directory is a full clone. Only full clones are checkouts.
///
/// A `.git` directory means a full clone. A `.git` file marks a linked
/// worktree (e.g. one an agent created next to a checkout); those are not
/// checkouts and nothing downstream can handle them.
fn is_clone(path: &Path) -> bool {
    path.join(".git").is_dir()
}

fn sorted_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

fn dir_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The context at `path`, with the clones found in it, sorted by repo.
fn load(path: &Path) -> Context {
    let checkouts = sorted_dirs(path)
        .into_iter()
        .filter(|dir| is_clone(dir))
        .map(|dir| Checkout {
            repo: dir_name(&dir),
            path: dir,
        })
        .collect();
    Context {
        name: dir_name(path),
        path: path.to_path_buf(),
        checkouts,
    }
}

/// Contexts directly under `root`, sorted by `recency` (latest first),
/// then by name.
fn scan(root: &Path, recency: fn(&Context) -> Option<SystemTime>) -> Vec<Context> {
    let mut keyed: Vec<(Option<SystemTime>, Context)> = sorted_dirs(root)
        .into_iter()
        .filter(|dir| meta_dir(dir).is_dir() && !dir_name(dir).ends_with(DELETING_SUFFIX))
        .map(|dir| load(&dir))
        .map(|ctx| (recency(&ctx), ctx))
        .collect();
    keyed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    keyed.into_iter().map(|(_, ctx)| ctx).collect()
}

/// All contexts, most recently touched first.
pub fn list_contexts(cfg: &Config) -> Vec<Context> {
    scan(&cfg.contexts_dir, last_touched)
}

/// The name a context gets for a requested one: whitespace runs become a
/// dash, so the name is safe as a directory and a branch (scripts inside a
/// checkout, shebangs above all, break on a path with spaces). Anything else
/// unfit for either is rejected, not rewritten.
pub fn slug(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join("-")
}

/// Two names denote the same context when they slug alike: a directory
/// created before names were slugged keeps its raw name, and must answer
/// to the slug too.
fn same_name(a: &str, b: &str) -> bool {
    slug(a) == slug(b)
}

/// The context a name denotes among `candidates`. An exact match wins over
/// a slug match, so that a pre-slug `a b` beside `a-b` can still be told
/// apart.
fn find_named(candidates: Vec<Context>, name: &str) -> Option<Context> {
    candidates
        .iter()
        .position(|ctx| ctx.name == name)
        .or_else(|| candidates.iter().position(|ctx| same_name(&ctx.name, name)))
        .map(|at| candidates.into_iter().nth(at).unwrap())
}

/// Resolve a context name; names are globally unique.
pub fn find_context(cfg: &Config, name: &str) -> Result<Context> {
    find_named(list_contexts(cfg), name)
        .ok_or_else(|| CtxError::Msg(format!("no context '{name}'")))
}

/// Names are unique across live and archived contexts alike.
///
/// Sharing a name with an archived context would leave that archive
/// unrestorable, so the two pools compete for the same names. Names that
/// slug alike compete too, since the slug is what goes on disk.
fn check_name_free(cfg: &Config, name: &str, exclude: Option<&Path>) -> Result<()> {
    let taken = |ctxs: Vec<Context>| {
        ctxs.iter()
            .any(|ctx| same_name(&ctx.name, name) && Some(ctx.path.as_path()) != exclude)
    };
    if taken(list_contexts(cfg)) {
        return msg(format!("context name '{name}' is already used"));
    }
    if taken(list_archived(cfg)) {
        return msg(format!(
            "context name '{name}' is already used by an archived context"
        ));
    }
    Ok(())
}

/// The branch a context of this name works on.
fn branch_for(cfg: &Config, name: &str) -> String {
    format!("{}{}", cfg.branch_prefix, name)
}

/// Every rule a name passes to become a context's: the name it becomes and
/// the branch it maps to. `exclude` is the context the name is for, if it
/// exists already.
fn check_new_name(cfg: &Config, name: &str, exclude: Option<&Path>) -> Result<(String, String)> {
    if name.trim().is_empty() {
        return msg("context name must not be empty");
    }
    let slugged = slug(name);
    let branch = branch_for(cfg, &slugged);
    check_name(&slugged, &branch)?;
    // Checked as typed, so a refusal names what the user asked for.
    check_name_free(cfg, name, exclude)?;
    Ok((slugged, branch))
}

/// Reject names that break the paths, branches, or commands they feed.
fn check_name(name: &str, branch: &str) -> Result<()> {
    if name.contains('/') || name == "." || name == ".." {
        return msg(format!(
            "context name '{name}' must be a single path component"
        ));
    }
    if name.starts_with('-') || name.starts_with('.') {
        return msg(format!(
            "context name '{name}' must not start with '-' or '.'"
        ));
    }
    if name.ends_with(DELETING_SUFFIX) {
        return msg(format!(
            "context name '{name}' must not end with '{DELETING_SUFFIX}'"
        ));
    }
    // cwd="/": the process's own cwd may have been deleted under it.
    let check = new_command("git")
        .args(["check-ref-format", &format!("refs/heads/{branch}")])
        .current_dir("/")
        .output();
    if !check.map(|output| output.status.success()).unwrap_or(false) {
        return msg(format!(
            "context name '{name}' does not make a valid branch name ('{branch}')"
        ));
    }
    Ok(())
}

#[rustfmt::skip]
const ADJECTIVES: &[&str] = &[
    "amber", "bold", "brave", "breezy", "bright", "calm", "cheeky", "clever",
    "cosmic", "cozy", "curious", "daring", "dapper", "dusty", "eager", "fancy",
    "fluffy", "frosty", "fuzzy", "gentle", "golden", "happy", "hazy", "holy",
    "humble", "jolly", "keen", "lively", "lucky", "mellow", "merry", "mighty",
    "misty", "nimble", "perky", "plucky", "proud", "quiet", "rosy", "rusty",
    "shiny", "sleepy", "sly", "snappy", "snug", "stormy", "sunny", "swift",
    "vivid", "witty",
];

#[rustfmt::skip]
const ANIMALS: &[&str] = &[
    "badger", "bear", "beaver", "bison", "crane", "dingo", "dolphin", "eagle",
    "falcon", "ferret", "finch", "fox", "gecko", "goose", "hare", "hawk",
    "heron", "husky", "jaguar", "koala", "lemur", "llama", "lynx", "magpie",
    "marmot", "moose", "narwhal", "otter", "owl", "panda", "pelican", "penguin",
    "puffin", "quail", "raccoon", "raven", "robin", "seal", "sparrow", "stork",
    "swan", "tiger", "toucan", "trout", "turtle", "walrus", "weasel", "wombat",
    "wren", "yak",
];

/// A free adjective-animal name for when the user would rather not pick one.
pub fn random_name(cfg: &Config) -> Result<String> {
    random_name_from(cfg, ADJECTIVES, ANIMALS)
}

fn random_name_from(cfg: &Config, adjectives: &[&str], animals: &[&str]) -> Result<String> {
    use rand::RngExt;

    let taken: std::collections::HashSet<String> = list_contexts(cfg)
        .into_iter()
        .chain(list_archived(cfg))
        .map(|ctx| ctx.name)
        .collect();
    let free: Vec<String> = adjectives
        .iter()
        .flat_map(|adjective| {
            animals
                .iter()
                .map(move |animal| format!("{adjective}-{animal}"))
        })
        .filter(|name| !taken.contains(name))
        .collect();
    if free.is_empty() {
        return msg("all generated names are taken; pick one yourself");
    }
    let pick = rand::rng().random_range(0..free.len());
    Ok(free[pick].clone())
}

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

/// Test shorthand for `create` with one repo and no running refresh.
#[cfg(test)]
pub fn create_context(cfg: &Config, repo: &str, name: &str, base: Option<&str>) -> Result<Context> {
    let spec = RepoSpec {
        repo: repo.to_string(),
        base: base.map(str::to_string),
    };
    create(cfg, &[spec], name, &Refreshes::new())
}

fn check_specs(cfg: &Config, specs: &[RepoSpec]) -> Result<()> {
    for (index, spec) in specs.iter().enumerate() {
        if spec.repo.is_empty() || spec.base.as_deref() == Some("") {
            return msg("a repo is written <repo> or <repo>@<branch>, with neither part empty");
        }
        if !repos::repo_path(cfg, &spec.repo).exists() {
            return msg(format!(
                "repo '{}' is not registered (ctx repo add <url>)",
                spec.repo
            ));
        }
        if specs[..index].iter().any(|other| other.repo == spec.repo) {
            return msg(format!("repo '{}' is given twice", spec.repo));
        }
    }
    Ok(())
}

/// Clone every spec's repo into the context at `path`, in parallel.
/// Each clone mostly waits on its own remote.
fn clone_all(
    cfg: &Config,
    path: &Path,
    branch: &str,
    specs: &[RepoSpec],
    refreshes: &Refreshes,
) -> Result<()> {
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

/// Create a context with one checkout per spec; `specs` may be empty.
/// `refreshes` is used as in `checkout::clone`.
pub fn create(
    cfg: &Config,
    specs: &[RepoSpec],
    name: &str,
    refreshes: &Refreshes,
) -> Result<Context> {
    check_specs(cfg, specs)?;
    let (name, branch) = check_new_name(cfg, name, None)?;
    let path = context_path(cfg, &name);
    std::fs::create_dir_all(&cfg.contexts_dir)?;
    // If the path exists already, fail. Do not reuse it, and do not delete
    // it on failure.
    if let Err(err) = std::fs::create_dir(&path) {
        return match err.kind() {
            std::io::ErrorKind::AlreadyExists => {
                msg(format!("'{}' already exists", path.display()))
            }
            _ => Err(err.into()),
        };
    }
    let fill = || -> Result<()> {
        std::fs::create_dir(meta_dir(&path))?;
        clone_all(cfg, &path, &branch, specs, refreshes)
    };
    if let Err(err) = fill() {
        // Remove a partial context so the name is free for a retry.
        let _ = std::fs::remove_dir_all(&path);
        return Err(err);
    }
    let ctx = load(&path);
    crate::envfile::write(cfg, &ctx)?;
    touch(&ctx);
    Ok(ctx)
}

/// Check out more repos in a live context, on the branch its existing
/// checkouts are on, and notify the layout's builtins of the new checkouts.
pub fn add_checkouts(
    cfg: &Config,
    ctx: &Context,
    specs: &[RepoSpec],
    refreshes: &Refreshes,
) -> Result<Context> {
    check_specs(cfg, specs)?;
    for spec in specs {
        if ctx.path.join(&spec.repo).exists() {
            return msg(format!("'{}' already has '{}'", ctx.name, spec.repo));
        }
    }
    // A renamed context keeps its old branch name, so read the branch from
    // an existing checkout instead of deriving it from the context's name.
    let branch = ctx
        .checkouts
        .iter()
        .map(|checkout| checkout::current_branch(&checkout.path))
        .find(|branch| !branch.is_empty())
        .unwrap_or_else(|| branch_for(cfg, &ctx.name));
    // A failed clone removes its own directory. Successful clones are kept.
    let cloned = clone_all(cfg, &ctx.path, &branch, specs, refreshes);
    let grown = load(&ctx.path);
    crate::envfile::write(cfg, &grown)?;
    // Include the clones that succeeded even if another clone failed.
    let added: Vec<PathBuf> = specs
        .iter()
        .map(|spec| ctx.path.join(&spec.repo))
        .filter(|path| is_clone(path))
        .collect();
    for builtin in crate::layout::builtins_used(&cfg.layout) {
        crate::builtins::checkouts_added(builtin, &added);
    }
    cloned?;
    Ok(grown)
}

pub fn archive_path(cfg: &Config, name: &str) -> PathBuf {
    cfg.archive_dir.join(name)
}

/// All archived contexts, most recently archived first.
pub fn list_archived(cfg: &Config) -> Vec<Context> {
    scan(&cfg.archive_dir, archived_at)
}

/// Resolve an archived context by name.
pub fn find_archived(cfg: &Config, name: &str) -> Result<Context> {
    find_named(list_archived(cfg), name)
        .ok_or_else(|| CtxError::Msg(format!("no archived context '{name}'")))
}

/// Resolve a context name among live and archived contexts alike.
pub fn find_any(cfg: &Config, name: &str) -> Result<Context> {
    let mut all = list_contexts(cfg);
    all.extend(list_archived(cfg));
    find_named(all, name).ok_or_else(|| CtxError::Msg(format!("no context '{name}'")))
}

pub fn is_archived(cfg: &Config, ctx: &Context) -> bool {
    ctx.path.starts_with(&cfg.archive_dir)
}

/// Move a directory, falling back to copy-and-delete across filesystems.
fn move_dir(src: &Path, dest: &Path) -> std::io::Result<()> {
    match std::fs::rename(src, dest) {
        Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_tree(src, dest)?;
            std::fs::remove_dir_all(src)
        }
        result => result,
    }
}

fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dest.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            // Recreate symlinks (checkouts carry them, and a dangling or
            // directory link would fail a dereferencing copy).
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, &target)?;
        } else if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Move a context into the archive.
pub fn archive_context(cfg: &Config, ctx: &Context) -> Result<Context> {
    check_name_free(cfg, &ctx.name, Some(&ctx.path))?;
    let dest = archive_path(cfg, &ctx.name);
    if dest.exists() {
        return msg(format!("'{}' is already archived", ctx.name));
    }
    std::fs::create_dir_all(&cfg.archive_dir)?;
    move_dir(&ctx.path, &dest)?;
    let archived = load(&dest);
    mark_archived(&archived);
    Ok(archived)
}

/// Move an archived context back to the live contexts.
pub fn unarchive_context(cfg: &Config, ctx: &Context) -> Result<Context> {
    check_name_free(cfg, &ctx.name, Some(&ctx.path))?;
    let dest = context_path(cfg, &ctx.name);
    std::fs::create_dir_all(&cfg.contexts_dir)?;
    move_dir(&ctx.path, &dest)?;
    let restored = load(&dest);
    // Only archived contexts carry a stamp.
    let _ = std::fs::remove_file(archived_marker(&restored));
    Ok(restored)
}

/// Give a context, live or archived, a new name.
///
/// The new name must pass the create rules, so a renamed context could
/// have been created as such.
pub fn rename_context(cfg: &Config, ctx: &Context, name: &str) -> Result<Context> {
    if slug(name) == ctx.name {
        return msg(format!("'{}' already has that name", ctx.name));
    }
    let (name, _) = check_new_name(cfg, name, Some(&ctx.path))?;
    // Same parent directory, so a plain rename; it must not replace a
    // directory already there, as renaming onto an empty one would.
    let dest = ctx.path.with_file_name(&name);
    if dest.exists() {
        return msg(format!("'{}' already exists", dest.display()));
    }
    std::fs::rename(&ctx.path, &dest)?;
    // Agents key their per-directory state by the context's live path, also
    // while the context is archived.
    crate::builtins::directory_moved(&context_path(cfg, &ctx.name), &context_path(cfg, &name));
    Ok(load(&dest))
}

/// Take a context off its name with one rename; the returned corpse is
/// hidden from listings and costs `finish_removal` (or the startup sweep)
/// the actual delete.
///
/// A checkout can hold millions of files (virtualenvs, build output), so
/// the delete takes long where the rename is instant.
pub fn stage_removal(ctx: &Context) -> Result<PathBuf> {
    let name = ctx.path.file_name().unwrap_or_default().to_string_lossy();
    let doomed = ctx.path.with_file_name(format!("{name}{DELETING_SUFFIX}"));
    if doomed.exists() {
        let _ = std::fs::remove_dir_all(&doomed);
    }
    std::fs::rename(&ctx.path, &doomed)?;
    Ok(doomed)
}

pub fn finish_removal(doomed: &Path) -> Result<()> {
    std::fs::remove_dir_all(doomed)?;
    Ok(())
}

pub fn remove_context(ctx: &Context) -> Result<()> {
    finish_removal(&stage_removal(ctx)?)
}

/// Finish removals that a crash or kill interrupted mid-delete.
pub fn sweep_deleting(cfg: &Config) {
    for root in [&cfg.contexts_dir, &cfg.archive_dir] {
        for entry in sorted_dirs(root) {
            if dir_name(&entry).ends_with(DELETING_SUFFIX) && entry.is_dir() {
                let _ = std::fs::remove_dir_all(&entry);
            }
        }
    }
}

/// Rename every archived context away, see `stage_removal`.
pub fn stage_empty_archive(cfg: &Config) -> Result<Vec<PathBuf>> {
    list_archived(cfg).iter().map(stage_removal).collect()
}

/// Permanently delete every archived context.
pub fn empty_archive(cfg: &Config) -> Result<()> {
    stage_empty_archive(cfg)?
        .iter()
        .try_for_each(|doomed| finish_removal(doomed))
}

/// Archived contexts at least `prune_after_days` old, as of `now`. Archives
/// predating the stamp carry no date and count as old.
pub fn prunable(cfg: &Config, now: SystemTime) -> Vec<Context> {
    let cutoff = std::time::Duration::from_secs(cfg.prune_after_days.saturating_mul(24 * 60 * 60));
    list_archived(cfg)
        .into_iter()
        .filter(|ctx| {
            archived_at(ctx).is_none_or(|at| now.duration_since(at).unwrap_or_default() >= cutoff)
        })
        .collect()
}

/// Rename every prunable archived context away, see `stage_removal`.
pub fn stage_prune(cfg: &Config, now: SystemTime) -> Result<Vec<PathBuf>> {
    prunable(cfg, now).iter().map(stage_removal).collect()
}

/// Permanently delete every prunable archived context; how many went.
pub fn prune_archive(cfg: &Config, now: SystemTime) -> Result<usize> {
    let doomed = stage_prune(cfg, now)?;
    doomed
        .iter()
        .try_for_each(|doomed| finish_removal(doomed))?;
    Ok(doomed.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_transcripts::{project_key, resolved};
    use crate::testutil::{TestEnv, commit_file, commit_lfs_file, git, lfs_available, test_env};

    fn registered() -> (TestEnv, PathBuf) {
        let env = test_env();
        let origin = env.origin();
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        (env, origin)
    }

    fn create(env: &TestEnv, repo: &str, name: &str) -> Context {
        create_context(&env.cfg, repo, name, None).unwrap()
    }

    /// The context's only checkout.
    fn co(ctx: &Context) -> &Path {
        let [checkout] = ctx.checkouts.as_slice() else {
            panic!("{} holds {} checkouts", ctx.name, ctx.checkouts.len());
        };
        &checkout.path
    }

    #[test]
    fn create_checks_out_the_repo() {
        let (env, _origin) = registered();

        let ctx = create(&env, "origin", "feat");

        assert_eq!(ctx.path, env.cfg.contexts_dir.join("feat"));
        assert_eq!(co(&ctx), ctx.path.join("origin"));
        assert!(co(&ctx).join("README.md").exists());
    }

    #[test]
    fn create_starts_a_branch_named_after_the_context() {
        let (env, _origin) = registered();

        let ctx = create(&env, "origin", "feat");

        assert_eq!(checkout::current_branch(co(&ctx)), "feat");
    }

    #[test]
    fn create_adopts_an_existing_local_branch() {
        // "main" already exists in the fresh clone as its default branch. The
        // context checks it out instead of failing to create a branch of that name.
        let (env, _origin) = registered();

        let ctx = create(&env, "origin", "main");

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

        let ctx = create(&env, "origin", "feat");

        assert_eq!(checkout::current_branch(co(&ctx)), "mb/feat");
    }

    #[test]
    fn create_slugs_whitespace_in_the_name() {
        let (env, _origin) = registered();

        let ctx = create(&env, "origin", " two \t words ");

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
        create(&env, "origin", "two-words");

        let err = create_context(&env.cfg, "origin", "two words", None).expect_err("must reject");

        // The refusal names the context as asked for, not its slug.
        assert!(err.to_string().contains("'two words' is already used"));
    }

    /// A context whose directory predates slugged names.
    fn create_legacy(env: &TestEnv, repo: &str, name: &str) -> Context {
        let ctx = create(env, repo, "legacy-stand-in");
        let path = ctx.path.with_file_name(name);
        std::fs::rename(&ctx.path, &path).unwrap();
        load(&path)
    }

    #[test]
    fn a_legacy_name_answers_to_its_slug() {
        let (env, _origin) = registered();
        let legacy = create_legacy(&env, "origin", "two words");

        assert_eq!(find_context(&env.cfg, "two-words").unwrap(), legacy);
        assert_eq!(find_any(&env.cfg, "two-words").unwrap(), legacy);
        let archived = archive_context(&env.cfg, &legacy).unwrap();
        assert_eq!(find_archived(&env.cfg, "two-words").unwrap(), archived);
    }

    #[test]
    fn an_exact_name_wins_over_a_slug_match() {
        // Both could exist before names were slugged; each must stay reachable.
        let (env, _origin) = registered();
        let legacy = create_legacy(&env, "origin", "two words");
        let slugged = create_legacy(&env, "origin", "two-words");

        assert_eq!(find_context(&env.cfg, "two words").unwrap(), legacy);
        assert_eq!(find_context(&env.cfg, "two-words").unwrap(), slugged);
    }

    #[test]
    fn unarchive_rejects_a_name_slugging_to_a_live_one() {
        let (env, _origin) = registered();
        create(&env, "origin", "two-words");
        let stale = archive_context(&env.cfg, &create(&env, "origin", "old")).unwrap();
        let path = stale.path.with_file_name("two words");
        std::fs::rename(&stale.path, &path).unwrap();
        let cold = load(&path);

        let err = unarchive_context(&env.cfg, &cold).expect_err("must reject");

        assert!(err.to_string().contains("'two words' is already used"));
    }

    #[test]
    fn a_legacy_name_keeps_its_slug_taken() {
        let (env, _origin) = registered();
        let legacy = create_legacy(&env, "origin", "two words");

        let err = create_context(&env.cfg, "origin", "two-words", None).expect_err("must reject");

        assert!(err.to_string().contains("is already used"));
        // Renaming to the same words slugs the directory.
        let renamed = rename_context(&env.cfg, &legacy, "two words").unwrap();
        assert_eq!(renamed.path, legacy.path.with_file_name("two-words"));
    }

    #[test]
    fn create_smudges_lfs_files_from_the_mirror() {
        if !lfs_available() {
            return;
        }
        let env = test_env();
        let origin = env.origin();
        commit_lfs_file(&origin, "data.bin", "payload\n");
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        // Only the mirror's LFS store may serve the checkout.
        std::fs::remove_dir_all(origin.join(".git").join("lfs")).unwrap();

        let ctx = create(&env, "origin", "feat");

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
        let origin = env.origin();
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
        let path = context_path(&env.cfg, "feat");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("keep.txt"), "x\n").unwrap();

        let err = create_context(&env.cfg, "origin", "feat", None).expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert!(path.join("keep.txt").exists());
        assert!(!meta_dir(&path).exists());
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

        let ctx = create(&env, "origin", "feat");

        assert_eq!(
            git(&["remote", "get-url", "origin"], co(&ctx)),
            origin.to_string_lossy()
        );
    }

    #[test]
    fn create_includes_the_latest_origin_commits() {
        let (env, origin) = registered();
        commit_file(&origin, "new.txt", "x\n");

        let ctx = create(&env, "origin", "feat");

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
            super::create(&env.cfg, &[RepoSpec::parse("origin")], "feat", &refreshes).unwrap();

        assert!(!co(&ctx).join("new.txt").exists());
    }

    #[test]
    fn create_reports_a_failed_refresh() {
        let (env, _origin) = registered();
        let refresh = repos::Refresh::default();
        refresh.finish(msg("boom"));
        let refreshes = Refreshes::from([("origin".to_string(), refresh)]);

        let err = super::create(&env.cfg, &[RepoSpec::parse("origin")], "feat", &refreshes)
            .expect_err("a failed refresh must fail the create");

        assert_eq!(err.to_string(), "boom");
        assert!(!context_path(&env.cfg, "feat").exists());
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
        create(&env, "origin", "feat");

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
        let origin = env.make_origin("empty", true);
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        let ctx = create(&env, "empty", "feat");

        assert_eq!(checkout::current_branch(co(&ctx)), "feat");
        // Listing must not choke on the missing reflog/index of an unborn branch.
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn random_name_pairs_an_adjective_with_an_animal() {
        let env = test_env();

        let name = random_name(&env.cfg).unwrap();
        let (adjective, animal) = name.split_once('-').unwrap();

        assert!(ADJECTIVES.contains(&adjective));
        assert!(ANIMALS.contains(&animal));
    }

    #[test]
    fn random_name_avoids_live_and_archived_names() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "holy-tiger");
        archive_context(&env.cfg, &ctx).unwrap();

        let name = random_name_from(&env.cfg, &["holy"], &["tiger", "otter"]).unwrap();

        assert_eq!(name, "holy-otter");
    }

    #[test]
    fn random_name_fails_when_all_names_are_taken() {
        let (env, _origin) = registered();
        create(&env, "origin", "holy-tiger");

        let err = random_name_from(&env.cfg, &["holy"], &["tiger"]).expect_err("must fail");

        assert!(err.to_string().contains("all generated names are taken"));
    }

    #[test]
    fn create_without_a_repo_makes_a_directory_holding_no_checkout() {
        let env = test_env();

        let ctx = super::create(&env.cfg, &[], "pad", &Refreshes::new()).unwrap();

        assert_eq!(ctx.path, env.cfg.contexts_dir.join("pad"));
        assert!(ctx.checkouts.is_empty());
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn contexts_share_one_name_pool_with_or_without_a_repo() {
        let (env, _origin) = registered();
        create(&env, "origin", "feat");

        let err = super::create(&env.cfg, &[], "feat", &Refreshes::new()).expect_err("must reject");
        assert!(err.to_string().contains("is already used"));

        super::create(&env.cfg, &[], "pad", &Refreshes::new()).unwrap();
        let err = create_context(&env.cfg, "origin", "pad", None).expect_err("must reject");
        assert!(err.to_string().contains("is already used"));
    }

    fn two_repos() -> TestEnv {
        let (env, _origin) = registered();
        let tool = env.make_origin("tool", false);
        git(&["branch", "release"], &tool);
        commit_file(&tool, "on-main.txt", "x\n");
        repos::add_repo(&env.cfg, &tool.to_string_lossy(), None).unwrap();
        env
    }

    fn specs(raw: &[&str]) -> Vec<RepoSpec> {
        raw.iter().map(|raw| RepoSpec::parse(raw)).collect()
    }

    #[test]
    fn create_checks_out_every_repo_on_the_context_s_branch() {
        let env = two_repos();

        let ctx = super::create(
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

        let ctx = super::create(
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

        let err = super::create(
            &env.cfg,
            &specs(&["origin", "tool@nope"]),
            "feat",
            &Refreshes::new(),
        )
        .expect_err("must reject");

        assert!(err.to_string().contains("branch 'nope' not found"));
        assert!(!context_path(&env.cfg, "feat").exists());
    }

    #[test]
    fn add_checks_out_a_further_repo_beside_the_first() {
        let env = two_repos();
        let ctx = create(&env, "origin", "feat");
        std::fs::write(co(&ctx).join("wip.txt"), "x\n").unwrap();

        let grown = add_checkouts(&env.cfg, &ctx, &specs(&["tool"]), &Refreshes::new()).unwrap();

        assert_eq!(grown.repos(), "origin, tool");
        assert_eq!(checkout::current_branch(&grown.checkouts[1].path), "feat");
        assert!(co(&ctx).join("wip.txt").exists());
        assert_eq!(find_context(&env.cfg, "feat").unwrap(), grown);
    }

    #[test]
    fn add_gives_a_context_without_a_repo_its_first() {
        let env = two_repos();
        let ctx = super::create(&env.cfg, &[], "pad", &Refreshes::new()).unwrap();

        let grown = add_checkouts(&env.cfg, &ctx, &specs(&["tool"]), &Refreshes::new()).unwrap();

        assert_eq!(checkout::current_branch(co(&grown)), "pad");
    }

    #[test]
    fn add_follows_the_branch_of_a_renamed_context() {
        let env = two_repos();
        let renamed = rename_context(&env.cfg, &create(&env, "origin", "feat"), "better").unwrap();

        let grown =
            add_checkouts(&env.cfg, &renamed, &specs(&["tool"]), &Refreshes::new()).unwrap();

        assert_eq!(checkout::current_branch(&grown.checkouts[1].path), "feat");
    }

    #[test]
    fn add_rejects_a_repo_the_context_holds() {
        let env = two_repos();
        let ctx = create(&env, "origin", "feat");

        let err = add_checkouts(&env.cfg, &ctx, &specs(&["origin"]), &Refreshes::new())
            .expect_err("must reject");

        assert!(err.to_string().contains("'feat' already has 'origin'"));
    }

    #[test]
    fn a_failed_add_leaves_the_context_as_it_was() {
        let env = two_repos();
        let ctx = create(&env, "origin", "feat");

        let err = add_checkouts(&env.cfg, &ctx, &specs(&["tool@nope"]), &Refreshes::new())
            .expect_err("must reject");

        assert!(err.to_string().contains("branch 'nope' not found"));
        assert_eq!(find_context(&env.cfg, "feat").unwrap(), ctx);
        assert!(!ctx.path.join("tool").exists());
    }

    #[test]
    fn create_rejects_an_empty_repo_or_base() {
        let env = two_repos();

        for spec in ["origin@", "@release", ""] {
            let err = super::create(&env.cfg, &specs(&[spec]), "feat", &Refreshes::new())
                .expect_err("must reject");
            assert!(err.to_string().contains("neither part empty"), "{spec}");
        }
        assert!(!context_path(&env.cfg, "feat").exists());
    }

    #[test]
    fn create_rejects_a_repo_given_twice() {
        let env = two_repos();

        let err = super::create(
            &env.cfg,
            &specs(&["origin", "origin@release"]),
            "feat",
            &Refreshes::new(),
        )
        .expect_err("must reject");

        assert!(err.to_string().contains("'origin' is given twice"));
        assert!(!context_path(&env.cfg, "feat").exists());
    }

    #[test]
    fn create_refuses_a_file_in_the_way() {
        let env = test_env();
        let path = context_path(&env.cfg, "pad");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "keep").unwrap();

        let err = super::create(&env.cfg, &[], "pad", &Refreshes::new()).expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
    }

    #[test]
    fn create_refuses_a_symlink_in_the_way() {
        let env = test_env();
        let path = context_path(&env.cfg, "pad");
        let target = env.root().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let err = super::create(&env.cfg, &[], "pad", &Refreshes::new()).expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert!(path.is_symlink());
        assert!(!meta_dir(&target).exists());
    }

    #[test]
    fn list_contexts_returns_created_contexts() {
        let (env, _origin) = registered();

        let created = create(&env, "origin", "feat");

        assert_eq!(list_contexts(&env.cfg), vec![created]);
    }

    #[test]
    fn a_context_ignores_agent_created_worktrees() {
        // A `git worktree add` from inside a checkout lands a sibling
        // directory whose `.git` is a file, not a clone; it is not a checkout.
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "task");
        let phantom = ctx.path.join("phantom");
        git(&["worktree", "add", &phantom.to_string_lossy()], co(&ctx));

        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn list_contexts_skips_directories_that_are_not_contexts() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        std::fs::create_dir_all(env.cfg.contexts_dir.join("stray").join("sub")).unwrap();

        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn find_root_resolves_from_anywhere_inside_a_context() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        assert_eq!(find_root(&ctx.path), Some(ctx.path.as_path()));
        assert_eq!(find_root(&co(&ctx).join(".git")), Some(ctx.path.as_path()));
        assert_eq!(find_root(&env.cfg.contexts_dir), None);
    }

    fn set_mtime(path: &Path, when: u64) {
        let file = std::fs::File::open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(when))
            .unwrap();
    }

    fn set_touched(ctx: &Context, when: u64) {
        set_mtime(&touched_marker(ctx), when);
    }

    #[test]
    fn list_contexts_sorts_last_touched_first_then_by_name() {
        let (env, _origin) = registered();
        let older = create(&env, "origin", "older");
        let newer = create(&env, "origin", "newer");
        let b = create(&env, "origin", "b");
        let a = create(&env, "origin", "a");
        set_touched(&older, 1_000);
        set_touched(&newer, 2_000);
        set_touched(&b, 3_000);
        set_touched(&a, 3_000);

        assert_eq!(
            list_contexts(&env.cfg),
            vec![a.clone(), b.clone(), newer.clone(), older.clone()]
        );

        touch(&older);

        assert_eq!(list_contexts(&env.cfg), vec![older, a, b, newer]);
    }

    #[test]
    fn creating_a_context_counts_as_touching_it() {
        let (env, _origin) = registered();
        let old = create(&env, "origin", "old");
        set_touched(&old, 1_000);
        let fresh = create(&env, "origin", "fresh");

        assert_eq!(list_contexts(&env.cfg), vec![fresh, old]);
    }

    #[test]
    fn is_stale_after_a_day_untouched() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        let now = SystemTime::now();
        let day = std::time::Duration::from_secs(86_400);

        assert!(!is_stale(&ctx, now), "just created");
        backdate_touch(&ctx, day - std::time::Duration::from_secs(60));
        assert!(!is_stale(&ctx, now));
        backdate_touch(&ctx, day + std::time::Duration::from_secs(60));
        assert!(is_stale(&ctx, now));
    }

    #[test]
    fn find_context_resolves_by_name() {
        let (env, _origin) = registered();

        let created = create(&env, "origin", "feat");

        assert_eq!(find_context(&env.cfg, "feat").unwrap(), created);
    }

    #[test]
    fn find_context_rejects_unknown_names() {
        let env = test_env();

        let err = find_context(&env.cfg, "feat").expect_err("must reject");

        assert!(err.to_string().contains("no context 'feat'"));
    }

    #[test]
    fn fresh_context_is_clean() {
        let (env, _origin) = registered();

        let ctx = create(&env, "origin", "feat");

        assert!(!checkout::is_dirty(co(&ctx)).unwrap());
        assert_eq!(
            checkout::unpushed_commits(co(&ctx)).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn uncommitted_file_makes_context_dirty() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        std::fs::write(co(&ctx).join("scratch.txt"), "x\n").unwrap();

        assert!(checkout::is_dirty(co(&ctx)).unwrap());
    }

    #[test]
    fn local_commit_counts_as_unpushed() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        commit_file(co(&ctx), "work.txt", "x\n");

        assert_eq!(checkout::unpushed_commits(co(&ctx)).unwrap().len(), 1);
    }

    #[test]
    fn archive_moves_the_directory_out_of_the_contexts() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        let archived = archive_context(&env.cfg, &ctx).unwrap();

        assert_eq!(archived.path, env.cfg.archive_dir.join("feat"));
        assert!(co(&archived).join("README.md").exists());
        assert_eq!(list_contexts(&env.cfg), vec![]);
        assert_eq!(list_archived(&env.cfg), vec![archived]);
    }

    #[test]
    fn archive_stamps_when_it_happened() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        assert_eq!(archived_at(&ctx), None);

        let before = SystemTime::now();
        let archived = archive_context(&env.cfg, &ctx).unwrap();

        assert!(archived_at(&archived).is_some_and(|at| at >= before));
    }

    #[test]
    fn list_archived_sorts_most_recently_archived_first() {
        let (env, _origin) = registered();
        let older = archive_context(&env.cfg, &create(&env, "origin", "older")).unwrap();
        let newer = archive_context(&env.cfg, &create(&env, "origin", "newer")).unwrap();
        let unstamped = archive_context(&env.cfg, &create(&env, "origin", "a")).unwrap();
        set_mtime(&archived_marker(&older), 1_000);
        set_mtime(&archived_marker(&newer), 2_000);
        // Archives predating the stamp carry none and sort last, by name.
        std::fs::remove_file(archived_marker(&unstamped)).unwrap();

        assert_eq!(list_archived(&env.cfg), vec![newer, older, unstamped]);
    }

    #[test]
    fn archive_keeps_the_context_name_reserved() {
        let (env, _origin) = registered();
        let archived = archive_context(&env.cfg, &create(&env, "origin", "feat")).unwrap();

        let err = create_context(&env.cfg, "origin", "feat", None).expect_err("must reject");

        assert!(
            err.to_string()
                .contains("already used by an archived context")
        );
        assert_eq!(list_archived(&env.cfg), vec![archived]);
    }

    #[test]
    fn archive_refuses_to_move_onto_an_occupied_path() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        std::fs::create_dir_all(env.cfg.archive_dir.join("feat")).unwrap();

        let err = archive_context(&env.cfg, &ctx).expect_err("must reject");

        assert!(err.to_string().contains("already archived"));
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn find_archived_resolves_by_name() {
        let (env, _origin) = registered();
        let archived = archive_context(&env.cfg, &create(&env, "origin", "feat")).unwrap();

        assert_eq!(find_archived(&env.cfg, "feat").unwrap(), archived);
    }

    #[test]
    fn find_any_resolves_live_and_archived_contexts() {
        let (env, _origin) = registered();
        let archived = archive_context(&env.cfg, &create(&env, "origin", "cold")).unwrap();
        let live = create(&env, "origin", "hot");

        assert_eq!(find_any(&env.cfg, "cold").unwrap(), archived);
        assert_eq!(find_any(&env.cfg, "hot").unwrap(), live);
    }

    #[test]
    fn find_any_rejects_unknown_names() {
        let env = test_env();

        let err = find_any(&env.cfg, "feat").expect_err("must reject");

        assert!(err.to_string().contains("no context 'feat'"));
    }

    #[test]
    fn find_archived_rejects_unknown_names() {
        let env = test_env();

        let err = find_archived(&env.cfg, "feat").expect_err("must reject");

        assert!(err.to_string().contains("no archived context 'feat'"));
    }

    #[test]
    fn unarchive_restores_the_context() {
        let (env, _origin) = registered();
        let created = create(&env, "origin", "feat");
        let archived = archive_context(&env.cfg, &created).unwrap();

        let restored = unarchive_context(&env.cfg, &archived).unwrap();

        assert_eq!(archived_at(&restored), None);

        assert_eq!(restored, created);
        assert_eq!(list_contexts(&env.cfg), vec![created]);
        assert_eq!(list_archived(&env.cfg), vec![]);
    }

    #[test]
    fn unarchive_rejects_a_name_taken_by_a_live_context() {
        let (env, _origin) = registered();
        let stale = archive_context(&env.cfg, &create(&env, "origin", "old")).unwrap();
        let live = create(&env, "origin", "feat");
        // Archives predating global uniqueness can still clash with a live name.
        let clash = stale.path.with_file_name("feat");
        std::fs::rename(&stale.path, &clash).unwrap();

        let err = unarchive_context(&env.cfg, &load(&clash)).expect_err("must reject");

        assert!(err.to_string().contains("is already used"));
        assert!(live.path.exists());
        assert!(clash.exists());
    }

    #[test]
    fn rename_moves_the_directory_and_keeps_the_branch() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        let renamed = rename_context(&env.cfg, &ctx, "better").unwrap();

        assert_eq!(renamed.path, env.cfg.contexts_dir.join("better"));
        assert_eq!(checkout::current_branch(co(&renamed)), "feat");
        assert!(!ctx.path.exists());
        assert_eq!(list_contexts(&env.cfg), vec![renamed]);
    }

    #[test]
    fn rename_keeps_an_archived_context_archived() {
        let (env, _origin) = registered();
        let archived = archive_context(&env.cfg, &create(&env, "origin", "feat")).unwrap();

        let renamed = rename_context(&env.cfg, &archived, "better").unwrap();

        assert_eq!(renamed.path, env.cfg.archive_dir.join("better"));
        assert_eq!(list_archived(&env.cfg), vec![renamed]);
        assert_eq!(list_contexts(&env.cfg), vec![]);
    }

    #[test]
    fn rename_rejects_a_taken_name() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        create(&env, "origin", "live");
        archive_context(&env.cfg, &create(&env, "origin", "cold")).unwrap();

        let err = rename_context(&env.cfg, &ctx, "live").expect_err("must reject");
        assert!(err.to_string().contains("is already used"));
        let err = rename_context(&env.cfg, &ctx, "cold").expect_err("must reject");
        assert!(
            err.to_string()
                .contains("already used by an archived context")
        );
        assert!(ctx.path.exists());
    }

    #[test]
    fn rename_rejects_the_current_name() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        for name in ["feat", " feat "] {
            let err = rename_context(&env.cfg, &ctx, name).expect_err("must reject");
            assert!(err.to_string().contains("already has that name"));
        }
    }

    #[test]
    fn rename_rejects_names_unfit_for_contexts() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        for name in ["", "a/b", "-x", "feat~1", "x.deleting"] {
            rename_context(&env.cfg, &ctx, name).expect_err("must reject");
        }
        assert_eq!(list_contexts(&env.cfg), vec![ctx]);
    }

    #[test]
    fn rename_carries_the_agent_state_along() {
        // Claude Code keeps a checkout's transcripts under a directory named
        // after its path; a rename must move it or `--continue` finds nothing.
        let (env, _origin) = registered();
        let claude_dir = env.root().join("claude");
        let _config_dir =
            crate::testutil::push_env("CLAUDE_CONFIG_DIR", &claude_dir.to_string_lossy());
        let ctx = create(&env, "origin", "feat");
        let projects = claude_dir.join("projects");
        let old = projects.join(project_key(&resolved(&ctx.path)));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("s.jsonl"), "{}\n").unwrap();

        let renamed = rename_context(&env.cfg, &ctx, "better").unwrap();

        let new = projects.join(project_key(&resolved(&renamed.path)));
        assert!(new.join("s.jsonl").exists());
        assert!(!old.exists());
    }

    #[test]
    fn rename_of_an_archived_context_relocates_by_its_live_path() {
        let (env, _origin) = registered();
        let claude_dir = env.root().join("claude");
        let _config_dir =
            crate::testutil::push_env("CLAUDE_CONFIG_DIR", &claude_dir.to_string_lossy());
        let live = create(&env, "origin", "feat");
        let archived = archive_context(&env.cfg, &live).unwrap();
        let projects = claude_dir.join("projects");
        let old = projects.join(project_key(&resolved(&live.path)));
        std::fs::create_dir_all(&old).unwrap();

        rename_context(&env.cfg, &archived, "better").unwrap();

        let restored = context_path(&env.cfg, "better");
        assert!(projects.join(project_key(&resolved(&restored))).is_dir());
        assert!(!old.exists());
    }

    #[test]
    fn rename_refuses_to_replace_a_directory_in_the_way() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        let squatter = ctx.path.with_file_name("better");
        std::fs::create_dir(&squatter).unwrap();

        let err = rename_context(&env.cfg, &ctx, "better").expect_err("must reject");

        assert!(err.to_string().contains("already exists"));
        assert!(ctx.path.exists());
    }

    #[test]
    fn copy_tree_preserves_symlinks() {
        // The cross-filesystem fallback must move symlinks as symlinks:
        // dereferencing breaks relative links, and dangling ones error.
        let env = test_env();
        let src = env.root().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub").join("real.txt"), "x\n").unwrap();
        std::os::unix::fs::symlink("sub/real.txt", src.join("file-link")).unwrap();
        std::os::unix::fs::symlink("sub", src.join("dir-link")).unwrap();
        std::os::unix::fs::symlink("nowhere", src.join("dangling")).unwrap();

        let dest = env.root().join("dest");
        copy_tree(&src, &dest).unwrap();

        for (link, points_to) in [
            ("file-link", "sub/real.txt"),
            ("dir-link", "sub"),
            ("dangling", "nowhere"),
        ] {
            assert_eq!(
                std::fs::read_link(dest.join(link)).unwrap(),
                PathBuf::from(points_to)
            );
        }
    }

    #[test]
    fn current_branch_tolerates_a_damaged_checkout() {
        // A context whose removal was interrupted must not break listings.
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        std::fs::remove_file(co(&ctx).join(".git").join("HEAD")).unwrap();

        assert_eq!(checkout::current_branch(co(&ctx)), "");
    }

    #[test]
    fn remove_context_deletes_the_directory() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        remove_context(&ctx).unwrap();

        assert_eq!(list_contexts(&env.cfg), vec![]);
        assert_eq!(sorted_dirs(&env.cfg.contexts_dir), vec![] as Vec<PathBuf>);
    }

    #[test]
    fn interrupted_removals_are_hidden_and_swept() {
        let (env, _origin) = registered();
        let kept = create(&env, "origin", "live");
        let doomed = create(&env, "origin", "feat");
        // An interrupted remove_context leaves the renamed checkout behind.
        let leftover = doomed.path.with_file_name("feat.deleting");
        std::fs::rename(&doomed.path, &leftover).unwrap();

        assert_eq!(list_contexts(&env.cfg), vec![kept.clone()]);

        sweep_deleting(&env.cfg);

        assert!(!leftover.exists());
        assert_eq!(list_contexts(&env.cfg), vec![kept]);
    }

    #[test]
    fn remove_context_replaces_a_stale_leftover() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        let stale = ctx.path.with_file_name("feat.deleting");
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join("junk"), "x\n").unwrap();

        remove_context(&ctx).unwrap();

        assert!(!ctx.path.exists());
        assert!(!stale.exists());
    }

    #[test]
    fn create_rejects_names_reserved_for_deletion() {
        let (env, _origin) = registered();

        let err =
            create_context(&env.cfg, "origin", "feat.deleting", None).expect_err("must reject");

        assert!(err.to_string().contains(".deleting"));
    }

    #[test]
    fn staged_removal_hides_the_context_until_finished() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "one");

        let doomed = stage_removal(&ctx).unwrap();

        assert!(doomed.is_dir());
        assert_eq!(list_contexts(&env.cfg), vec![]);
        finish_removal(&doomed).unwrap();
        assert!(!doomed.exists());
    }

    #[test]
    fn empty_archive_deletes_all_archived_contexts() {
        let (env, _origin) = registered();
        archive_context(&env.cfg, &create(&env, "origin", "one")).unwrap();
        archive_context(&env.cfg, &create(&env, "origin", "two")).unwrap();
        let kept = create(&env, "origin", "live");

        empty_archive(&env.cfg).unwrap();

        assert_eq!(list_archived(&env.cfg), vec![]);
        assert_eq!(list_contexts(&env.cfg), vec![kept]);
    }

    #[test]
    fn prune_deletes_only_archives_past_the_cutoff() {
        let (mut env, _origin) = registered();
        env.cfg.prune_after_days = 30;
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        let old = archive_context(&env.cfg, &create(&env, "origin", "old")).unwrap();
        let fresh = archive_context(&env.cfg, &create(&env, "origin", "fresh")).unwrap();
        let unstamped = archive_context(&env.cfg, &create(&env, "origin", "unstamped")).unwrap();
        let live = create(&env, "origin", "live");
        backdate_archived(&old, 31 * day);
        backdate_archived(&fresh, 29 * day);
        std::fs::remove_file(archived_marker(&unstamped)).unwrap();
        let now = SystemTime::now();

        assert_eq!(
            prunable(&env.cfg, now),
            vec![old.clone(), unstamped.clone()]
        );
        assert_eq!(prune_archive(&env.cfg, now).unwrap(), 2);

        assert_eq!(list_archived(&env.cfg), vec![fresh]);
        assert_eq!(list_contexts(&env.cfg), vec![live]);
        assert!(!old.path.exists());
        assert!(!unstamped.path.exists());
    }
}
