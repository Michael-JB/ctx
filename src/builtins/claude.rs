//! The `claude` builtin: Claude Code in a pane.

mod hook;
mod transcripts;
mod trust;

use std::path::{Path, PathBuf};

use super::{Builtin, Call, Launch, Place};
use crate::proc::quote;

// Claude starts in the context's directory, the parent of the checkouts.
// Each checkout is passed as an additional directory. This variable makes
// Claude Code load the instruction files of additional directories too.
const CLAUDE_ENV: &str = "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1";

pub struct Claude;

impl Builtin for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn keys(&self) -> &'static [&'static str] {
        &["prompt"]
    }

    fn command(&self, args: Option<&str>, launch: Launch, place: &Place) -> String {
        let mut command = String::from("claude");
        if let Some(args) = args
            && !args.is_empty()
        {
            command = format!("{command} {args}");
        }
        match launch {
            // The directory's last conversation.
            Launch::Resume => command.push_str(" --continue"),
            Launch::Fresh(values) => {
                if let Some(prompt) = values.get("prompt") {
                    command = format!("{command} {}", quote(prompt));
                }
            }
        }
        // Last: the flag takes every word after it.
        if !place.checkouts.is_empty() {
            command.push_str(" --add-dir");
            for checkout in &place.checkouts {
                command = format!("{command} {}", quote(&checkout.to_string_lossy()));
            }
        }
        // Claude Code sources this file before each shell command it runs.
        let env_file = quote(&place.env_file.to_string_lossy());
        // Pre-trust the directories so the session doesn't stop at a trust dialog.
        // Run through `sh` so the composed line parses the same everywhere: the
        // shell that ends up reading it may not speak POSIX quoting (fish).
        format!(
            "sh -c {}",
            quote(&format!(
                "{}; {CLAUDE_ENV} CLAUDE_ENV_FILE={env_file} exec {command}",
                super::own_command(self.name(), "trust")
            ))
        )
    }

    fn checkouts_added(&self, checkouts: &[PathBuf]) {
        // Without this, Claude shows a trust dialog when it is given the directory.
        let resolved: Vec<PathBuf> = checkouts
            .iter()
            .map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone()))
            .collect();
        trust::trust(&resolved);
    }

    fn run(&self, call: Call) -> Result<(), String> {
        match call.args.first().map(String::as_str) {
            // Claude Code's hooks call this with a hook event on stdin.
            Some("status-hook") => {
                let mut raw = String::new();
                call.input
                    .read_to_string(&mut raw)
                    .map_err(|err| err.to_string())?;
                match hook::update(&raw) {
                    Some(hook::Update::Set(state)) => (call.set_status)(Some(state)),
                    Some(hook::Update::Clear) => (call.set_status)(None),
                    None => {}
                }
                Ok(())
            }
            // The pane's command calls this before it starts Claude Code,
            // which then skips its trust dialogs.
            Some("trust") => {
                let dirs = match call.place {
                    Some(place) => std::iter::once(place.dir.clone())
                        .chain(place.checkouts.iter().cloned())
                        .collect(),
                    None => vec![call.cwd.to_path_buf()],
                };
                trust::trust(&dirs);
                Ok(())
            }
            _ => Err("usage: ctx builtin claude <status-hook|trust>".to_string()),
        }
    }

    fn directory_moved(&self, from: &Path, to: &Path) {
        transcripts::relocate(from, to);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const LAUNCH: &str = "ctx builtin claude trust; \
        CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1 CLAUDE_ENV_FILE=/w/feat/.ctx/env.sh \
        exec claude";

    /// A context directory with one checkout per repo.
    fn place(repos: &[&str]) -> Place {
        let dir = PathBuf::from("/w/feat");
        Place {
            checkouts: repos.iter().map(|repo| dir.join(repo)).collect(),
            env_file: dir.join(".ctx/env.sh"),
            dir,
        }
    }

    fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn passes_the_prompt_as_one_word() {
        let command = Claude.command(
            None,
            Launch::Fresh(&values(&[("prompt", "explore the bug")])),
            &place(&[]),
        );

        let quoted_prompt = r#"'"'"'explore the bug'"'"'"#;
        assert_eq!(command, format!("sh -c '{LAUNCH} {quoted_prompt}'"));
    }

    #[test]
    fn without_a_prompt() {
        let command = Claude.command(None, Launch::Fresh(&values(&[])), &place(&[]));

        assert_eq!(command, format!("sh -c '{LAUNCH}'"));
    }

    #[test]
    fn keeps_extra_args() {
        let command = Claude.command(
            Some("--model opus"),
            Launch::Fresh(&values(&[])),
            &place(&[]),
        );

        assert_eq!(command, format!("sh -c '{LAUNCH} --model opus'"));
    }

    #[test]
    fn on_a_recreated_session_resumes() {
        let command = Claude.command(None, Launch::Resume, &place(&[]));

        assert_eq!(command, format!("sh -c '{LAUNCH} --continue'"));
    }

    #[test]
    fn on_a_recreated_session_keeps_extra_args() {
        let command = Claude.command(Some("--model opus"), Launch::Resume, &place(&[]));

        assert_eq!(command, format!("sh -c '{LAUNCH} --model opus --continue'"));
    }

    #[test]
    fn hands_over_every_checkout_after_the_prompt() {
        let command = Claude.command(
            None,
            Launch::Fresh(&values(&[("prompt", "go")])),
            &place(&["api", "web"]),
        );

        assert_eq!(
            command,
            format!("sh -c '{LAUNCH} go --add-dir /w/feat/api /w/feat/web'")
        );
    }

    #[test]
    fn on_a_recreated_session_hands_over_every_checkout() {
        let command = Claude.command(None, Launch::Resume, &place(&["api"]));

        assert_eq!(
            command,
            format!("sh -c '{LAUNCH} --continue --add-dir /w/feat/api'")
        );
    }

    fn run(args: &[&str], place: Option<&Place>, input: &str) -> Vec<Option<String>> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let statuses = std::cell::RefCell::new(Vec::new());
        Claude
            .run(Call {
                args: &args,
                cwd: Path::new("/elsewhere"),
                place,
                input: &mut input.as_bytes(),
                set_status: &|state| statuses.borrow_mut().push(state.map(str::to_string)),
            })
            .unwrap();
        statuses.into_inner()
    }

    #[test]
    fn status_hook_reports_the_state_of_the_event_on_stdin() {
        assert_eq!(
            run(&["status-hook"], None, r#"{"hook_event_name": "Stop"}"#),
            [Some("idle".to_string())]
        );
        assert_eq!(
            run(
                &["status-hook"],
                None,
                r#"{"hook_event_name": "SessionEnd"}"#
            ),
            [None]
        );
        assert_eq!(run(&["status-hook"], None, "not json"), []);
    }

    #[test]
    fn trust_records_the_context_s_directory_and_checkouts() {
        let dir = tempfile::tempdir().unwrap();
        let _config_dir = crate::proc::push_env("CLAUDE_CONFIG_DIR", &dir.path().to_string_lossy());

        run(&["trust"], Some(&place(&["api"])), "");

        let config = std::fs::read_to_string(dir.path().join(".claude.json")).unwrap();
        assert!(config.contains("\"/w/feat\"") && config.contains("\"/w/feat/api\""));
        assert!(!config.contains("/elsewhere"));
    }

    #[test]
    fn trust_outside_a_context_records_the_current_directory() {
        let dir = tempfile::tempdir().unwrap();
        let _config_dir = crate::proc::push_env("CLAUDE_CONFIG_DIR", &dir.path().to_string_lossy());

        run(&["trust"], None, "");

        let config = std::fs::read_to_string(dir.path().join(".claude.json")).unwrap();
        assert!(config.contains("\"/elsewhere\""));
    }

    #[test]
    fn an_unknown_command_is_an_error() {
        let result = Claude.run(Call {
            args: &["nope".to_string()],
            cwd: Path::new("/"),
            place: None,
            input: &mut "".as_bytes(),
            set_status: &|_| {},
        });

        assert!(result.is_err());
    }
}
