use std::path::Path;
use std::process::Stdio;

use super::session_name;
use crate::multiplexer::{Multiplexer, MultiplexerError, Session};
use crate::multiplexer::{Pane, Panes, SplitDirection};
use crate::proc::{env_truthy, new_command};
use crate::shellrun::via_shell;

/// A failed tmux call, kept structured so its error text can be matched
/// on before it is folded into a message.
#[derive(Debug)]
struct CmdError {
    argv: Vec<String>,
    stderr: String,
}

impl From<CmdError> for MultiplexerError {
    fn from(err: CmdError) -> MultiplexerError {
        let detail = err.stderr.trim();
        let message = format!("command failed ({})", err.argv.join(" "));
        MultiplexerError(if detail.is_empty() {
            message
        } else {
            format!("{message}: {detail}")
        })
    }
}

fn tmux(args: &[&str]) -> Result<String, CmdError> {
    let argv = || {
        ["tmux"]
            .iter()
            .copied()
            .chain(args.iter().copied())
            .map(str::to_string)
            .collect()
    };
    let output = new_command("tmux")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| CmdError {
            argv: argv(),
            stderr: err.to_string(),
        })?;
    if !output.status.success() {
        return Err(CmdError {
            argv: argv(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The leaf a split hands its original region to.
fn first_pane(node: &Panes) -> &Pane {
    match node {
        Panes::Pane(pane) => pane,
        Panes::Split(split) => first_pane(&split.panes[0]),
    }
}

/// Subdivide pane_id according to the layout, returning (pane_id, pane) leaves.
fn build<'a>(
    node: &'a Panes,
    pane_id: &str,
    cwd: &Path,
) -> Result<Vec<(String, &'a Pane)>, CmdError> {
    let split = match node {
        Panes::Pane(pane) => return Ok(vec![(pane_id.to_string(), pane)]),
        Panes::Split(split) => split,
    };
    let flag = match split.direction {
        SplitDirection::Row => "-h",
        SplitDirection::Column => "-v",
    };
    let cwd_str = cwd.to_string_lossy();
    let mut regions = vec![pane_id.to_string()];
    for child in &split.panes[1..] {
        let target = regions.last().expect("regions starts non-empty").clone();
        let mut args = vec![
            "split-window",
            flag,
            "-t",
            &target,
            "-c",
            &cwd_str,
            "-P",
            "-F",
            "#{pane_id}",
        ];
        let command = &first_pane(child).command;
        if let Some(command) = command {
            args.push(command);
        }
        regions.push(tmux(&args)?);
    }
    let mut leaves = Vec::new();
    for (child, region) in split.panes.iter().zip(&regions) {
        leaves.extend(build(child, region, cwd)?);
    }
    Ok(leaves)
}

fn create_session(
    session: &str,
    cwd: &Path,
    env: &[(String, String)],
    layout: &Panes,
) -> Result<(), MultiplexerError> {
    // Commands run as the panes' start commands: delivering them by typing
    // into a shell instead races its startup, and the kernel's canonical
    // line buffer truncates what arrives too early to 1024 bytes on macOS.
    let cwd_str = cwd.to_string_lossy();
    let env: Vec<String> = env
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let mut args = vec!["new-session", "-d"];
    for variable in &env {
        args.extend(["-e", variable]);
    }
    args.extend(["-s", session, "-c", &cwd_str, "-P", "-F", "#{pane_id}"]);
    let command = &first_pane(layout).command;
    if let Some(command) = command {
        args.push(command);
    }
    let built = tmux(&args).and_then(|first| build(layout, &first, cwd));
    let leaves = match built {
        Ok(leaves) => leaves,
        Err(err) => {
            let _ = tmux(&["kill-session", "-t", &format!("={session}")]);
            if err.stderr.contains("command too long") {
                return Err(MultiplexerError(
                    "a pane command exceeds tmux's ~16KB limit".to_string(),
                ));
            }
            return Err(err.into());
        }
    };
    let focused = leaves
        .iter()
        .find(|(_, pane)| pane.focus)
        .or_else(|| leaves.first())
        .map(|(pane_id, _)| pane_id.clone())
        .expect("a layout always has at least one pane");
    tmux(&["select-pane", "-t", &focused])?;
    Ok(())
}

pub struct TmuxMultiplexer;

impl Multiplexer for TmuxMultiplexer {
    fn can_open_in_place(&self) -> bool {
        // Inside tmux, open() switches the client and returns.
        env_truthy("TMUX")
    }

    fn exists(&self, key: &str) -> bool {
        new_command("tmux")
            .args(["has-session", "-t", &format!("={}", session_name(key))])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    fn is_current(&self, key: &str) -> bool {
        if !env_truthy("TMUX") {
            return false;
        }
        tmux(&["display-message", "-p", "#S"])
            .map(|session| session == session_name(key))
            .unwrap_or(false)
    }

    fn create(&self, session: &Session) -> Result<(), MultiplexerError> {
        if !self.exists(&session.key) {
            let layout = via_shell(&session.panes, &session.scratch)
                .map_err(|err| MultiplexerError(err.to_string()))?;
            create_session(
                &session_name(&session.key),
                &session.cwd,
                &session.env,
                &layout,
            )?;
        }
        Ok(())
    }

    fn open(&self, session: &Session) -> Result<(), MultiplexerError> {
        let name = session_name(&session.key);
        self.create(session)?;
        if env_truthy("TMUX") {
            tmux(&["switch-client", "-t", &format!("={name}")])?;
            Ok(())
        } else {
            use std::os::unix::process::CommandExt;

            let err = new_command("tmux")
                .args(["attach-session", "-t", &format!("={name}")])
                .exec();
            Err(MultiplexerError(format!("could not exec tmux: {err}")))
        }
    }

    fn kill(&self, key: &str) -> Result<(), MultiplexerError> {
        tmux(&["kill-session", "-t", &format!("={}", session_name(key))])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::fixtures::test_env;
    use crate::proc::fake_cli;
    use crate::proc::push_env;

    fn session(key: &str, layout: Panes) -> Session {
        Session {
            key: key.to_string(),
            cwd: PathBuf::from("/w").join(key),
            env: vec![("CTX_ENV".to_string(), format!("/w/{key}/.ctx/env.sh"))],
            panes: layout,
            scratch: tempfile::tempdir().unwrap().keep(),
        }
    }

    /// A tmux stub that logs every invocation (unit-separated args, one call
    /// per line) and answers -P queries with a fresh pane id.
    fn stub_tmux(
        env: &crate::config::fixtures::TestEnv,
        extra: &str,
    ) -> (PathBuf, crate::proc::EnvGuard) {
        let log = env.root().join("tmux.log");
        let script = format!(
            "{{ printf '%s\\037' \"$@\"; printf '\\n'; }} >> {log}\n{extra}\necho \"%$(grep -c '' {log})\"",
            log = log.display()
        );
        let guard = fake_cli(env.root(), "tmux", &script);
        (log, guard)
    }

    fn calls(log: &Path) -> Vec<Vec<String>> {
        let Ok(text) = std::fs::read_to_string(log) else {
            return Vec::new();
        };
        text.lines()
            .map(|line| {
                line.split('\x1f')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    }

    #[test]
    fn is_current_is_false_outside_tmux() {
        let _tmux_unset = push_env("TMUX", "");

        assert!(!TmuxMultiplexer.is_current("a"));
    }

    #[test]
    fn is_current_compares_the_attached_session() {
        let env = test_env();
        let _guard = fake_cli(env.root(), "tmux", "echo 'ctx--a'");
        let _tmux = push_env("TMUX", "/tmp/tmux-1/default,1,0");
        assert!(TmuxMultiplexer.is_current("a"));
        assert!(!TmuxMultiplexer.is_current("b"));
    }

    #[test]
    fn open_creates_a_missing_session_whose_panes_run_through_a_launcher() {
        let env = test_env();
        // has-session fails: the session does not exist yet.
        let (log, _guard) = stub_tmux(&env, "[ \"$1\" = has-session ] && exit 1");
        let _tmux = push_env("TMUX", "/tmp/tmux-1/default,1,0");
        let layout = Panes::Pane(Pane {
            command: Some("claude hi".to_string()),
            ..Pane::default()
        });

        TmuxMultiplexer.open(&session("a", layout)).unwrap();

        let new_sessions: Vec<_> = calls(&log)
            .into_iter()
            .filter(|call| call[0] == "new-session")
            .collect();
        assert_eq!(new_sessions.len(), 1);
        let launcher = shlex::split(new_sessions[0].last().unwrap()).unwrap();
        assert_eq!(launcher[0], "sh");
        let script = std::fs::read_to_string(&launcher[1]).unwrap();
        assert!(script.contains("exec claude hi <&9 9<&-"));
    }

    #[test]
    fn a_new_session_gets_its_variables() {
        let env = test_env();
        let (log, _guard) = stub_tmux(&env, "[ \"$1\" = has-session ] && exit 1");

        TmuxMultiplexer
            .create(&session("a", Panes::Pane(Pane::default())))
            .unwrap();

        let calls = calls(&log);
        let new_session = calls
            .iter()
            .find(|call| call[0] == "new-session")
            .expect("session created");
        let flag = new_session.iter().position(|arg| arg == "-e").unwrap();
        assert_eq!(new_session[flag + 1], "CTX_ENV=/w/a/.ctx/env.sh");
    }

    #[test]
    fn split_panes_start_their_own_commands() {
        let env = test_env();
        let (log, _guard) = stub_tmux(&env, "");
        let layout = Panes::Split(crate::multiplexer::Split {
            direction: SplitDirection::Row,
            panes: vec![
                Panes::Pane(Pane {
                    command: Some("nvim".to_string()),
                    ..Pane::default()
                }),
                Panes::Pane(Pane::default()),
                Panes::Pane(Pane {
                    command: Some("htop".to_string()),
                    ..Pane::default()
                }),
            ],
        });

        create_session("s", Path::new("/w"), &[], &layout).unwrap();

        let calls = calls(&log);
        let new_sessions: Vec<_> = calls.iter().filter(|c| c[0] == "new-session").collect();
        assert_eq!(new_sessions.len(), 1);
        assert_eq!(new_sessions[0].last().unwrap(), "nvim");
        let splits: Vec<_> = calls.iter().filter(|c| c[0] == "split-window").collect();
        assert_eq!(splits.len(), 2);
        assert_eq!(splits[0].last().unwrap(), "#{pane_id}");
        assert_eq!(splits[1].last().unwrap(), "htop");
    }

    #[test]
    fn reports_an_over_long_pane_command() {
        let env = test_env();
        let log = env.root().join("tmux.log");
        let script = format!(
            "{{ printf '%s\\037' \"$@\"; printf '\\n'; }} >> {log}\n\
             [ \"$1\" = new-session ] && {{ echo 'command too long' >&2; exit 1; }}\n\
             exit 0",
            log = log.display()
        );
        let _guard = fake_cli(env.root(), "tmux", &script);
        let layout = Panes::Pane(Pane {
            command: Some(format!("claude {}", "x".repeat(20_000))),
            ..Pane::default()
        });

        let err = create_session("s", Path::new("/w"), &[], &layout).expect_err("must fail");

        assert!(err.to_string().contains("16KB"));
        let kills: Vec<_> = calls(&log)
            .into_iter()
            .filter(|call| call[0] == "kill-session")
            .collect();
        assert_eq!(kills, vec![vec!["kill-session", "-t", "=s"]]);
    }

    #[test]
    fn create_does_not_attach() {
        let env = test_env();
        let (log, _guard) = stub_tmux(&env, "[ \"$1\" = has-session ] && exit 1");
        let _tmux = push_env("TMUX", "/tmp/tmux-1/default,1,0");

        TmuxMultiplexer
            .create(&session("a", Panes::Pane(Pane::default())))
            .unwrap();

        let calls = calls(&log);
        assert!(calls.iter().any(|call| call[0] == "new-session"));
        assert!(
            !calls
                .iter()
                .any(|call| call[0] == "switch-client" || call[0] == "attach-session")
        );
    }
}
