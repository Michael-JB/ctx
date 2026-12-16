//! Forges: the services that host a repo's pull requests. A repo's forge
//! is read from the host of its remote URL, because a context may hold
//! repos from several forges.

mod github;
mod gitlab;

pub trait Forge: Sync {
    /// The command that opens the current branch's pull request in the
    /// browser. It runs in the checkout, where the forge's CLI finds the
    /// pull request itself.
    fn pr_view_command(&self) -> Vec<String>;

    /// The most urgent fact about the latest pull request of `branch`:
    /// merged, closed, conflicts, failing, draft, pending or ready. None
    /// without a pull request, and for a forge whose status ctx cannot read.
    ///
    /// `run` runs a command and returns the first line of its output.
    fn pr_status(
        &self,
        _remote_url: &str,
        _branch: &str,
        _run: &dyn Fn(&[&str]) -> Option<String>,
    ) -> Option<String> {
        None
    }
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

    #[test]
    fn non_gitlab_remotes_default_to_gh() {
        for url in [
            "git@github.com:jane/tool.git",
            "https://github.com/jane/tool.git",
            "ssh://git@github.com/jane/tool.git",
            "/local/mirrors/tool.git",
        ] {
            assert_eq!(of(url).pr_view_command(), ["gh", "pr", "view", "--web"]);
        }
    }

    #[test]
    fn gitlab_remotes_use_glab() {
        for url in [
            "git@gitlab.com:jane/tool.git",
            "https://gitlab.example.com/jane/tool.git",
            "ssh://git@gitlab.com/jane/tool.git",
        ] {
            assert_eq!(of(url).pr_view_command(), ["glab", "mr", "view", "--web"]);
        }
    }

    #[test]
    fn a_gitlab_remote_is_not_asked_on_github() {
        let status = of("git@gitlab.com:jane/tool.git").pr_status(
            "git@gitlab.com:jane/tool.git",
            "main",
            &|argv| panic!("ran {argv:?}"),
        );

        assert_eq!(status, None);
    }

    #[test]
    fn a_github_remote_is_asked_with_gh() {
        let status = of("git@github.com:jane/tool.git").pr_status(
            "git@github.com:jane/tool.git",
            "main",
            &|argv| {
                assert_eq!(argv[0], "gh");
                assert!(argv.contains(&"owner=jane") && argv.contains(&"branch=main"));
                Some("OPEN false MERGEABLE FAILURE".to_string())
            },
        );

        assert_eq!(status.as_deref(), Some("failing"));
    }
}
