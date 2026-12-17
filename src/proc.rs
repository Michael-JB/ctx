//! The programs ctx runs and the environment it reads.
//!
//! Every subprocess is built with `new_command`, and the environment is
//! read with `env_var` or `env_vars`. Under tests, both see variables that
//! one test set for its own thread, because tests share the process.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// A command for `program`.
pub(crate) fn new_command(program: &str) -> Command {
    #[cfg(not(test))]
    let cmd = Command::new(program);
    #[cfg(test)]
    let cmd = test_env::command(program);
    cmd
}

/// Wraps a closure that will run on another thread, so that the thread
/// sees the same environment as the caller.
#[cfg(not(test))]
pub(crate) fn carry_env<R, F: FnOnce() -> R + Send>(f: F) -> F {
    f
}
#[cfg(test)]
pub(crate) use test_env::carry as carry_env;

pub(crate) fn env_var(key: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(value) = test_env::get(key) {
        return Some(value);
    }
    std::env::var(key).ok()
}

/// Whether the variable is set and not empty.
pub(crate) fn env_truthy(key: &str) -> bool {
    env_var(key).is_some_and(|value| !value.is_empty())
}

/// The whole environment.
pub(crate) fn env_vars() -> BTreeMap<String, String> {
    #[allow(unused_mut)]
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    #[cfg(test)]
    test_env::overlay(&mut env);
    env
}

/// The first line a command prints, or None if it fails, prints nothing or
/// takes longer than `timeout`.
pub(crate) fn first_line(mut cmd: Command, timeout: Duration) -> Option<String> {
    use std::io::Read;

    use wait_timeout::ChildExt;

    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let deadline = std::time::Instant::now() + timeout;
    let mut child = cmd.spawn().ok()?;
    // Drain stdout on a thread so a chatty provider can't fill the pipe and
    // deadlock against the timed wait. The result comes over a channel: the
    // timeout must bound the read as well as the wait, because a spawned
    // grandchild can hold the pipe open long after the provider exits.
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let status = match child.wait_timeout(timeout).ok()? {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    let buf = rx.recv_timeout(remaining).ok()?;
    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    let first = text.trim().lines().next()?.trim().to_string();
    Some(first)
}

/// The home directory of a passwd entry produced by `lookup`.
///
/// getpwnam/getpwuid share a static buffer; ctx only calls them from these
/// rare fallbacks, never concurrently with themselves in practice.
fn passwd_home(lookup: impl FnOnce() -> *mut libc::passwd) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let entry = lookup();
    if entry.is_null() {
        return None;
    }
    let dir = unsafe { (*entry).pw_dir };
    if dir.is_null() {
        return None;
    }
    let bytes = unsafe { std::ffi::CStr::from_ptr(dir) }.to_bytes();
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

pub(crate) fn user_home(user: &str) -> Option<PathBuf> {
    let name = std::ffi::CString::new(user).ok()?;
    passwd_home(|| unsafe { libc::getpwnam(name.as_ptr()) })
}

/// $HOME, falling back to the pwd database.
pub(crate) fn home() -> PathBuf {
    if let Some(home) = env_var("HOME").filter(|home| !home.is_empty()) {
        return PathBuf::from(home);
    }
    passwd_home(|| unsafe { libc::getpwuid(libc::getuid()) }).unwrap_or_else(|| PathBuf::from("/"))
}

/// Quote `s` as one word for a POSIX shell.
pub fn quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if s.chars().all(safe) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r#"'"'"'"#))
}

#[cfg(test)]
pub use test_env::{EnvGuard, fake_cli, push_env, remove_at_exit};

