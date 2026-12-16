//! Run pane commands through the user's interactive shell.
//!
//! Multiplexers exec a pane's command directly, bypassing the shell, so
//! prompt-hook environment loaders (direnv, mise, ...) never run for the
//! pane. via_shell defers each command to a launcher script instead: the
//! user's shell starts interactively with the script as stdin, sources its
//! rc files and fires its prompt hooks, and only then reads the script's
//! single line, which execs the command with stdin re-pointed at the
//! pane's tty.

use std::path::Path;

use crate::multiplexer::{Pane, Panes, Split};
use crate::proc::quote;

// XXX Assumes $SHELL is a POSIX-family shell that runs its prompt hooks
// before the first read from a non-tty stdin (holds for zsh and bash;
// fish untested, non-POSIX shells would break).
const LAUNCHER_HEAD: &str = r#"#!/bin/sh
shell="${SHELL:-/bin/sh}"
case "${shell##*/}" in
    zsh)
        # zsh's line editor reads the tty directly, ignoring a non-tty
        # stdin; +o zle makes zsh read the heredoc.
        set -- -i +o zle
        ;;
    *)
        set -- -i
        ;;
esac
# Hand the pane tty down on fd 9 rather than reopening /dev/tty: macOS
# kqueue cannot watch the /dev/tty alias, leaving kqueue-polling TUIs
# (anything on Node) deaf to input.
exec "$shell" "$@" 9<&0 <<'CTX_PANE_COMMAND'
"#;

fn launcher(command: &str, path: &Path) -> std::io::Result<String> {
    std::fs::write(
        path,
        format!("{LAUNCHER_HEAD}exec {command} <&9 9<&-\nCTX_PANE_COMMAND\n"),
    )?;
    Ok(format!("sh {}", quote(&path.to_string_lossy())))
}

/// Defer each command pane to a launcher run by the user's shell. The
/// launchers are written to `dir`, replacing those of an earlier call.
pub fn via_shell(panes: &Panes, dir: &Path) -> std::io::Result<Panes> {
    std::fs::create_dir_all(dir)?;
    wrap(panes, dir, &mut 0)
}

fn wrap(node: &Panes, dir: &Path, count: &mut usize) -> std::io::Result<Panes> {
    Ok(match node {
        Panes::Pane(pane) => match &pane.command {
            None => node.clone(),
            Some(command) => {
                *count += 1;
                Panes::Pane(Pane {
                    command: Some(launcher(command, &dir.join(format!("pane-{count}.sh")))?),
                    focus: pane.focus,
                })
            }
        },
        Panes::Split(split) => Panes::Split(Split {
            direction: split.direction,
            panes: split
                .panes
                .iter()
                .map(|pane| wrap(pane, dir, count))
                .collect::<Result<_, _>>()?,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::SplitDirection;

    fn script(node: &Panes) -> String {
        let Panes::Pane(pane) = node else {
            panic!("expected a pane")
        };
        let command = pane.command.as_deref().expect("pane has a command");
        let argv = shlex::split(command).expect("command parses");
        assert_eq!(argv[0], "sh");
        std::fs::read_to_string(&argv[1]).expect("launcher script exists")
    }

    fn command_pane(command: &str) -> Panes {
        Panes::Pane(Pane {
            command: Some(command.to_string()),
            ..Pane::default()
        })
    }

    #[test]
    fn leaves_plain_shell_panes_alone() {
        let dir = tempfile::tempdir().unwrap();
        let pane = Panes::Pane(Pane {
            focus: true,
            ..Pane::default()
        });
        assert_eq!(via_shell(&pane, dir.path()).unwrap(), pane);
    }

    #[test]
    fn defers_the_command_to_a_launcher_script() {
        let dir = tempfile::tempdir().unwrap();
        let pane = Panes::Pane(Pane {
            command: Some("nvim -R file.txt".to_string()),
            focus: true,
        });

        let wrapped = via_shell(&pane, dir.path()).unwrap();

        let Panes::Pane(ref inner) = wrapped else {
            panic!("expected a pane")
        };
        assert!(inner.focus);
        let script = script(&wrapped);
        assert!(script.contains("exec nvim -R file.txt <&9 9<&-"));
        assert!(script.contains(r#""$shell" "$@""#));
    }

    #[test]
    fn starts_the_shell_interactively() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            script(&via_shell(&command_pane("htop"), dir.path()).unwrap()).contains("set -- -i")
        );
    }

    #[test]
    fn recurses_into_splits() {
        let dir = tempfile::tempdir().unwrap();
        let split = Panes::Split(Split {
            direction: SplitDirection::Row,
            panes: vec![command_pane("nvim"), Panes::Pane(Pane::default())],
        });

        let wrapped = via_shell(&split, dir.path()).unwrap();

        let Panes::Split(split) = wrapped else {
            panic!("expected a split")
        };
        let Panes::Pane(first) = &split.panes[0] else {
            panic!("expected a pane")
        };
        assert!(first.command.as_deref().unwrap().starts_with("sh "));
        assert_eq!(split.panes[1], Panes::Pane(Pane::default()));
    }

    #[test]
    fn each_pane_gets_its_own_script() {
        let dir = tempfile::tempdir().unwrap();
        let split = Panes::Split(Split {
            direction: SplitDirection::Row,
            panes: vec![command_pane("nvim"), command_pane("htop")],
        });

        let Panes::Split(wrapped) = via_shell(&split, dir.path()).unwrap() else {
            panic!("expected a split")
        };

        assert!(script(&wrapped.panes[0]).contains("exec nvim "));
        assert!(script(&wrapped.panes[1]).contains("exec htop "));
    }

    #[test]
    fn a_later_call_replaces_the_scripts_of_an_earlier_one() {
        let dir = tempfile::tempdir().unwrap();

        via_shell(&command_pane("nvim"), dir.path()).unwrap();
        via_shell(&command_pane("htop"), dir.path()).unwrap();

        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
