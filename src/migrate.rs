//! Moves contexts from the old layout, where a context was a clone at
//! `<root>/<repo>/<name>`, to the current layout, where a context is a
//! directory at `<root>/<name>` that contains its clones. Then moves
//! archived contexts from the old archive directory into the contexts
//! directory, where archived contexts now stay. Then stores the name of
//! every context that does not store it yet.
//!
//! XXX: Remove in 4.0.

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::contexts;
use crate::errors::Result;

// In the old layout, contexts without a repo were git repositories under
// this directory name.
const SCRATCH_DIR: &str = "@scratch";

// Contexts are moved here first, then to their final path. A context with
// the same name as a repo would otherwise be moved onto the directory it
// is being moved out of. Context names cannot start with a dot.
const STAGE_DIR: &str = ".migrating";

// Other files found in a repo's old directory are moved here.
const LEFTOVER_DIR: &str = ".legacy";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub migrated: Vec<String>,
    /// Directories with the other files found in repos' old directories.
    pub leftovers: Vec<PathBuf>,
    pub failed: Vec<String>,
}

fn dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    paths.sort();
    paths
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The old-layout repo directories under `root`, each with the contexts
/// in it.
fn legacy(root: &Path) -> Vec<(PathBuf, Vec<PathBuf>)> {
    dirs(root)
        .into_iter()
        .filter(|dir| !name(dir).starts_with('.') && !contexts::meta_dir(dir).is_dir())
        // A context that is being deleted may already have lost its state
        // directory. It is not an old-layout directory.
        .filter(|dir| !name(dir).ends_with(contexts::DELETING_SUFFIX))
        .map(|dir| {
            let clones = dirs(&dir)
                .into_iter()
                .filter(|clone| clone.join(".git").is_dir())
                .collect::<Vec<_>>();
            (dir, clones)
        })
        .filter(|(_, clones)| !clones.is_empty())
        .collect()
}

/// Whether `migrate` has anything left to do.
pub fn pending(cfg: &Config) -> bool {
    [&cfg.contexts_dir, &cfg.legacy_archive_dir]
        .into_iter()
        .any(|root| !legacy(root).is_empty() || root.join(STAGE_DIR).is_dir())
        || !archived_elsewhere(cfg).is_empty()
        || !unnamed(cfg).is_empty()
}

/// The contexts that do not store their name yet.
fn unnamed(cfg: &Config) -> Vec<PathBuf> {
    dirs(&cfg.contexts_dir)
        .into_iter()
        .filter(|dir| contexts::meta_dir(dir).is_dir())
        .filter(|dir| !contexts::name_file(dir).is_file())
        .filter(|dir| !name(dir).ends_with(contexts::DELETING_SUFFIX))
        .collect()
}

/// Store the directory's name, slugged like every context name, as the
/// name of every context that has none. This step completes a context's
/// migration.
fn name_contexts(cfg: &Config, outcome: &mut Outcome) -> Result<()> {
    for dir in unnamed(cfg) {
        let context = contexts::slug(&name(&dir));
        if contexts::find_any(cfg, &context).is_ok() {
            outcome.failed.push(format!(
                "{context}: not migrated because the name is used; rename the directory '{}', then run `ctx migrate` again",
                dir.display()
            ));
            continue;
        }
        std::fs::write(contexts::name_file(&dir), &context)?;
        if let Some(ctx) = contexts::containing(&dir) {
            crate::envfile::write(cfg, &ctx)?;
        }
        outcome.migrated.push(context);
    }
    Ok(())
}

/// The contexts still in the old archive directory.
fn archived_elsewhere(cfg: &Config) -> Vec<PathBuf> {
    dirs(&cfg.legacy_archive_dir)
        .into_iter()
        .filter(|dir| contexts::meta_dir(dir).is_dir())
        .filter(|dir| !name(dir).ends_with(contexts::DELETING_SUFFIX))
        .collect()
}

/// Move every context in the old archive directory into the contexts
/// directory, marked as archived.
fn move_archived(cfg: &Config, outcome: &mut Outcome) -> Result<()> {
    for archived in archived_elsewhere(cfg) {
        let context = name(&archived);
        let dest = cfg.contexts_dir.join(&context);
        if dest.exists() {
            outcome.failed.push(format!(
                "{context}: not migrated because '{}' exists; rename the directory '{}', then run `ctx migrate` again",
                dest.display(),
                archived.display()
            ));
            continue;
        }
        std::fs::create_dir_all(&cfg.contexts_dir)?;
        std::fs::rename(&archived, &dest)?;
        // The marker's mtime is the archive date; keep one that exists.
        let marker = contexts::meta_dir(&dest).join("archived");
        if !marker.exists() {
            std::fs::File::create(marker)?;
        }
    }
    let _ = std::fs::remove_dir(&cfg.legacy_archive_dir);
    Ok(())
}

