//! Test support: repo fixtures for the inline tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use crate::proc::{EnvGuard, push_env};

use crate::config::Config;
use crate::git::git_quiet;

/// Run git in a fixture, panicking on failure.
pub fn git(args: &[&str], cwd: &Path) -> String {
    git_quiet(args, Some(cwd)).expect("fixture git call succeeds")
}

/// A Config rooted in a fresh temp dir, which also hosts origin fixtures.
pub struct TestEnv {
    pub cfg: Config,
    dir: tempfile::TempDir,
}

impl TestEnv {
    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    /// A local repo standing in for a remote origin.
    pub fn make_origin(&self, name: &str, empty: bool) -> PathBuf {
        let path = self.root().join(name);
        std::fs::create_dir(&path).unwrap();
        git(&["init"], &path);
        if !empty {
            commit_file(&path, "README.md", "hello\n");
        }
        path
    }

    pub fn origin(&self) -> PathBuf {
        self.make_origin("origin", false)
    }

    /// A git whose https clones demand a password (git's terminal-prompt
    /// failure), then clone `origin` in the URL's place once one is given.
    /// Everything else runs the real git.
    pub fn https_git(&self, origin: &Path) -> EnvGuard {
        let real = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .expect("locate git")
                .stdout,
        )
        .unwrap();
        let script = format!(
            r#"n=$#; i=0
while [ $i -lt $n ]; do
    a=$1; shift; i=$((i+1))
    case "$a" in
        https://*:*@*) a="{origin}" ;;
        https://*) echo "fatal: could not read Password for '$a': terminal prompts disabled" >&2; exit 128 ;;
    esac
    set -- "$@" "$a"
done
exec {real} "$@""#,
            origin = origin.display(),
            real = real.trim(),
        );
        self.fake_cli("git", &script)
    }

    /// Shadow an executable on PATH with a stub script for this thread.
    pub fn fake_cli(&self, name: &str, script: &str) -> EnvGuard {
        use std::os::unix::fs::PermissionsExt;

        let bin_dir = self.root().join("bin");
        let _ = std::fs::create_dir(&bin_dir);
        let stub = bin_dir.join(name);
        std::fs::write(&stub, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        push_env("PATH", &format!("{}:{path}", bin_dir.display()))
    }
}

pub fn test_env() -> TestEnv {
    let dir = tempfile::tempdir().expect("create test dir");
    let cfg = Config {
        contexts_dir: dir.path().join("contexts"),
        repos_dir: dir.path().join("repos"),
        legacy_archive_dir: dir.path().join("archive"),
        env_dir: dir.path().join("env"),
        ..Config::default()
    };
    TestEnv { cfg, dir }
}

pub fn commit_file(repo: &Path, name: &str, content: &str) {
    std::fs::write(repo.join(name), content).unwrap();
    git(&["add", name], repo);
    git(&["commit", "-m", &format!("add {name}")], repo);
}

/// Whether git-lfs is installed; tests that need it return early otherwise.
pub fn lfs_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        git_quiet(&["lfs", "version"], None).is_ok() || {
            eprintln!("git-lfs not installed; skipping");
            false
        }
    })
}

/// Commit a file tracked by git-lfs, installing its filters in the isolated config.
pub fn commit_lfs_file(repo: &Path, name: &str, content: &str) {
    // `git lfs install` rewrites the shared isolated config; serialize against
    // parallel tests racing its lockfile.
    static INSTALL: Mutex<()> = Mutex::new(());
    {
        let _lock = INSTALL.lock().unwrap();
        git(&["lfs", "install"], repo);
    }
    git(&["lfs", "track", name], repo);
    std::fs::write(repo.join(name), content).unwrap();
    git(&["add", ".gitattributes", name], repo);
    git(&["commit", "-m", &format!("add {name}")], repo);
}
