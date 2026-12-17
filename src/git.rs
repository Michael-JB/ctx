use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

// A stalled transfer otherwise hangs forever: ssh sends no keepalives by
// default, so a dead connection is never noticed, and git accepts an
// arbitrarily slow one. Both are capped to about a minute of silence.
const SSH_COMMAND: &str =
    "ssh -o ConnectTimeout=10 -o ServerAliveInterval=15 -o ServerAliveCountMax=3";
const STALL_CONFIG: &[&str] = &[
    "-c",
    "http.lowSpeedLimit=1000",
    "-c",
    "http.lowSpeedTime=60",
];

// Fallback for callers that pass no cwd: the process's own cwd may have been
// deleted under it (e.g. removing the context it sits in), which breaks git.
// All call sites use absolute paths, so any directory that always exists does.
const SAFE_CWD: &str = "/";

/// A failed git call whose message is git's own error when it was captured.
#[derive(Debug)]
pub struct GitError {
    pub argv: Vec<String>,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: Option<String>,
}

impl GitError {
    /// Whether git failed for want of credentials it could not prompt for.
    pub fn needs_credentials(&self) -> bool {
        self.stderr
            .as_deref()
            .is_some_and(|stderr| stderr.contains("terminal prompts disabled"))
    }
}

impl std::error::Error for GitError {}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let detail = self.stderr.as_deref().unwrap_or("").trim();
        if detail.is_empty() {
            write!(f, "command failed ({})", self.argv.join(" "))
        } else {
            write!(f, "{detail}")
        }
    }
}

fn command_with(
    args: &[&str],
    cwd: Option<&Path>,
    ssh_configured: bool,
    keep_prompt: bool,
) -> Command {
    let mut cmd = crate::proc::new_command("git");
    cmd.args(STALL_CONFIG)
        .args(args)
        .current_dir(cwd.unwrap_or(Path::new(SAFE_CWD)));
    if !ssh_configured {
        cmd.env("GIT_SSH_COMMAND", SSH_COMMAND);
    }
    // A prompt would block on a terminal the caller may not be showing.
    if !keep_prompt {
        cmd.env("GIT_TERMINAL_PROMPT", "0");
    }
    cmd
}

fn command(args: &[&str], cwd: Option<&Path>) -> Command {
    command_with(
        args,
        cwd,
        crate::proc::env_var("GIT_SSH_COMMAND").is_some(),
        crate::proc::env_var("GIT_TERMINAL_PROMPT").is_some(),
    )
}

/// Ask git for the credentials of `url` the way it would itself: its
/// helpers first, then a prompt on the terminal (or askpass).
pub fn fill_credentials(url: &str) -> Result<(String, String), GitError> {
    use std::io::Write;

    let args = ["credential", "fill"];
    let mut cmd = command_with(
        &args,
        None,
        crate::proc::env_var("GIT_SSH_COMMAND").is_some(),
        true,
    );
    // The prompt itself goes to the tty, so stderr only ever carries errors.
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|err| spawn_error(&args, err))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = write!(stdin, "url={url}\n\n");
    }
    let output = child
        .wait_with_output()
        .map_err(|err| spawn_error(&args, err))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let field = |name: &str| {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .map(str::to_string)
    };
    match (
        output.status.success(),
        field("username"),
        field("password"),
    ) {
        (true, Some(username), Some(password)) => Ok((username, password)),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(GitError {
                argv: argv(&args),
                code: output.status.code(),
                stdout: String::new(),
                stderr: Some(if stderr.is_empty() {
                    format!("no credentials for {url}")
                } else {
                    stderr
                }),
            })
        }
    }
}

fn argv(args: &[&str]) -> Vec<String> {
    ["git"]
        .iter()
        .copied()
        .chain(STALL_CONFIG.iter().copied())
        .chain(args.iter().copied())
        .map(str::to_string)
        .collect()
}

fn spawn_error(args: &[&str], err: std::io::Error) -> GitError {
    GitError {
        argv: argv(args),
        code: None,
        stdout: String::new(),
        stderr: Some(err.to_string()),
    }
}

