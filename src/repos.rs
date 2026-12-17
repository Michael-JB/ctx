use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::config::Config;
use crate::errors::{CtxError, Result, msg};
use crate::git::{git, git_quiet};

pub fn repo_path(cfg: &Config, name: &str) -> PathBuf {
    cfg.repos_dir.join(format!("{name}.git"))
}

/// The path of a registered repo, or an error that says how to register it.
pub fn registered(cfg: &Config, name: &str) -> Result<PathBuf> {
    let path = repo_path(cfg, name);
    if !path.exists() {
        return msg(format!(
            "repo '{name}' is not registered (ctx repo add <url>)"
        ));
    }
    Ok(path)
}

pub fn repo_names(cfg: &Config) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(&cfg.repos_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Names are checked on `repo add` only: a mirror from before that
            // stays listed so it can still be removed.
            name.strip_suffix(".git")
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

pub fn name_from_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or(trimmed);
    last.strip_suffix(".git").unwrap_or(last).to_string()
}

/// Whether a git call failed for want of credentials it could not prompt for.
pub fn needs_credentials(err: &CtxError) -> bool {
    matches!(err, CtxError::Git(git) if git.needs_credentials())
}

/// The scheme, userinfo, host and path of a URL, or None for scp/local forms.
fn split_url(url: &str) -> Option<(&str, Option<&str>, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (userinfo, host) = match authority.rsplit_once('@') {
        Some((userinfo, host)) => (Some(userinfo), host),
        None => (None, authority),
    };
    Some((scheme, userinfo, host, path))
}

/// The username a URL carries (`https://user@host/...`), if any.
pub fn url_username(url: &str) -> Option<&str> {
    let (_, userinfo, _, _) = split_url(url)?;
    let userinfo = userinfo?;
    Some(userinfo.split_once(':').map_or(userinfo, |(user, _)| user))
}

/// The URL with these credentials in place of any it carries, so every
/// later transfer from the mirror (and the contexts cloned off it) has them.
pub fn with_credentials(url: &str, username: &str, password: &str) -> String {
    let Some((scheme, _, host, path)) = split_url(url) else {
        return url.to_string();
    };
    let userinfo = format!("{}:{}", percent_encode(username), percent_encode(password));
    if path.is_empty() {
        format!("{scheme}://{userinfo}@{host}")
    } else {
        format!("{scheme}://{userinfo}@{host}/{path}")
    }
}

/// The URL without its password, for display.
pub fn display_url(url: &str) -> String {
    let Some((scheme, Some(userinfo), host, path)) = split_url(url) else {
        return url.to_string();
    };
    let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
    if path.is_empty() {
        format!("{scheme}://{user}@{host}")
    } else {
        format!("{scheme}://{user}@{host}/{path}")
    }
}

// Git percent-decodes userinfo, so anything a value shares with the URL
// syntax (':', '@', '/', '%') has to be encoded; unreserved bytes pass.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Populate a mirror's LFS store, which bare fetches leave empty.
///
/// Clones smudge against the mirror, so a missing object there fails every
/// checkout. The .gitattributes probe keeps repos without LFS away from the
/// lfs command, which may not even be installed.
fn fetch_lfs(path: &Path, branch: &str) -> Result<()> {
    let probe = git_quiet(
        &[
            "grep",
            "--quiet",
            "filter=lfs",
            branch,
            "--",
            ".gitattributes",
            "*/.gitattributes",
        ],
        Some(path),
    );
    if probe.is_err() {
        return Ok(());
    }
    git_quiet(&["lfs", "fetch", "origin", branch], Some(path))?;
    Ok(())
}

// GitHub and GitLab allow nothing else, so the rule costs no real name,
// and it keeps '/' and '' out of the mirror's path.
fn check_repo_name(name: &str) -> Result<()> {
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || "._-".contains(ch);
    if name.is_empty() || !name.chars().all(allowed) {
        return msg(format!(
            "repo name '{name}' may only use letters, digits, '.', '_' and '-'"
        ));
    }
    // A checkout is a directory of this name in its context: '.' and '..'
    // are not directories of their own, '.git' would make the context look
    // like a repository, and '.ctx' is where a context keeps its own state.
    if name.chars().all(|ch| ch == '.') || name == ".git" || name == crate::contexts::META_DIR {
        return msg(format!("repo name '{name}' is not a usable directory name"));
    }
    // XXX: Remove in 4.0. Only the migration mistakes such a repo's
    // directory for a context that is being deleted.
    let deleting = crate::contexts::DELETING_SUFFIX;
    if name.ends_with(deleting) {
        return msg(format!("repo name '{name}' must not end with '{deleting}'"));
    }
    Ok(())
}

