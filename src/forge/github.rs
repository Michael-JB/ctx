use std::path::Path;
use std::time::Duration;

use super::{Forge, PrState};
use crate::proc::{first_line, new_command};

pub struct GitHub;

impl Forge for GitHub {
    fn open_pr(&self, dir: &Path) -> Result<(), String> {
        super::run_cli(dir, &["gh", "pr", "view", "--web"])
    }

    fn pr_status(
        &self,
        dir: &Path,
        remote_url: &str,
        branch: &str,
        timeout: Duration,
    ) -> Option<PrState> {
        let (owner, repo) = owner_and_repo(remote_url)?;
        let mut cmd = new_command("gh");
        cmd.current_dir(dir).args([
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
        ]);
        let raw = first_line(cmd, timeout)?;
        github_state(&raw.to_lowercase())
    }
}

/// The (owner, repo) of a git remote URL, tolerating ssh/https/scp forms.
fn owner_and_repo(url: &str) -> Option<(String, String)> {
    let trimmed = url.strip_suffix(".git").unwrap_or(url).replace(':', "/");
    let mut parts = trimmed.rsplitn(3, '/');
    let repo = parts.next().unwrap_or_default();
    let owner = parts.next().unwrap_or_default();
    if parts.next().is_none() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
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

/// Collapse '<state> <draft> <mergeable> <ci>' into the most urgent fact.
fn github_state(raw: &str) -> Option<PrState> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    let [state, draft, mergeable, ci] = parts.as_slice() else {
        return None;
    };
    Some(if *state == "merged" {
        PrState::Merged
    } else if *state == "closed" {
        PrState::Closed
    } else if *mergeable == "conflicting" {
        PrState::Conflicts
    } else if *ci == "failure" || *ci == "error" {
        PrState::Failing
    } else if *draft == "true" {
        PrState::Draft
    } else if *ci == "pending" || *ci == "expected" {
        PrState::Pending
    } else {
        PrState::Ready
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_state_collapses_to_the_most_urgent_fact() {
        for (raw, state) in [
            ("merged false mergeable none", Some(PrState::Merged)),
            ("closed false conflicting failure", Some(PrState::Closed)),
            ("open false conflicting success", Some(PrState::Conflicts)),
            ("open true mergeable failure", Some(PrState::Failing)),
            ("open false mergeable error", Some(PrState::Failing)),
            ("open true mergeable success", Some(PrState::Draft)),
            ("open false mergeable pending", Some(PrState::Pending)),
            ("open false unknown success", Some(PrState::Ready)),
            ("open false mergeable none", Some(PrState::Ready)),
            ("garbage", None),
        ] {
            assert_eq!(github_state(raw), state, "raw: {raw}");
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
        assert_eq!(owner_and_repo("nonsense"), None);
    }
}
