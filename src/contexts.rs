use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::checkout;
use crate::config::Config;
use crate::errors::{CtxError, Result, msg};
use crate::proc::new_command;

// ctx stores a context's state here.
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
    /// The name of the context's directory. It is the name the context was
    /// created with, and a rename does not change it.
    pub fn dir_name(&self) -> String {
        dir_name(&self.path)
    }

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

pub fn meta_dir(root: &Path) -> PathBuf {
    root.join(META_DIR)
}

/// The root directory of the context that contains `from`, if any.
pub fn find_root(from: &Path) -> Option<&Path> {
    from.ancestors().find(|dir| stored_name(dir).is_some())
}

/// The context that contains `from`, if any.
pub fn containing(from: &Path) -> Option<Context> {
    find_root(from).and_then(load)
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

/// When the context was archived, if it is.
pub fn archived_at(ctx: &Context) -> Option<SystemTime> {
    mtime(&archived_marker(ctx))
}

/// A context is archived while its marker exists. Its directory stays
/// where it is.
pub fn is_archived(ctx: &Context) -> bool {
    archived_marker(ctx).exists()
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

/// The context at `path`, if the directory is one.
fn load(path: &Path) -> Option<Context> {
    stored_name(path).map(|name| read(path, name))
}

/// The context called `name` at `path`, with the clones found in it,
/// sorted by repo.
fn read(path: &Path, name: String) -> Context {
    let checkouts = sorted_dirs(path)
        .into_iter()
        .filter(|dir| is_clone(dir))
        .map(|dir| Checkout {
            repo: dir_name(&dir),
            path: dir,
        })
        .collect();
    Context {
        name,
        path: path.to_path_buf(),
        checkouts,
    }
}

/// Holds the context's name. A directory is a context when it has one.
pub(crate) fn name_file(path: &Path) -> PathBuf {
    meta_dir(path).join("name")
}

fn stored_name(path: &Path) -> Option<String> {
    let name = std::fs::read_to_string(name_file(path)).ok()?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Every context, live and archived, sorted by directory.
fn list_all(cfg: &Config) -> Vec<Context> {
    sorted_dirs(&cfg.contexts_dir)
        .into_iter()
        .filter(|dir| !dir_name(dir).ends_with(DELETING_SUFFIX))
        .filter_map(|dir| load(&dir))
        .collect()
}

/// The live or the archived contexts, sorted by `recency` (latest first),
/// then by name.
fn list(cfg: &Config, archived: bool, recency: fn(&Context) -> Option<SystemTime>) -> Vec<Context> {
    let mut keyed: Vec<(Option<SystemTime>, Context)> = list_all(cfg)
        .into_iter()
        .filter(|ctx| is_archived(ctx) == archived)
        .map(|ctx| (recency(&ctx), ctx))
        .collect();
    keyed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    keyed.into_iter().map(|(_, ctx)| ctx).collect()
}

/// All live contexts, most recently touched first.
pub fn list_contexts(cfg: &Config) -> Vec<Context> {
    list(cfg, false, last_touched)
}

/// All archived contexts, most recently archived first.
pub fn list_archived(cfg: &Config) -> Vec<Context> {
    list(cfg, true, archived_at)
}

/// The name a context gets for a requested one: whitespace runs become a
/// dash, so the name is safe as a directory and a branch (scripts inside a
/// checkout, shebangs above all, break on a path with spaces). Anything else
/// unfit for either is rejected, not rewritten.
pub fn slug(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join("-")
}

/// Resolve a context name among live and archived contexts alike. Names
/// are unique across both.
pub fn find_any(cfg: &Config, name: &str) -> Result<Context> {
    let name = slug(name);
    list_all(cfg)
        .into_iter()
        .find(|ctx| ctx.name == name)
        .ok_or_else(|| CtxError::Msg(format!("no context '{name}'")))
}

/// Resolve a live context by name.
pub fn find_context(cfg: &Config, name: &str) -> Result<Context> {
    match find_any(cfg, name) {
        Ok(ctx) if is_archived(&ctx) => msg(format!("no context '{name}'")),
        found => found,
    }
}

/// Resolve an archived context by name.
pub fn find_archived(cfg: &Config, name: &str) -> Result<Context> {
    match find_any(cfg, name) {
        Ok(ctx) if is_archived(&ctx) => Ok(ctx),
        _ => msg(format!("no archived context '{name}'")),
    }
}

/// A name is free when no other context, live or archived, has it as its
/// name or as its directory's name. `name` is slugged already.
fn check_name_free(cfg: &Config, name: &str, exclude: Option<&Path>) -> Result<()> {
    let others: Vec<Context> = list_all(cfg)
        .into_iter()
        .filter(|ctx| Some(ctx.path.as_path()) != exclude)
        .collect();
    if let Some(taker) = others.iter().find(|ctx| ctx.name == name) {
        return msg(if is_archived(taker) {
            format!("context name '{name}' is already used by an archived context")
        } else {
            format!("context name '{name}' is already used")
        });
    }
    // A renamed context keeps its directory and branches, which carry its
    // first name. Another context with that name would share both.
    if let Some(holder) = others.iter().find(|ctx| dir_name(&ctx.path) == name) {
        return msg(format!(
            "'{name}' is the directory of context '{}'",
            holder.name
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
    check_name_free(cfg, &slugged, exclude)?;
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

    // The names that `check_name_free` refuses.
    let taken: std::collections::HashSet<String> = list_all(cfg)
        .into_iter()
        .flat_map(|ctx| [dir_name(&ctx.path), ctx.name])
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

/// Create the directory of a new context and store its name. Returns the
/// context, which has no checkouts yet, and the branch its checkouts work on.
pub fn claim(cfg: &Config, name: &str) -> Result<(Context, String)> {
    let (name, branch) = check_new_name(cfg, name, None)?;
    let path = cfg.contexts_dir.join(&name);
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
        std::fs::write(name_file(&path), &name)?;
        Ok(())
    };
    if let Err(err) = fill() {
        let _ = std::fs::remove_dir_all(&path);
        return Err(err);
    }
    Ok((read(&path, name), branch))
}

/// The context as it is on disk now.
pub fn reload(ctx: &Context) -> Context {
    read(&ctx.path, ctx.name.clone())
}

/// The branch that a checkout added to the context works on.
pub fn branch_of(cfg: &Config, ctx: &Context) -> String {
    // A renamed context keeps its first branch name, so read the branch
    // from an existing checkout. Without one, derive it from the directory,
    // which carries the first name too.
    ctx.checkouts
        .iter()
        .map(|checkout| checkout::current_branch(&checkout.path))
        .find(|branch| !branch.is_empty())
        .unwrap_or_else(|| branch_for(cfg, &dir_name(&ctx.path)))
}

/// Archive a context. Its directory does not move.
pub fn archive_context(ctx: &Context) -> Result<()> {
    if is_archived(ctx) {
        return msg(format!("'{}' is already archived", ctx.name));
    }
    // The marker's mtime is the archive date. Set it explicitly: a file
    // system can stamp a new file slightly in the past.
    std::fs::File::create(archived_marker(ctx))?.set_modified(SystemTime::now())?;
    Ok(())
}

/// Make an archived context live again. Its directory does not move.
pub fn unarchive_context(ctx: &Context) -> Result<()> {
    std::fs::remove_file(archived_marker(ctx))?;
    Ok(())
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
    // Written beside the file and renamed over it, so that a crash cannot
    // leave the context without a name.
    let staged = name_file(&ctx.path).with_extension("new");
    std::fs::write(&staged, &name)?;
    std::fs::rename(&staged, name_file(&ctx.path))?;
    Ok(read(&ctx.path, name))
}

/// Rename a context's directory so that listings no longer show it. The
/// returned directory still has to be deleted, by `finish_removal` or by
/// the startup sweep.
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
    // XXX: Stop sweeping the old archive directory in 4.0.
    for root in [&cfg.contexts_dir, &cfg.legacy_archive_dir] {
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

/// Archived contexts at least `prune_after_days` old, as of `now`.
pub fn prunable(cfg: &Config, now: SystemTime) -> Vec<Context> {
    let cutoff = std::time::Duration::from_secs(cfg.prune_after_days.saturating_mul(24 * 60 * 60));
    list_archived(cfg)
        .into_iter()
        .filter(|ctx| {
            archived_at(ctx).is_some_and(|at| now.duration_since(at).unwrap_or_default() >= cutoff)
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
    use crate::config::fixtures::{TestEnv, test_env};
    use crate::git::fixtures::{commit_file, git, origin_repo};
    use crate::repos;

    fn registered() -> (TestEnv, PathBuf) {
        let env = test_env();
        let origin = origin_repo(env.root());
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        (env, origin)
    }

    fn create(env: &TestEnv, repo: &str, name: &str) -> Context {
        crate::lifecycle::create_context(&env.cfg, repo, name, None).unwrap()
    }

    /// The context's only checkout.
    fn co(ctx: &Context) -> &Path {
        let [checkout] = ctx.checkouts.as_slice() else {
            panic!("{} holds {} checkouts", ctx.name, ctx.checkouts.len());
        };
        &checkout.path
    }

    #[test]
    fn a_generated_name_avoids_the_first_name_of_a_renamed_context() {
        let (env, _origin) = registered();
        let first = create(&env, "origin", "holy-tiger");
        rename_context(&env.cfg, &first, "better").unwrap();

        let err = random_name_from(&env.cfg, &["holy"], &["tiger"]).expect_err("none is free");

        assert!(!err.to_string().is_empty());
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
        archive_context(&ctx).unwrap();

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
    fn archive_keeps_the_directory_in_place() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        archive_context(&ctx).unwrap();

        assert!(co(&ctx).join("README.md").exists());
        assert_eq!(list_contexts(&env.cfg), vec![]);
        assert_eq!(list_archived(&env.cfg), vec![ctx]);
    }

    #[test]
    fn archive_stamps_when_it_happened() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        assert_eq!(archived_at(&ctx), None);

        let before = SystemTime::now();
        let archived = ctx.clone();
        archive_context(&archived).unwrap();

        assert!(archived_at(&archived).is_some_and(|at| at >= before));
    }

    #[test]
    fn list_archived_sorts_most_recently_archived_first() {
        let (env, _origin) = registered();
        let older = create(&env, "origin", "older");
        archive_context(&older).unwrap();
        let newer = create(&env, "origin", "newer");
        archive_context(&newer).unwrap();
        set_mtime(&archived_marker(&older), 1_000);
        set_mtime(&archived_marker(&newer), 2_000);

        assert_eq!(list_archived(&env.cfg), vec![newer, older]);
    }

    #[test]
    fn archive_refuses_an_archived_context() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        archive_context(&ctx).unwrap();

        let err = archive_context(&ctx).expect_err("must reject");

        assert!(err.to_string().contains("already archived"));
        assert_eq!(list_archived(&env.cfg), vec![ctx]);
    }

    #[test]
    fn find_archived_resolves_by_name() {
        let (env, _origin) = registered();
        let archived = create(&env, "origin", "feat");
        archive_context(&archived).unwrap();

        assert_eq!(find_archived(&env.cfg, "feat").unwrap(), archived);
    }

    #[test]
    fn find_any_resolves_live_and_archived_contexts() {
        let (env, _origin) = registered();
        let archived = create(&env, "origin", "cold");
        archive_context(&archived).unwrap();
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
        let archived = created.clone();
        archive_context(&archived).unwrap();

        unarchive_context(&archived).unwrap();

        assert_eq!(archived_at(&created), None);
        assert_eq!(list_contexts(&env.cfg), vec![created]);
        assert_eq!(list_archived(&env.cfg), vec![]);
    }

    #[test]
    fn rename_keeps_the_directory_and_the_branch() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");

        let renamed = rename_context(&env.cfg, &ctx, "better").unwrap();

        assert_eq!(renamed.name, "better");
        assert_eq!(renamed.path, ctx.path);
        assert_eq!(checkout::current_branch(co(&renamed)), "feat");
        assert_eq!(list_contexts(&env.cfg), vec![renamed]);
        assert!(find_context(&env.cfg, "feat").is_err());
    }

    #[test]
    fn rename_keeps_an_archived_context_archived() {
        let (env, _origin) = registered();
        let archived = create(&env, "origin", "feat");
        archive_context(&archived).unwrap();

        let renamed = rename_context(&env.cfg, &archived, "better").unwrap();

        assert_eq!(renamed.name, "better");
        assert_eq!(list_archived(&env.cfg), vec![renamed]);
        assert_eq!(list_contexts(&env.cfg), vec![]);
    }

    #[test]
    fn rename_rejects_a_taken_name() {
        let (env, _origin) = registered();
        let ctx = create(&env, "origin", "feat");
        create(&env, "origin", "live");
        archive_context(&create(&env, "origin", "cold")).unwrap();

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
        archive_context(&create(&env, "origin", "one")).unwrap();
        archive_context(&create(&env, "origin", "two")).unwrap();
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
        let old = create(&env, "origin", "old");
        archive_context(&old).unwrap();
        let fresh = create(&env, "origin", "fresh");
        archive_context(&fresh).unwrap();
        let live = create(&env, "origin", "live");
        backdate_archived(&old, 31 * day);
        backdate_archived(&fresh, 29 * day);
        let now = SystemTime::now();

        assert_eq!(prunable(&env.cfg, now), vec![old.clone()]);
        assert_eq!(prune_archive(&env.cfg, now).unwrap(), 1);

        assert_eq!(list_archived(&env.cfg), vec![fresh]);
        assert_eq!(list_contexts(&env.cfg), vec![live]);
        assert!(!old.path.exists());
    }
}
