//! Forges: the services that host a repo's pull requests. A repo's forge
//! is read from the host of its remote URL, because a context may hold
//! repos from several forges.

use crate::errors::{Result, msg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    GitHub,
    GitLab,
}

impl Forge {
    /// The forge of a remote URL. Hosts that name GitLab are GitLab; every
    /// other host counts as GitHub.
    pub fn of(remote_url: &str) -> Forge {
        if host(remote_url).contains("gitlab") {
            Forge::GitLab
        } else {
            Forge::GitHub
        }
    }
}

/// The command that opens the current branch's pull request in the
/// browser. It runs in the checkout, where the forge's CLI finds the pull
/// request itself.
pub fn pr_view_command(remote_url: &str) -> Vec<String> {
    let command: &[&str] = match Forge::of(remote_url) {
        Forge::GitHub => &["gh", "pr", "view", "--web"],
        Forge::GitLab => &["glab", "mr", "view", "--web"],
    };
    command.iter().map(|s| s.to_string()).collect()
}

/// The most urgent fact about the latest pull request of `branch`: merged,
/// closed, conflicts, failing, draft, pending or ready. None without a pull
/// request, and for a forge whose status ctx cannot read.
///
/// `run` runs a command and returns the first line of its output.
pub fn pr_status(
    remote_url: &str,
    branch: &str,
    run: impl Fn(&[&str]) -> Option<String>,
) -> Option<String> {
    match Forge::of(remote_url) {
        Forge::GitHub => github_pr_status(remote_url, branch, run),
        Forge::GitLab => None,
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

/// The (owner, repo) of a git remote URL, tolerating ssh/https/scp forms.
fn owner_and_repo(url: &str) -> Result<(String, String)> {
    let trimmed = url.strip_suffix(".git").unwrap_or(url).replace(':', "/");
    let mut parts = trimmed.rsplitn(3, '/');
    let repo = parts.next().unwrap_or_default();
    let owner = parts.next().unwrap_or_default();
    if parts.next().is_none() || owner.is_empty() || repo.is_empty() {
        return msg(format!("cannot parse owner/repo from remote URL '{url}'"));
    }
    Ok((owner.to_string(), repo.to_string()))
}

const GITHUB_QUERY: &str = "
query($owner: String!, $repo: String!, $branch: String!) {
  repository(owner: $owner, name: $repo) {
    pullRequests(headRefName: $branch, first: 1, orderBy: {field: CREATED_AT, direction: DESC}) {
      nodes {
        state
        isDraft
        mergeable
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
      }
    }
  }
}
";
const GITHUB_JQ: &str = ".data.repository.pullRequests.nodes[0]\
 | if . == null then empty else\
 [.state, (.isDraft | tostring), .mergeable,\
 (.commits.nodes[0].commit.statusCheckRollup.state // \"NONE\")]\
 | join(\" \") end";

fn github_pr_status(
    remote_url: &str,
    branch: &str,
    run: impl Fn(&[&str]) -> Option<String>,
) -> Option<String> {
    let (owner, repo) = owner_and_repo(remote_url).ok()?;
    let raw = run(&[
        "gh",
        "api",
        "graphql",
        "-F",
        &format!("owner={owner}"),
        "-F",
        &format!("repo={repo}"),
        "-F",
        &format!("branch={branch}"),
        "-f",
        &format!("query={GITHUB_QUERY}"),
        "--jq",
        GITHUB_JQ,
    ])?;
    github_state(&raw.to_lowercase())
}

/// Collapse '<state> <draft> <mergeable> <ci>' into the most urgent fact.
fn github_state(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    let [state, draft, mergeable, ci] = parts.as_slice() else {
        return None;
    };
    let fact = if *state == "merged" || *state == "closed" {
        state
    } else if *mergeable == "conflicting" {
        "conflicts"
    } else if *ci == "failure" || *ci == "error" {
        "failing"
    } else if *draft == "true" {
        "draft"
    } else if *ci == "pending" || *ci == "expected" {
        "pending"
    } else {
        "ready"
    };
    Some(fact.to_string())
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
            assert_eq!(pr_view_command(url), ["gh", "pr", "view", "--web"]);
        }
    }

    #[test]
    fn gitlab_remotes_use_glab() {
        for url in [
            "git@gitlab.com:jane/tool.git",
            "https://gitlab.example.com/jane/tool.git",
            "ssh://git@gitlab.com/jane/tool.git",
        ] {
            assert_eq!(pr_view_command(url), ["glab", "mr", "view", "--web"]);
        }
    }

    #[test]
    fn github_state_collapses_to_the_most_urgent_fact() {
        for (raw, state) in [
            ("merged false mergeable none", Some("merged")),
            ("closed false conflicting failure", Some("closed")),
            ("open false conflicting success", Some("conflicts")),
            ("open true mergeable failure", Some("failing")),
            ("open false mergeable error", Some("failing")),
            ("open true mergeable success", Some("draft")),
            ("open false mergeable pending", Some("pending")),
            ("open false unknown success", Some("ready")),
            ("open false mergeable none", Some("ready")),
            ("garbage", None),
        ] {
            assert_eq!(github_state(raw).as_deref(), state, "raw: {raw}");
        }
    }

    #[test]
    fn owner_and_repo_parses_remote_url_forms() {
        for url in [
            "git@github.com:jane/tool.git",
            "https://github.com/jane/tool.git",
            "https://github.com/jane/tool",
            "ssh://git@github.com/jane/tool.git",
        ] {
            assert_eq!(
                owner_and_repo(url).unwrap(),
                ("jane".to_string(), "tool".to_string())
            );
        }
    }

    #[test]
    fn owner_and_repo_rejects_unparseable_urls() {
        let err = owner_and_repo("nonsense").expect_err("must reject");

        assert!(err.to_string().contains("cannot parse"));
    }

    #[test]
    fn a_gitlab_remote_is_not_asked_on_github() {
        let status = pr_status("git@gitlab.com:jane/tool.git", "main", |argv| {
            panic!("ran {argv:?}")
        });

        assert_eq!(status, None);
    }

    #[test]
    fn a_github_remote_is_asked_with_gh() {
        let status = pr_status("git@github.com:jane/tool.git", "main", |argv| {
            assert_eq!(argv[0], "gh");
            assert!(argv.contains(&"owner=jane") && argv.contains(&"branch=main"));
            Some("OPEN false MERGEABLE FAILURE".to_string())
        });

        assert_eq!(status.as_deref(), Some("failing"));
    }
}