// In-flight git process groups, so cancellation can end a transfer and its
// ssh child instead of orphaning them.
static INFLIGHT: Mutex<Vec<i32>> = Mutex::new(Vec::new());
static INTERRUPTED: LazyLock<Arc<AtomicBool>> = LazyLock::new(|| Arc::new(AtomicBool::new(false)));

/// Route SIGINT through the interrupted flag: in-flight git calls kill their
/// transfers and fail, so cleanup paths run instead of the process dying
/// mid-write with the transfer orphaned.
pub fn install_interrupt_handler() {
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, INTERRUPTED.clone());
}

/// Kill every in-flight git call's process group (quit with a transfer running).
///
/// Only the calls running right now are killed; the interrupt flag stays
/// untouched so the process can keep using git — the TUI kills a stray
/// transfer on exit and then creates the context the user asked for.
pub fn kill_inflight() {
    for pgid in INFLIGHT.lock().expect("registry lock").iter() {
        unsafe {
            libc::killpg(*pgid, libc::SIGKILL);
        }
    }
}

fn drain(stream: Option<impl std::io::Read + Send + 'static>) -> impl FnOnce() -> String {
    let handle = stream.map(|mut stream| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stream.read_to_end(&mut buf);
            buf
        })
    });
    move || {
        handle
            .and_then(|handle| handle.join().ok())
            .map(|buf| String::from_utf8_lossy(&buf).into_owned())
            .unwrap_or_default()
    }
}

fn run_command(mut cmd: Command, args: &[&str], quiet: bool) -> Result<String, GitError> {
    use std::os::unix::process::CommandExt;
    use wait_timeout::ChildExt;

    cmd.stdout(Stdio::piped());
    if quiet {
        cmd.stderr(Stdio::piped());
    }
    // Own process group, so cancellation can kill git and its ssh child
    // together, and a terminal SIGINT reaches this process alone.
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|err| spawn_error(args, err))?;
    let pgid = child.id() as i32;
    INFLIGHT.lock().expect("registry lock").push(pgid);
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let mut killed = false;
    let status = loop {
        if INTERRUPTED.load(Ordering::SeqCst) && !killed {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
            killed = true;
        }
        match child.wait_timeout(std::time::Duration::from_millis(50)) {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => continue,
            Err(err) => break Err(err),
        }
    };
    INFLIGHT
        .lock()
        .expect("registry lock")
        .retain(|p| *p != pgid);
    let status = status.map_err(|err| spawn_error(args, err))?;
    let stdout = stdout().trim().to_string();
    if !status.success() {
        return Err(GitError {
            argv: argv(args),
            code: status.code(),
            stdout,
            stderr: quiet.then(stderr),
        });
    }
    Ok(stdout)
}

/// Run git, letting stderr (progress, errors) stream to the terminal.
///
/// Every call gets the timeouts, not just the ones that reach a remote: they
/// are inert for local work, and marking each remote call by hand is a thing
/// to get wrong.
pub fn git(args: &[&str], cwd: Option<&Path>) -> Result<String, GitError> {
    run_command(command(args, cwd), args, false)
}

/// Whether git accepts `name` as a branch name.
pub fn is_branch_name(name: &str) -> bool {
    command(&["check-ref-format", &format!("refs/heads/{name}")], None)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// The first line git prints in `cwd`, or None if it fails, prints
/// nothing or takes longer than `timeout`. For displays that must stay
/// quick and quiet.
pub fn first_line(args: &[&str], cwd: &Path, timeout: std::time::Duration) -> Option<String> {
    crate::proc::first_line(command(args, Some(cwd)), timeout)
}

/// The URL of `origin` as the config file of the bare repo `git_dir` states
/// it. None unless it is a plain value: one that git writes without quoting
/// or escaping, in a section spelled the way git spells it.
pub fn configured_origin(git_dir: &Path) -> Option<String> {
    let config = std::fs::read_to_string(git_dir.join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
        } else if in_origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            let value = value.trim();
            let plain = !value.is_empty() && !value.contains(['"', '\\', '#', ';']);
            return plain.then(|| value.to_string());
        }
    }
    None
}