pub fn add_repo(cfg: &Config, url: &str, name: Option<&str>) -> Result<String> {
    let name = match name {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => name_from_url(url),
    };
    check_repo_name(&name)?;
    let path = repo_path(cfg, &name);
    if path.exists() {
        return msg(format!(
            "repo '{name}' already registered at {}",
            path.display()
        ));
    }
    std::fs::create_dir_all(&cfg.repos_dir)?;
    let mirror = || -> Result<()> {
        git_quiet(
            &[
                "clone",
                "--bare",
                "--single-branch",
                url,
                &path.to_string_lossy(),
            ],
            None,
        )?;
        // Bare clones get no fetch refspec; mirror only the default branch.
        let branch = git_quiet(&["symbolic-ref", "--short", "HEAD"], Some(&path))?;
        git_quiet(
            &[
                "config",
                "remote.origin.fetch",
                &format!("+refs/heads/{branch}:refs/heads/{branch}"),
            ],
            Some(&path),
        )?;
        fetch_lfs(&path, &branch)
    };
    if let Err(err) = mirror() {
        // A half-made mirror would squat on the name; leave it unregistered.
        let _ = std::fs::remove_dir_all(&path);
        return Err(err);
    }
    Ok(name)
}

pub fn remove_repo(cfg: &Config, name: &str) -> Result<()> {
    let path = repo_path(cfg, name);
    if !path.exists() {
        return msg(format!("repo '{name}' is not registered"));
    }
    let mut defaults = default_repos(cfg);
    if defaults.iter().any(|default| default == name) {
        defaults.retain(|default| default != name);
        set_default_repos(cfg, &defaults)?;
    }
    std::fs::remove_dir_all(&path)?;
    Ok(())
}

fn default_repos_file(cfg: &Config) -> PathBuf {
    cfg.repos_dir.join("default-repo")
}

/// The default repos for new contexts. Repos that are no longer
/// registered are left out.
pub fn default_repos(cfg: &Config) -> Vec<String> {
    let Ok(listed) = std::fs::read_to_string(default_repos_file(cfg)) else {
        return Vec::new();
    };
    listed
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty() && repo_path(cfg, name).exists())
        .map(str::to_string)
        .collect()
}

/// Set the default repos. An empty list clears them.
pub fn set_default_repos(cfg: &Config, names: &[String]) -> Result<()> {
    let file = default_repos_file(cfg);
    if names.is_empty() {
        return match std::fs::remove_file(&file) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        };
    }
    let mut listed = String::new();
    for name in names.iter().collect::<std::collections::BTreeSet<_>>() {
        if !repo_path(cfg, name).exists() {
            return msg(format!("repo '{name}' is not registered"));
        }
        listed.push_str(name);
        listed.push('\n');
    }
    std::fs::write(&file, listed)?;
    Ok(())
}

/// Refresh only the default branch; contexts fetch other branches from origin on demand.
pub fn update_repo(cfg: &Config, name: &str) -> Result<()> {
    let path = repo_path(cfg, name);
    let branch = default_branch(cfg, name)?;
    // A branch unborn on both ends (empty repo) has nothing to fetch, and
    // fetching it would fail; the local check keeps the common case one roundtrip.
    if git_quiet(
        &["for-each-ref", &format!("refs/heads/{branch}")],
        Some(&path),
    )?
    .is_empty()
        && git_quiet(
            &[
                "ls-remote",
                "--heads",
                "origin",
                &format!("refs/heads/{branch}"),
            ],
            Some(&path),
        )?
        .is_empty()
    {
        return Ok(());
    }
    git_quiet(
        &[
            "fetch",
            "origin",
            &format!("+refs/heads/{branch}:refs/heads/{branch}"),
        ],
        Some(&path),
    )?;
    fetch_lfs(&path, &branch)
}

/// The outcome of a mirror refresh running on another thread, for callers
/// that start the fetch early and collect it later.
#[derive(Clone, Default)]
pub struct Refresh(Arc<OnceLock<std::result::Result<(), String>>>);

impl Refresh {
    pub fn finish(&self, result: Result<()>) {
        let _ = self.0.set(result.map_err(|err| err.to_string()));
    }

    pub fn is_pending(&self) -> bool {
        self.0.get().is_none()
    }

    /// Block until the refresh has finished.
    pub fn wait(&self) -> Result<()> {
        self.0.wait().clone().map_err(CtxError::Msg)
    }
}

