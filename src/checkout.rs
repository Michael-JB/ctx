//! Checkouts: full clones of registered repos, and git queries on them.

use std::path::Path;
use std::time::Duration;

use crate::config::Config;
use crate::errors::{Result, msg};
use crate::git::{git, git_quiet};
use crate::repos;

/// Clone `repo` to `path` on a new `branch`. If `refresh` is given and no
/// base is given, its result is awaited and used instead of fetching here.
pub fn clone(
    cfg: &Config,
    repo: &str,
    path: &Path,
    branch: &str,
    base: Option<&str>,
    refresh: Option<&repos::Refresh>,
) -> Result<()> {
    let mirror = repos::registered(cfg, repo)?;
    let (base, fetch_base) = match base {
        None => {
            match refresh {
                Some(refresh) => refresh.wait()?,
                None => repos::update_repo(cfg, repo)?,
            }
            (repos::default_branch(cfg, repo)?, false)
        }
        // The mirror only carries the default branch; fetch the base into the clone.
        Some(base) => (base.to_string(), true),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Do not delete on failure a directory that existed before the clone.
    let preexisting = path.exists();
    let checkout = || -> Result<()> {
        let args = ["clone", &mirror.to_string_lossy(), &path.to_string_lossy()];
        // A clone hardlinks the mirror's objects, and git aborts one that
        // races a write to them. Retrying at once races the same write.
        let mut cloned = git_quiet(&args, None);
        for secs in [1, 2, 4, 8] {
            // A failed checkout leaves the clone behind; retrying can't fix it.
            let cleaned_up = std::fs::read_dir(path).map_or(true, |mut dir| dir.next().is_none());
            if cloned.is_ok() || !cleaned_up {
                break;
            }
            std::thread::sleep(Duration::from_secs(secs));
            cloned = git_quiet(&args, None);
        }
        cloned?;
        let url = repos::repo_url(cfg, repo)?;
        git_quiet(&["remote", "set-url", "origin", &url], Some(path))?;
        if fetch_base && git_quiet(&["fetch", "origin", &base], Some(path)).is_err() {
            let _ = std::fs::remove_dir_all(path);
            return msg(format!("branch '{base}' not found on origin of '{repo}'"));
        }
        if !fetch_base
            && !git_quiet(
                &["for-each-ref", &format!("refs/heads/{branch}")],
                Some(path),
            )?
            .is_empty()
        {
            // The clone's default branch may already have the requested name.
            // Check it out instead of creating a new branch.
            git_quiet(&["checkout", branch], Some(path))?;
        } else if !git_quiet(
            &["for-each-ref", &format!("refs/remotes/origin/{base}")],
            Some(path),
        )?
        .is_empty()
        {
            git_quiet(
                &[
                    "checkout",
                    "--no-track",
                    "-b",
                    branch,
                    &format!("origin/{base}"),
                ],
                Some(path),
            )?;
        } else {
            // An empty repo has no commit to branch from. Create the work branch
            // without a commit.
            git_quiet(&["checkout", "--no-track", "-b", branch], Some(path))?;
        }
        Ok(())
    };
    if let Err(err) = checkout() {
        // Remove a partial checkout so the path is free for a retry.
        if !preexisting {
            let _ = std::fs::remove_dir_all(path);
        }
        return Err(err);
    }
    Ok(())
}

/// The checkout's branch, read from `.git/HEAD` to avoid a subprocess.
///
/// Anything but a symbolic ref to a branch (e.g. a detached HEAD's raw
/// hash) reads as no branch, like `git branch --show-current`. So does an
/// unreadable HEAD: a checkout damaged on disk must not break listings.
pub fn current_branch(path: &Path) -> String {
    let Ok(head) = std::fs::read_to_string(path.join(".git").join("HEAD")) else {
        return String::new();
    };
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .unwrap_or("")
        .to_string()
}

const DIRTY: &[&str] = &["status", "--porcelain"];
// Commits on a local branch that no remote branch has.
const UNPUSHED: &[&str] = &["--branches", "--not", "--remotes"];

pub fn is_dirty(path: &Path) -> Result<bool> {
    Ok(!git(DIRTY, Some(path))?.is_empty())
}

pub fn unpushed_commits(path: &Path) -> Result<Vec<String>> {
    let out = git(&[&["log", "--oneline"], UNPUSHED].concat(), Some(path))?;
    if out.is_empty() {
        return Ok(Vec::new());
    }
    Ok(out.lines().map(str::to_string).collect())
}

/// `is_dirty` for a display that must stay quick: a git call that fails
/// or takes longer than `timeout` reads as clean.
pub fn looks_dirty(path: &Path, timeout: Duration) -> bool {
    crate::git::first_line(DIRTY, path, timeout).is_some()
}

/// The number of `unpushed_commits` for a display that must stay quick: a
/// git call that fails or takes longer than `timeout` reads as none.
pub fn unpushed_count(path: &Path, timeout: Duration) -> usize {
    crate::git::first_line(
        &[&["rev-list", "--count"], UNPUSHED].concat(),
        path,
        timeout,
    )
    .and_then(|count| count.parse().ok())
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::fixtures::commit_file;
    use crate::lifecycle::fixtures::one_context;

    #[test]
    fn a_fresh_checkout_is_clean() {
        let (_env, ctx) = one_context();
        let path = &ctx.checkouts[0].path;

        assert!(!is_dirty(path).unwrap());
        assert_eq!(unpushed_commits(path).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn an_uncommitted_file_makes_the_checkout_dirty() {
        let (_env, ctx) = one_context();
        let path = &ctx.checkouts[0].path;

        std::fs::write(path.join("scratch.txt"), "x\n").unwrap();

        assert!(is_dirty(path).unwrap());
    }

    #[test]
    fn a_local_commit_counts_as_unpushed() {
        let (_env, ctx) = one_context();
        let path = &ctx.checkouts[0].path;

        commit_file(path, "work.txt", "x\n");

        assert_eq!(unpushed_commits(path).unwrap().len(), 1);
    }

    #[test]
    fn current_branch_tolerates_a_damaged_checkout() {
        // A context whose removal was interrupted must not break listings.
        let (_env, ctx) = one_context();
        let path = &ctx.checkouts[0].path;
        std::fs::remove_file(path.join(".git").join("HEAD")).unwrap();

        assert_eq!(current_branch(path), "");
    }
}