/// Like `git`, but quiet: stderr is captured into the error rather than
/// streamed, for callers that are UIs which must not be written over.
pub fn git_quiet(args: &[&str], cwd: Option<&Path>) -> Result<String, GitError> {
    run_command(command(args, cwd), args, true)
}

/// Repos for tests.
#[cfg(test)]
pub mod fixtures {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Mutex, OnceLock};

    use super::git_quiet;
    use crate::proc::{EnvGuard, fake_cli};

    /// Run git, panicking on failure.
    pub fn git(args: &[&str], cwd: &Path) -> String {
        git_quiet(args, Some(cwd)).expect("fixture git call succeeds")
    }

    pub fn commit_file(repo: &Path, name: &str, content: &str) {
        std::fs::write(repo.join(name), content).unwrap();
        git(&["add", name], repo);
        git(&["commit", "-m", &format!("add {name}")], repo);
    }

    /// Copy the directory `from` to the new directory `to`.
    pub fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// A local repo `<root>/<name>` standing in for a remote origin.
    pub fn make_origin(root: &Path, name: &str, empty: bool) -> PathBuf {
        // Copying a repo made once is much cheaper than the git calls that
        // make one.
        static TEMPLATE: OnceLock<tempfile::TempDir> = OnceLock::new();
        let path = root.join(name);
        if empty {
            std::fs::create_dir(&path).unwrap();
            git(&["init"], &path);
            return path;
        }
        let template = TEMPLATE.get_or_init(|| {
            let dir = tempfile::tempdir().expect("create origin template dir");
            let repo = dir.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            git(&["init"], &repo);
            commit_file(&repo, "README.md", "hello\n");
            dir
        });
        copy_dir(&template.path().join("repo"), &path);
        path
    }

    /// `make_origin` with the name "origin" and one commit.
    pub fn origin_repo(root: &Path) -> PathBuf {
        make_origin(root, "origin", false)
    }

    /// A git whose https clones demand a password (git's terminal-prompt
    /// failure), then clone `origin` in the URL's place once one is given.
    /// Everything else runs the real git. The stub is stored under `root`.
    pub fn https_git(root: &Path, origin: &Path) -> EnvGuard {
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
        fake_cli(root, "git", &script)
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
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::fixtures::{git as fixture_git, origin_repo};
    use super::*;
    use crate::config::fixtures::test_env;

    fn env_of(cmd: &Command, key: &str) -> Option<String> {
        cmd.get_envs()
            .find(|(k, _)| *k == OsStr::new(key))
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn calls_cap_stalled_transfers() {
        let cmd = command_with(&["fetch", "origin"], None, false, false);

        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args[..2],
            [OsStr::new("-c"), OsStr::new("http.lowSpeedLimit=1000")]
        );
        assert!(
            env_of(&cmd, "GIT_SSH_COMMAND")
                .unwrap()
                .contains("ServerAliveInterval")
        );
        assert_eq!(env_of(&cmd, "GIT_TERMINAL_PROMPT").unwrap(), "0");
    }

    #[test]
    fn a_configured_ssh_command_wins() {
        let cmd = command_with(&["fetch", "origin"], None, true, true);

        assert_eq!(env_of(&cmd, "GIT_SSH_COMMAND"), None);
        assert_eq!(env_of(&cmd, "GIT_TERMINAL_PROMPT"), None);
    }

    #[test]
    fn fill_credentials_takes_what_git_prompts_for() {
        // The prompt lands in askpass, which reports the field it was asked for.
        let env = test_env();
        let askpass = env.root().join("askpass");
        std::fs::write(
            &askpass,
            "#!/bin/sh\ncase \"$1\" in Username*) echo alice;; *) echo 's3cret';; esac\n",
        )
        .unwrap();
        std::fs::set_permissions(
            &askpass,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let _askpass = crate::proc::push_env("GIT_ASKPASS", &askpass.to_string_lossy());

        assert_eq!(
            fill_credentials("https://example.com/proj").unwrap(),
            ("alice".to_string(), "s3cret".to_string())
        );
        assert_eq!(
            fill_credentials("https://git@example.com/proj").unwrap(),
            ("git".to_string(), "s3cret".to_string())
        );
    }

    #[test]
    fn fill_credentials_fails_without_a_prompt() {
        let _prompt = crate::proc::push_env("GIT_TERMINAL_PROMPT", "0");
        let _askpass = crate::proc::push_env("GIT_ASKPASS", "");

        let err = fill_credentials("https://example.com/proj").expect_err("nothing to fill from");

        assert!(err.to_string().contains("terminal prompts disabled"));
    }

    #[test]
    fn the_stall_config_reaches_git() {
        // Unmocked: proves the -c options sit where git accepts them.
        let env = test_env();
        let origin = origin_repo(env.root());

        assert_eq!(
            git(&["config", "--get", "http.lowSpeedLimit"], Some(&origin)).unwrap(),
            "1000"
        );
    }

    #[test]
    fn git_still_reports_failure() {
        let env = test_env();
        let origin = origin_repo(env.root());

        // Quiet here: streaming would print git's error over the test output.
        assert!(git_quiet(&["rev-parse", "--verify", "no-such-ref"], Some(&origin)).is_err());
    }

    #[test]
    fn git_quiet_returns_output_and_reports_failure() {
        let env = test_env();
        let origin = origin_repo(env.root());

        assert_eq!(
            git_quiet(&["rev-parse", "--abbrev-ref", "HEAD"], Some(&origin)).unwrap(),
            "main"
        );

        let err = git_quiet(&["rev-parse", "--verify", "no-such-ref"], Some(&origin))
            .expect_err("bad ref must fail");
        assert!(err.stderr.as_deref().unwrap().contains("fatal"));
        assert!(
            err.to_string().contains("fatal"),
            "the message must carry git's stderr"
        );
    }

    #[test]
    fn calls_survive_a_deleted_working_directory() {
        // Sitting in a deleted directory (e.g. a removed context) must not
        // break git. The library never depends on the process cwd (every
        // call passes one, or defaults to /), so a doomed cwd is simulated
        // per call rather than by moving the whole test process there.
        let env = test_env();
        let origin = origin_repo(env.root());

        let clone = env.root().join("clone");
        git_quiet(
            &["clone", &origin.to_string_lossy(), &clone.to_string_lossy()],
            None,
        )
        .unwrap();

        assert_eq!(
            git_quiet(&["rev-parse", "--abbrev-ref", "HEAD"], Some(&clone)).unwrap(),
            "main"
        );
    }

    #[test]
    fn fixture_git_commits_with_the_isolated_identity() {
        let env = test_env();
        let origin = origin_repo(env.root());

        assert_eq!(fixture_git(&["log", "-1", "--format=%an"], &origin), "Test");
    }

    #[test]
    fn configured_origin_reads_a_plain_url_of_origin_only() {
        let dir = tempfile::tempdir().unwrap();
        let write = |config: &str| std::fs::write(dir.path().join("config"), config).unwrap();

        write(
            "[core]\n\tbare = true\n[remote \"fork\"]\n\turl = wrong\n\
             [remote \"origin\"]\n\tfetch = +refs/*:refs/*\n\turl = git@host:a/b.git\n",
        );
        assert_eq!(
            configured_origin(dir.path()).as_deref(),
            Some("git@host:a/b.git")
        );

        for unreadable in [
            "[remote \"origin\"]\n\turl = \"/tmp/a#b\"\n",
            "[remote \"origin\"]\n\turl = x # note\n",
            "[Remote \"origin\"]\n\turl = x\n",
        ] {
            write(unreadable);
            assert_eq!(configured_origin(dir.path()), None, "{unreadable}");
        }
        assert_eq!(configured_origin(&dir.path().join("missing")), None);
    }
}