pub fn repo_url(cfg: &Config, name: &str) -> Result<String> {
    let mirror = repo_path(cfg, name);
    // Listings ask for every repo's URL; reading it saves a git run each.
    if let Some(url) = configured_url(&mirror) {
        return Ok(url);
    }
    Ok(git(&["remote", "get-url", "origin"], Some(&mirror))?)
}

/// The URL of `origin` as the bare repo's config file states it.
fn configured_url(mirror: &Path) -> Option<String> {
    let config = std::fs::read_to_string(mirror.join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
        } else if in_origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            return Some(value.trim().to_string());
        }
    }
    None
}

pub fn default_branch(cfg: &Config, name: &str) -> Result<String> {
    Ok(git_quiet(
        &["symbolic-ref", "--short", "HEAD"],
        Some(&repo_path(cfg, name)),
    )?)
}

#[cfg(test)]
pub mod fixtures {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use crate::config::fixtures::{TestEnv, test_env};
    use crate::git::fixtures::{commit_file, copy_dir, git, make_origin, origin_repo};

    /// A test config with the repo `origin` registered, and the path of
    /// the repository it was registered from.
    pub fn registered() -> (TestEnv, PathBuf) {
        // Copying a mirror made once is much cheaper than the git calls
        // that make one. A mirror names its origin by path, so each copy
        // is pointed at its own.
        static TEMPLATE: OnceLock<(TestEnv, PathBuf)> = OnceLock::new();
        let (template, template_origin) = TEMPLATE.get_or_init(|| {
            let env = test_env();
            let origin = origin_repo(env.root());
            super::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
            crate::proc::remove_at_exit(env.root());
            (env, origin)
        });
        let env = test_env();
        let origin = origin_repo(env.root());
        let mirror = super::repo_path(&env.cfg, "origin");
        std::fs::create_dir_all(&env.cfg.repos_dir).unwrap();
        copy_dir(&super::repo_path(&template.cfg, "origin"), &mirror);
        let config = std::fs::read_to_string(mirror.join("config")).unwrap();
        let template_url = template_origin.to_string_lossy();
        assert!(config.contains(&*template_url));
        std::fs::write(
            mirror.join("config"),
            config.replace(&*template_url, &origin.to_string_lossy()),
        )
        .unwrap();
        (env, origin)
    }

    /// `registered`, plus the repo `tool`, which has a `release` branch
    /// one commit behind `main`.
    pub fn two_repos() -> TestEnv {
        let (env, _origin) = registered();
        let tool = make_origin(env.root(), "tool", false);
        git(&["branch", "release"], &tool);
        commit_file(&tool, "on-main.txt", "x\n");
        super::add_repo(&env.cfg, &tool.to_string_lossy(), None).unwrap();
        env
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::fixtures::test_env;
    use crate::git::GitError;
    use crate::git::fixtures::{
        commit_file, commit_lfs_file, git, lfs_available, make_origin, origin_repo,
    };

    #[test]
    fn name_from_url_derives_the_repo_name() {
        for (url, name) in [
            ("https://github.com/foo/bar.git", "bar"),
            ("https://github.com/foo/bar/", "bar"),
            ("git@github.com:foo/bar.git", "bar"),
            ("/local/path/bar", "bar"),
        ] {
            assert_eq!(name_from_url(url), name);
        }
    }

    #[test]
    fn needs_credentials_spots_a_disabled_prompt() {
        let prompt = CtxError::Git(GitError {
            argv: vec![],
            code: Some(128),
            stdout: String::new(),
            stderr: Some(
                "fatal: could not read Password for 'https://git@host': terminal prompts disabled"
                    .to_string(),
            ),
        });
        let other = CtxError::Git(GitError {
            argv: vec![],
            code: Some(128),
            stdout: String::new(),
            stderr: Some("fatal: Authentication failed for 'https://host/'".to_string()),
        });

        assert!(needs_credentials(&prompt));
        assert!(!needs_credentials(&other));
        assert!(!needs_credentials(&CtxError::Msg("x".to_string())));
    }

    #[test]
    fn url_username_reads_the_userinfo() {
        assert_eq!(url_username("https://git@host/p"), Some("git"));
        assert_eq!(url_username("https://git:pw@host/p"), Some("git"));
        assert_eq!(url_username("https://host/p"), None);
        assert_eq!(url_username("git@github.com:foo/bar.git"), None);
    }

    #[test]
    fn with_credentials_replaces_the_userinfo_encoded() {
        assert_eq!(
            with_credentials("https://git@host/p", "git", "s3cret"),
            "https://git:s3cret@host/p"
        );
        assert_eq!(
            with_credentials("https://old:x@host:8443/p", "a@b", "p:w/%"),
            "https://a%40b:p%3Aw%2F%25@host:8443/p"
        );
        assert_eq!(
            with_credentials("https://host", "u", "p"),
            "https://u:p@host"
        );
        assert_eq!(with_credentials("/local/p", "u", "p"), "/local/p");
    }

    #[test]
    fn display_url_drops_the_password() {
        assert_eq!(
            display_url("https://git:s3cret@host/p"),
            "https://git@host/p"
        );
        assert_eq!(display_url("https://git@host/p"), "https://git@host/p");
        assert_eq!(display_url("/local/p"), "/local/p");
    }

    #[test]
    fn add_repo_registers_under_derived_name() {
        let env = test_env();
        let origin = origin_repo(env.root());

        let name = add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        assert_eq!(name, "origin");
        assert_eq!(repo_names(&env.cfg), ["origin"]);
    }

    #[test]
    fn add_repo_registers_under_given_name() {
        let env = test_env();
        let origin = origin_repo(env.root());

        let name = add_repo(&env.cfg, &origin.to_string_lossy(), Some("custom")).unwrap();

        assert_eq!(name, "custom");
        assert_eq!(repo_names(&env.cfg), ["custom"]);
    }

    #[test]
    fn add_repo_treats_an_empty_name_as_unset() {
        let env = test_env();
        let origin = origin_repo(env.root());

        let name = add_repo(&env.cfg, &origin.to_string_lossy(), Some("")).unwrap();

        assert_eq!(name, "origin");
        assert_eq!(repo_names(&env.cfg), ["origin"]);
    }

    #[test]
    fn add_repo_mirrors_only_the_default_branch() {
        let env = test_env();
        let origin = origin_repo(env.root());
        git(&["branch", "other"], &origin);

        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        let mirror = repo_path(&env.cfg, "origin");
        let branches = git(
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
            &mirror,
        );
        assert_eq!(branches, "main");
    }

    #[test]
    fn repo_names_include_dot_prefixed_repos() {
        // GitHub's `.github` repo is a common one; nothing marks it hidden.
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), Some(".github")).unwrap();