/// Convert the clone at `from` into a context under `stage`.
fn stage(from: &Path, repo: &str, stage: &Path) -> std::io::Result<()> {
    let staged = stage.join(name(from));
    let meta = contexts::meta_dir(&staged);
    let git = if repo == SCRATCH_DIR {
        std::fs::rename(from, &staged)?;
        std::fs::create_dir(&meta)?;
        staged.join(".git")
    } else {
        std::fs::create_dir_all(&meta)?;
        std::fs::rename(from, staged.join(repo))?;
        staged.join(repo).join(".git")
    };
    // Rename the marker files instead of rewriting them: their mtime is
    // the timestamp.
    for (old, new) in [("ctx-touched", "touched"), ("ctx-archived", "archived")] {
        let _ = std::fs::rename(git.join(old), meta.join(new));
    }
    let _ = std::fs::remove_file(git.join("agent-status"));
    Ok(())
}

fn migrate_root(cfg: &Config, root: &Path, outcome: &mut Outcome) -> Result<()> {
    let stage_dir = root.join(STAGE_DIR);
    for (repo_dir, clones) in legacy(root) {
        let repo = name(&repo_dir);
        let mut emptied = true;
        for clone in clones {
            let context = name(&clone);
            if stage_dir.join(&context).exists() {
                outcome.failed.push(format!(
                    "{repo}/{context}: the name '{context}' is taken; rename the directory '{}', then run `ctx migrate` again",
                    clone.display()
                ));
                emptied = false;
                continue;
            }
            std::fs::create_dir_all(&stage_dir)?;
            stage(&clone, &repo, &stage_dir)?;
            // A builtin may key state of its own by the live path, also for
            // archived contexts. That path was the clone and is now the context.
            for builtin in crate::builtins::all() {
                builtin.directory_moved(
                    &cfg.contexts_dir.join(&repo).join(&context),
                    &cfg.contexts_dir.join(&context),
                );
            }
        }
        // If a context was not migrated, keep the repo directory in place so
        // the next run finds it.
        if emptied && std::fs::remove_dir(&repo_dir).is_err() && repo_dir.exists() {
            let kept = root.join(LEFTOVER_DIR).join(&repo);
            std::fs::create_dir_all(root.join(LEFTOVER_DIR))?;
            match std::fs::rename(&repo_dir, &kept) {
                Ok(()) => outcome.leftovers.push(kept),
                Err(_) => outcome.leftovers.push(repo_dir),
            }
        }
    }
    // Move every staged context, from this run or an interrupted one, to
    // its final path.
    for staged in dirs(&stage_dir) {
        let context = name(&staged);
        let dest = root.join(&context);
        if dest.exists() {
            outcome.failed.push(format!(
                "{context}: not migrated because '{}' exists; rename the directory '{}', then run `ctx migrate` again",
                dest.display(),
                staged.display()
            ));
            continue;
        }
        std::fs::rename(&staged, &dest)?;
    }
    let _ = std::fs::remove_dir(&stage_dir);
    Ok(())
}

