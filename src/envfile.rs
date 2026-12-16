//! Repo environments. The user writes one shell file per repo with that
//! repo's variables. Each context has a generated file that sources the
//! files of the repos in the context.
//!
//! The path of the context's file does not change when repos are added.
//! Shells and agents that were given the path once also get the variables
//! of repos added later.

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::contexts::{Context, meta_dir};
use crate::errors::Result;
use crate::proc::quote;

/// The environment variable set in a context's session. Its value is the
/// path of the context's file.
pub const SESSION_VARIABLE: &str = "CTX_ENV";

/// The path of the user's environment file for `repo`.
pub fn repo_file(cfg: &Config, repo: &str) -> PathBuf {
    cfg.env_dir.join(format!("{repo}.sh"))
}

/// The path of the generated file for the context at `root`.
pub fn context_file(root: &Path) -> PathBuf {
    meta_dir(root).join("env.sh")
}

/// Rewrite the context's file to match its current checkouts.
pub fn write(cfg: &Config, ctx: &Context) -> Result<()> {
    let mut script = String::from("# Written by ctx; edit the files this sources instead.\n");
    for checkout in &ctx.checkouts {
        // Each line checks that the repo's file exists, so the file can be
        // created or deleted after this is written.
        let file = quote(&repo_file(cfg, &checkout.repo).to_string_lossy());
        script.push_str(&format!("if [ -f {file} ]; then . {file}; fi\n"));
    }
    std::fs::write(context_file(&ctx.path), script)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::fixtures::test_env;
    use crate::git::fixtures::{make_origin, origin_repo};
    use crate::lifecycle::RepoSpec;

    #[test]
    fn the_context_file_applies_each_repo_s_environment() {
        let env = test_env();
        for repo in ["origin", "tool"] {
            let origin = make_origin(env.root(), repo, false);
            crate::repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        }
        let specs = [RepoSpec::parse("origin"), RepoSpec::parse("tool")];
        let ctx = crate::lifecycle::fixtures::create(&env.cfg, &specs, "feat", &Default::default())
            .unwrap();
        std::fs::create_dir_all(&env.cfg.env_dir).unwrap();
        // Only one repo has a file. Sourcing must still succeed.
        std::fs::write(repo_file(&env.cfg, "tool"), "export FROM_TOOL=yes\n").unwrap();

        let output = crate::proc::new_command("sh")
            .arg("-c")
            .arg(". \"$1\" && echo \"$FROM_TOOL\"")
            .arg("sh")
            .arg(context_file(&ctx.path))
            .output()
            .unwrap();

        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "yes");
    }

    #[test]
    fn a_context_without_repos_gets_a_file_too() {
        let env = test_env();

        let ctx =
            crate::lifecycle::fixtures::create(&env.cfg, &[], "pad", &Default::default()).unwrap();

        assert!(context_file(&ctx.path).is_file());
    }

    #[test]
    fn adding_a_repo_adds_its_environment() {
        let env = test_env();
        let origin = origin_repo(env.root());
        crate::repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        let ctx =
            crate::lifecycle::fixtures::create(&env.cfg, &[], "pad", &Default::default()).unwrap();

        crate::lifecycle::fixtures::add_repos(
            &env.cfg,
            &ctx,
            &[RepoSpec::parse("origin")],
            &Default::default(),
        )
        .unwrap();

        let script = std::fs::read_to_string(context_file(&ctx.path)).unwrap();
        assert!(script.contains("origin.sh"));
    }
}
