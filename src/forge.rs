//! Forges: the services that host a repo's pull requests. A repo's forge
//! is read from the host of its remote URL, because a context may hold
//! repos from several forges.

mod github;
mod gitlab;

use std::path::Path;
use std::time::{Duration, Instant};

use crate::proc::new_command;

/// The most urgent fact about a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Merged,
    Closed,
    Conflicts,
    Failing,
    Draft,
    Pending,
    Ready,
}

impl PrState {
    pub const ALL: [PrState; 7] = [
        PrState::Merged,
        PrState::Closed,
        PrState::Conflicts,
        PrState::Failing,
        PrState::Draft,
        PrState::Pending,
        PrState::Ready,
    ];

    /// The state as a status word.
    pub fn word(self) -> &'static str {
        match self {
            PrState::Merged => "merged",
            PrState::Closed => "closed",
            PrState::Conflicts => "conflicts",
            PrState::Failing => "failing",
            PrState::Draft => "draft",
            PrState::Pending => "pending",
            PrState::Ready => "ready",
        }
    }

    pub fn from_word(word: &str) -> Option<PrState> {
        Self::ALL.into_iter().find(|state| state.word() == word)
    }
}

pub trait Forge: Sync {
    /// Open the pull request of the branch checked out in `dir` in the
    /// browser.
    fn open_pr(&self, dir: &Path) -> Result<(), String>;

    /// The state of the latest pull request of `branch`. None without a
    /// pull request, when asking takes longer than `timeout`, and for a
    /// forge whose status ctx cannot read.
    fn pr_status(
        &self,
        _dir: &Path,
        _remote_url: &str,
        _branch: &str,
        _timeout: Duration,
    ) -> Option<PrState> {
        None
    }
}

/// `Forge::open_pr` for the checkout in `dir`.
pub fn open_pr(dir: &Path) -> Result<(), String> {
    let remote = crate::git::git_quiet(&["remote", "get-url", "origin"], Some(dir))
        .map_err(|err| err.to_string())?;
    of(remote.trim()).open_pr(dir)
}

/// `Forge::pr_status` for the checkout in `dir` and its current branch.
pub fn pr_status(dir: &Path, timeout: Duration) -> Option<PrState> {
    // One budget for the three calls.
    let deadline = Instant::now() + timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    let remote = crate::git::first_line(&["remote", "get-url", "origin"], dir, left())?;
    let branch = crate::git::first_line(&["branch", "--show-current"], dir, left())?;
    of(&remote).pr_status(dir, &remote, &branch, left())
}

/// Run a forge's own program in `dir`, to open a pull request.
fn run_cli(dir: &Path, argv: &[&str]) -> Result<(), String> {
    let result = new_command(argv[0])
        .args(&argv[1..])
        .current_dir(dir)
        .output()
        .map_err(|err| err.to_string())?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            "could not open the PR".to_string()
        } else {
            detail.to_string()
        });
    }
    Ok(())
}

/// The forge of a remote URL. Hosts that name GitLab are GitLab; every
/// other host counts as GitHub.
pub fn of(remote_url: &str) -> &'static dyn Forge {
    if host(remote_url).contains("gitlab") {
        &gitlab::GitLab
    } else {
        &github::GitHub
    }
}

/// The host of a remote URL, tolerating ssh/https/scp and local forms.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split_once('@').map_or(rest, |(_, r)| r);
    rest.split(['/', ':'])
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::fixtures::one_context;
    use crate::proc::fake_cli;

    const TIMEOUT: Duration = Duration::from_secs(2);

    /// Stubs for both forges' programs that log how they were called.
    fn stubs(dir: &Path) -> (std::path::PathBuf, [crate::proc::EnvGuard; 2]) {
        let log = dir.join("calls");
        let script = |name: &str| format!("echo {name} \"$@\" >> {}", log.display());
        let guards = [
            fake_cli(dir, "gh", &script("gh")),
            fake_cli(dir, "glab", &script("glab")),
        ];
        (log, guards)
    }

    #[test]
    fn remotes_that_are_not_gitlab_open_a_pr_with_gh() {
        for url in [
            "git@github.com:jane/tool.git",
            "https://github.com/jane/tool.git",
            "ssh://git@github.com/jane/tool.git",
            "/local/mirrors/tool.git",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (log, _stubs) = stubs(dir.path());

            of(url).open_pr(dir.path()).unwrap();

            assert_eq!(std::fs::read_to_string(log).unwrap(), "gh pr view --web\n");
        }
    }

    #[test]
    fn gitlab_remotes_open_a_pr_with_glab() {
        for url in [
            "git@gitlab.com:jane/tool.git",
            "https://gitlab.example.com/jane/tool.git",
            "ssh://git@gitlab.com/jane/tool.git",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (log, _stubs) = stubs(dir.path());

            of(url).open_pr(dir.path()).unwrap();

            assert_eq!(
                std::fs::read_to_string(log).unwrap(),
                "glab mr view --web\n"
            );
        }
    }

    #[test]
    fn a_gitlab_remote_is_not_asked_on_github() {
        let dir = tempfile::tempdir().unwrap();
        let (log, _stubs) = stubs(dir.path());
        let url = "git@gitlab.com:jane/tool.git";

        let status = of(url).pr_status(dir.path(), url, "main", TIMEOUT);

        assert_eq!(status, None);
        assert!(!log.exists());
    }

    #[test]
    fn a_github_remote_is_asked_with_gh() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let _gh = fake_cli(
            dir.path(),
            "gh",
            &format!(
                "echo \"$@\" >> {}; echo 'OPEN false MERGEABLE FAILURE'",
                log.display()
            ),
        );
        let url = "git@github.com:jane/tool.git";

        let status = of(url).pr_status(dir.path(), url, "main", TIMEOUT);

        assert_eq!(status, Some(PrState::Failing));
        let call = std::fs::read_to_string(log).unwrap();
        assert!(call.contains("owner=jane") && call.contains("branch=main"));
    }

    #[test]
    fn pr_status_combines_the_query_fields() {
        let (env, ctx) = one_context();
        let _gh = fake_cli(env.root(), "gh", "echo 'OPEN false MERGEABLE FAILURE'");

        assert_eq!(
            pr_status(&ctx.checkouts[0].path, TIMEOUT),
            Some(PrState::Failing)
        );
    }

    #[test]
    fn pr_status_without_a_pr_is_empty() {
        let (env, ctx) = one_context();
        let _gh = fake_cli(env.root(), "gh", "exit 0");

        assert_eq!(pr_status(&ctx.checkouts[0].path, TIMEOUT), None);
    }

    #[test]
    fn pr_swallows_gh_failures() {
        let (env, ctx) = one_context();
        let _gh = fake_cli(env.root(), "gh", "exit 1");

        assert_eq!(pr_status(&ctx.checkouts[0].path, TIMEOUT), None);
    }
}
