use super::Forge;
use crate::errors::{Result, msg};

pub struct GitHub;

impl Forge for GitHub {
    fn pr_view_command(&self) -> Vec<String> {
        ["gh", "pr", "view", "--web"].map(str::to_string).to_vec()
    }

    fn pr_status(
        &self,
        remote_url: &str,
        branch: &str,
        run: &dyn Fn(&[&str]) -> Option<String>,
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
}