#[cfg(test)]
mod test_env {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Mutex, OnceLock};

    static GIT_ISOLATION: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();

    static DOOMED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Delete the directory when the process exits. For directories owned
    /// by statics, which are never dropped.
    pub fn remove_at_exit(dir: &Path) {
        extern "C" fn remove_all() {
            if let Ok(doomed) = DOOMED.lock() {
                for dir in doomed.iter() {
                    let _ = std::fs::remove_dir_all(dir);
                }
            }
        }
        let mut doomed = DOOMED.lock().unwrap();
        if doomed.is_empty() {
            unsafe { libc::atexit(remove_all) };
        }
        doomed.push(dir.to_path_buf());
    }

    /// A git config for every test subprocess, so that no test reads the
    /// user's. It applies to every program because any of them may run git.
    fn isolated_gitconfig() -> &'static Path {
        let (_, path) = GIT_ISOLATION.get_or_init(|| {
            let dir = tempfile::tempdir().expect("create git isolation dir");
            let path = dir.path().join("gitconfig");
            std::fs::write(
                &path,
                "[user]\n\tname = Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n",
            )
            .expect("write isolated gitconfig");
            remove_at_exit(dir.path());
            (dir, path)
        });
        path
    }

    /// The git behind macOS's /usr/bin/git, when that is the git on PATH.
    /// It is a shim which looks the real git up on every call, and the
    /// tests make a lot of them.
    fn real_git() -> Option<&'static Path> {
        static REAL_GIT: OnceLock<Option<PathBuf>> = OnceLock::new();
        REAL_GIT
            .get_or_init(|| {
                if !cfg!(target_os = "macos") {
                    return None;
                }
                let on_path = std::env::split_paths(&std::env::var_os("PATH")?)
                    .map(|dir| dir.join("git"))
                    .find(|git| git.is_file())?;
                if on_path != Path::new("/usr/bin/git") {
                    return None;
                }
                let output = Command::new("xcrun").args(["-f", "git"]).output().ok()?;
                let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
                (output.status.success() && path.is_file()).then_some(path)
            })
            .as_deref()
    }

    thread_local! {
        static EXTRA_ENV: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn command(program: &str) -> Command {
        // A PATH this thread set may hold a stub of the program.
        let real = (program == "git" && get("PATH").is_none())
            .then(real_git)
            .flatten();
        let mut cmd = match real {
            Some(git) => Command::new(git),
            None => Command::new(program),
        };
        cmd.env("GIT_CONFIG_GLOBAL", isolated_gitconfig());
        cmd.env("GIT_CONFIG_SYSTEM", "/dev/null");
        EXTRA_ENV.with(|extra| {
            for (key, value) in extra.borrow().iter() {
                cmd.env(key, value);
            }
        });
        cmd
    }

    /// Set an environment variable for this thread, until the guard drops.
    pub fn push_env(key: &str, value: &str) -> EnvGuard {
        EXTRA_ENV.with(|extra| {
            extra
                .borrow_mut()
                .push((key.to_string(), value.to_string()));
        });
        EnvGuard
    }

    pub struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            EXTRA_ENV.with(|extra| {
                extra.borrow_mut().pop();
            });
        }
    }

    /// Put a stub script named `name` first on this thread's PATH. The
    /// stub is stored in `<dir>/bin`.
    pub fn fake_cli(dir: &Path, name: &str, script: &str) -> EnvGuard {
        use std::os::unix::fs::PermissionsExt;

        let bin_dir = dir.join("bin");
        let _ = std::fs::create_dir(&bin_dir);
        let stub = bin_dir.join(name);
        std::fs::write(&stub, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        push_env("PATH", &format!("{}:{path}", bin_dir.display()))
    }

    /// The latest value pushed for the variable on this thread.
    pub fn get(key: &str) -> Option<String> {
        EXTRA_ENV.with(|extra| {
            extra
                .borrow()
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        })
    }

    pub fn overlay(env: &mut BTreeMap<String, String>) {
        EXTRA_ENV.with(|extra| {
            for (key, value) in extra.borrow().iter() {
                env.insert(key.clone(), value.clone());
            }
        });
    }

    pub fn carry<R, F: FnOnce() -> R + Send>(f: F) -> impl FnOnce() -> R + Send {
        let snapshot: Vec<(String, String)> = EXTRA_ENV.with(|extra| extra.borrow().clone());
        move || {
            EXTRA_ENV.with(|extra| *extra.borrow_mut() = snapshot);
            f()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_quotes_only_what_a_shell_would_split() {
        assert_eq!(quote(""), "''");
        assert_eq!(quote("plain-word_1.txt"), "plain-word_1.txt");
        assert_eq!(quote("two words"), "'two words'");
        assert_eq!(quote("it's"), r#"'it'"'"'s'"#);
    }
}