/// Migrate every context, live and archived, to the current layout.
pub fn migrate(cfg: &Config) -> Result<Outcome> {
    let mut outcome = Outcome::default();
    for root in [&cfg.contexts_dir, &cfg.legacy_archive_dir] {
        migrate_root(cfg, root, &mut outcome)?;
    }
    move_archived(cfg, &mut outcome)?;
    name_contexts(cfg, &mut outcome)?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::builtins::claude::transcripts::{project_key, resolved};
    use crate::config::fixtures::{TestEnv, test_env};
    use crate::git::fixtures::origin_repo;
    use crate::repos;

    fn registered() -> TestEnv {
        let env = test_env();
        let origin = origin_repo(env.root());
        repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        env
    }

    /// A context in the old layout: the clone itself.
    fn legacy_context(env: &TestEnv, root: &Path, name: &str) -> PathBuf {
        let path = root.join("origin").join(name);
        crate::checkout::clone(&env.cfg, "origin", &path, name, None, None).unwrap();
        std::fs::write(path.join(".git").join("ctx-touched"), "").unwrap();
        path
    }

    fn names(ctxs: Vec<contexts::Context>) -> Vec<String> {
        ctxs.into_iter().map(|ctx| ctx.name).collect()
    }

    #[test]
    fn nothing_is_pending_in_a_fresh_install() {
        let env = registered();
        crate::lifecycle::create_context(&env.cfg, "origin", "feat", None).unwrap();

        assert!(!pending(&env.cfg));
        assert_eq!(migrate(&env.cfg).unwrap(), Outcome::default());
    }

    #[test]
    fn a_clone_becomes_a_context_holding_it() {
        let env = registered();
        let old = legacy_context(&env, &env.cfg.contexts_dir, "feat");
        assert!(pending(&env.cfg));

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["feat"]);
        assert!(!pending(&env.cfg));
        assert!(!old.exists());
        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert_eq!(ctx.path, env.cfg.contexts_dir.join("feat"));
        assert_eq!(ctx.checkouts.len(), 1);
        assert_eq!(ctx.checkouts[0].repo, "origin");
        assert!(ctx.checkouts[0].path.join("README.md").exists());
        assert!(!env.cfg.contexts_dir.join("origin").exists());
    }

    #[test]
    fn a_context_keeps_when_it_was_last_touched() {
        let env = registered();
        let old = legacy_context(&env, &env.cfg.contexts_dir, "feat");
        let then = SystemTime::now() - Duration::from_secs(3 * 86_400);
        std::fs::File::open(old.join(".git").join("ctx-touched"))
            .unwrap()
            .set_modified(then)
            .unwrap();

        migrate(&env.cfg).unwrap();

        let ctx = contexts::find_context(&env.cfg, "feat").unwrap();
        assert_eq!(contexts::last_touched(&ctx), Some(then));
    }

    #[test]
    fn a_context_named_like_its_repo_migrates() {
        let env = registered();
        legacy_context(&env, &env.cfg.contexts_dir, "origin");
        legacy_context(&env, &env.cfg.contexts_dir, "feat");

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.failed, Vec::<String>::new());
        assert_eq!(names(contexts::list_contexts(&env.cfg)), ["feat", "origin"]);
        let ctx = contexts::find_context(&env.cfg, "origin").unwrap();
        assert!(ctx.checkouts[0].path.join("README.md").exists());
    }

    #[test]
    fn a_scratch_context_becomes_one_holding_no_repo() {
        let env = test_env();
        let old = env.cfg.contexts_dir.join(SCRATCH_DIR).join("pad");
        std::fs::create_dir_all(old.join(".git")).unwrap();
        std::fs::write(old.join("notes.txt"), "keep").unwrap();

        migrate(&env.cfg).unwrap();

        let ctx = contexts::find_context(&env.cfg, "pad").unwrap();
        assert!(ctx.checkouts.is_empty());
        assert!(ctx.path.join("notes.txt").exists());
    }

    #[test]
    fn an_archived_context_renamed_after_a_clash_takes_the_new_name() {
        let env = registered();
        legacy_context(&env, &env.cfg.contexts_dir, "feat");
        let old = legacy_context(&env, &env.cfg.legacy_archive_dir, "feat");
        std::fs::write(old.join(".git").join("ctx-archived"), "").unwrap();

        let outcome = migrate(&env.cfg).unwrap();
        assert_eq!(outcome.migrated, ["feat"]);
        assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
        std::fs::rename(
            env.cfg.legacy_archive_dir.join("feat"),
            env.cfg.legacy_archive_dir.join("feat-old"),
        )
        .unwrap();
        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["feat-old"]);
        assert!(contexts::find_context(&env.cfg, "feat").is_ok());
        assert!(contexts::find_archived(&env.cfg, "feat-old").is_ok());
        assert!(!pending(&env.cfg));
    }

    #[test]
    fn two_directories_with_one_slug_do_not_get_the_same_name() {
        let env = registered();
        for dir in ["two words", "two-words"] {
            std::fs::create_dir_all(contexts::meta_dir(&env.cfg.contexts_dir.join(dir))).unwrap();
        }

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["two-words"]);
        assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
        assert!(pending(&env.cfg));
    }

    #[test]
    fn a_context_without_a_stored_name_gets_its_directory_name() {
        let env = registered();
        let dir = env.cfg.contexts_dir.join("feat");
        std::fs::create_dir_all(contexts::meta_dir(&dir)).unwrap();
        assert!(contexts::find_context(&env.cfg, "feat").is_err());
        assert!(pending(&env.cfg));

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["feat"]);
        assert_eq!(contexts::find_context(&env.cfg, "feat").unwrap().path, dir);
        assert!(!pending(&env.cfg));
    }

    #[test]
    fn a_context_in_the_old_archive_directory_moves_in_archived() {
        let env = registered();
        // Archived by a version that had the directory layout already.
        let old = env.cfg.legacy_archive_dir.join("cold");
        std::fs::create_dir_all(contexts::meta_dir(&old)).unwrap();
        std::fs::write(old.join("notes.txt"), "x").unwrap();
        assert!(pending(&env.cfg));

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["cold"]);
        let ctx = contexts::find_archived(&env.cfg, "cold").unwrap();
        assert_eq!(ctx.path, env.cfg.contexts_dir.join("cold"));
        assert!(ctx.path.join("notes.txt").exists());
        assert!(!pending(&env.cfg));
    }

    #[test]
    fn an_archived_context_whose_directory_is_taken_stays() {
        let env = registered();
        let old = env.cfg.legacy_archive_dir.join("cold");
        std::fs::create_dir_all(contexts::meta_dir(&old)).unwrap();
        std::fs::create_dir_all(env.cfg.contexts_dir.join("cold")).unwrap();

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
        assert!(old.exists());
        assert!(pending(&env.cfg));
    }

    #[test]
    fn archived_contexts_migrate_and_stay_archived() {
        let env = registered();
        let old = legacy_context(&env, &env.cfg.legacy_archive_dir, "cold");
        std::fs::write(old.join(".git").join("ctx-archived"), "").unwrap();

        migrate(&env.cfg).unwrap();

        let ctx = contexts::find_archived(&env.cfg, "cold").unwrap();
        assert_eq!(ctx.path, env.cfg.contexts_dir.join("cold"));
        assert!(!env.cfg.legacy_archive_dir.exists());
        assert!(!pending(&env.cfg));
        assert_eq!(ctx.checkouts[0].repo, "origin");
        assert!(contexts::archived_at(&ctx).is_some());
        assert!(contexts::list_contexts(&env.cfg).is_empty());
    }

    #[test]
    fn files_beside_a_repo_s_contexts_are_kept_aside() {
        let env = registered();
        legacy_context(&env, &env.cfg.contexts_dir, "feat");
        std::fs::write(env.cfg.contexts_dir.join("origin").join(".envrc"), "x").unwrap();

        let outcome = migrate(&env.cfg).unwrap();

        let kept = env.cfg.contexts_dir.join(LEFTOVER_DIR).join("origin");
        assert_eq!(outcome.leftovers, std::slice::from_ref(&kept));
        assert!(kept.join(".envrc").exists());
        assert_eq!(names(contexts::list_contexts(&env.cfg)), ["feat"]);
    }

    #[test]
    fn a_context_being_deleted_is_not_taken_for_the_earlier_layout() {
        let env = registered();
        let doomed = env.cfg.contexts_dir.join("feat.deleting");
        std::fs::create_dir_all(doomed.join("origin").join(".git")).unwrap();

        assert!(!pending(&env.cfg));
        assert_eq!(migrate(&env.cfg).unwrap(), Outcome::default());
        assert!(doomed.exists());
    }

    #[test]
    fn a_context_whose_name_is_taken_stays_to_be_renamed() {
        let env = registered();
        legacy_context(&env, &env.cfg.contexts_dir, "feat");
        let twin = env.cfg.contexts_dir.join("tool").join("feat");
        std::fs::create_dir_all(twin.join(".git")).unwrap();

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["feat"]);
        assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
        assert!(outcome.leftovers.is_empty());
        assert!(twin.exists());
        assert!(pending(&env.cfg));
    }

    #[test]
    fn a_migration_cut_short_is_finished() {
        let env = registered();
        let staged = env.cfg.contexts_dir.join(STAGE_DIR).join("feat");
        std::fs::create_dir_all(contexts::meta_dir(&staged)).unwrap();
        assert!(pending(&env.cfg));

        let outcome = migrate(&env.cfg).unwrap();

        assert_eq!(outcome.migrated, ["feat"]);
        assert!(!pending(&env.cfg));
        assert_eq!(names(contexts::list_contexts(&env.cfg)), ["feat"]);
    }

    #[test]
    fn a_builtin_s_state_follows_the_context() {
        let env = registered();
        let claude_dir = env.root().join("claude");
        let _config_dir = crate::proc::push_env("CLAUDE_CONFIG_DIR", &claude_dir.to_string_lossy());
        let old = legacy_context(&env, &env.cfg.contexts_dir, "feat");
        let projects = claude_dir.join("projects");
        let before = projects.join(project_key(&resolved(&old)));
        std::fs::create_dir_all(&before).unwrap();

        migrate(&env.cfg).unwrap();

        let after = projects.join(project_key(&resolved(&env.cfg.contexts_dir.join("feat"))));
        assert!(after.is_dir());
        assert!(!before.exists());
    }
}