        assert_eq!(repo_names(&env.cfg), [".github"]);
    }

    #[test]
    fn repo_names_skip_a_bare_git_entry() {
        let env = test_env();
        std::fs::create_dir_all(env.cfg.repos_dir.join(".git")).unwrap();

        assert!(repo_names(&env.cfg).is_empty());
    }

    #[test]
    fn repo_names_keep_a_mirror_from_before_names_were_checked() {
        let env = test_env();
        std::fs::create_dir_all(env.cfg.repos_dir.join("a b.git")).unwrap();

        assert_eq!(repo_names(&env.cfg), ["a b"]);
    }

    #[test]
    fn add_repo_rejects_names_outside_the_forge_alphabet() {
        let env = test_env();
        let origin = origin_repo(env.root());

        for name in ["a/b", "my repo", "@scratch", "ü"] {
            let err =
                add_repo(&env.cfg, &origin.to_string_lossy(), Some(name)).expect_err("must reject");
            assert!(err.to_string().contains("may only use"), "{name}");
        }
        for name in [".", "..", ".git", ".ctx"] {
            let err =
                add_repo(&env.cfg, &origin.to_string_lossy(), Some(name)).expect_err("must reject");
            assert!(err.to_string().contains("not a usable"), "{name}");
        }
        let err = add_repo(&env.cfg, &origin.to_string_lossy(), Some("x.deleting"))
            .expect_err("must reject");
        assert!(err.to_string().contains("must not end with"));
        assert!(repo_names(&env.cfg).is_empty());
        assert!(!env.cfg.contexts_dir.exists());
    }

    #[test]
    fn add_repo_accepts_every_forge_name_character() {
        let env = test_env();
        let origin = origin_repo(env.root());

        add_repo(&env.cfg, &origin.to_string_lossy(), Some("A-z_0.9")).unwrap();

        assert_eq!(repo_names(&env.cfg), ["A-z_0.9"]);
    }

    #[test]
    fn add_repo_rejects_duplicates() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        let err = add_repo(&env.cfg, &origin.to_string_lossy(), None)
            .expect_err("duplicate must be rejected");

        assert!(err.to_string().contains("already registered"));
    }

    #[test]
    fn repo_names_empty_without_repos() {
        let env = test_env();

        assert_eq!(repo_names(&env.cfg), Vec::<String>::new());
    }

    #[test]
    fn repo_names_sorted() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), Some("beta")).unwrap();
        add_repo(&env.cfg, &origin.to_string_lossy(), Some("alpha")).unwrap();

        assert_eq!(repo_names(&env.cfg), ["alpha", "beta"]);
    }

    #[test]
    fn configured_url_reads_origin_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let config = "[core]\n\tbare = true\n[remote \"fork\"]\n\turl = wrong\n\
                      [remote \"origin\"]\n\tfetch = +refs/*:refs/*\n\turl = git@host:a/b.git\n";
        std::fs::write(dir.path().join("config"), config).unwrap();

        assert_eq!(
            configured_url(dir.path()).as_deref(),
            Some("git@host:a/b.git")
        );
        assert_eq!(configured_url(&dir.path().join("missing")), None);
    }

    #[test]
    fn repo_url_is_the_registered_url() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        assert_eq!(
            repo_url(&env.cfg, "origin").unwrap(),
            origin.to_string_lossy()
        );
    }

    #[test]
    fn update_repo_picks_up_new_origin_commits() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        commit_file(&origin, "new.txt", "x\n");

        update_repo(&env.cfg, "origin").unwrap();

        let mirror = repo_path(&env.cfg, "origin");
        assert_eq!(
            git(&["rev-parse", "main"], &mirror),
            git(&["rev-parse", "main"], &origin)
        );
    }

    #[test]
    fn update_repo_tolerates_an_empty_repo() {
        let env = test_env();
        let origin = make_origin(env.root(), "empty", true);
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        update_repo(&env.cfg, "empty").unwrap();
    }

    fn lfs_objects(cfg: &Config, name: &str) -> Vec<PathBuf> {
        fn files(dir: &Path, into: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    files(&path, into);
                } else {
                    into.push(path);
                }
            }
        }
        let mut found = Vec::new();
        files(
            &repo_path(cfg, name).join("lfs").join("objects"),
            &mut found,
        );
        found
    }

    #[test]
    fn add_repo_populates_the_lfs_store() {
        if !lfs_available() {
            return;
        }
        let env = test_env();
        let origin = origin_repo(env.root());
        commit_lfs_file(&origin, "data.bin", "payload\n");

        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        assert!(!lfs_objects(&env.cfg, "origin").is_empty());
    }

    #[test]
    fn update_repo_fetches_new_lfs_objects() {
        if !lfs_available() {
            return;
        }
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        commit_lfs_file(&origin, "data.bin", "payload\n");

        update_repo(&env.cfg, "origin").unwrap();

        assert!(!lfs_objects(&env.cfg, "origin").is_empty());
    }

    #[test]
    fn add_repo_skips_lfs_for_repos_without_it() {
        let env = test_env();
        let origin = origin_repo(env.root());

        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        assert!(!repo_path(&env.cfg, "origin").join("lfs").exists());
    }

    #[test]
    fn remove_repo_unregisters() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();

        remove_repo(&env.cfg, "origin").unwrap();

        assert_eq!(repo_names(&env.cfg), Vec::<String>::new());
    }

    #[test]
    fn remove_repo_rejects_unregistered() {
        let env = test_env();

        let err = remove_repo(&env.cfg, "nope").expect_err("unregistered must be rejected");

        assert!(err.to_string().contains("not registered"));
    }

    #[test]
    fn default_repos_are_unset_initially() {
        let env = test_env();

        assert!(default_repos(&env.cfg).is_empty());
    }

    #[test]
    fn default_repos_round_trip_sorted_and_once_each() {
        let env = test_env();
        for name in ["origin", "tool"] {
            let origin = make_origin(env.root(), name, false);
            add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        }

        set_default_repos(&env.cfg, &names(&["tool", "origin", "tool"])).unwrap();
        assert_eq!(default_repos(&env.cfg), ["origin", "tool"]);

        set_default_repos(&env.cfg, &[]).unwrap();
        assert!(default_repos(&env.cfg).is_empty());
    }

    #[test]
    fn a_default_set_before_there_could_be_several_still_reads() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        std::fs::write(default_repos_file(&env.cfg), "origin\n").unwrap();

        assert_eq!(default_repos(&env.cfg), ["origin"]);
    }

    fn names(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn set_default_repos_rejects_unregistered() {
        let env = test_env();

        let err = set_default_repos(&env.cfg, &names(&["nope"]))
            .expect_err("unregistered must be rejected");

        assert!(err.to_string().contains("not registered"));
    }

    #[test]
    fn remove_repo_clears_the_default() {
        let env = test_env();
        let origin = origin_repo(env.root());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        set_default_repos(&env.cfg, &names(&["origin"])).unwrap();

        remove_repo(&env.cfg, "origin").unwrap();

        assert!(default_repos(&env.cfg).is_empty());
        add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        assert!(
            default_repos(&env.cfg).is_empty(),
            "a re-added repo must not resurrect the default"
        );
    }
}
