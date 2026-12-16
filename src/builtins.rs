//! Pane builtins: named panes whose commands ctx composes itself.
//!
//! A builtin stands in for a pane's command string, letting ctx adapt the
//! invocation to the occasion. Each implementation's specifics live here,
//! behind the builtin's name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::contexts::Context;
use crate::layout::{Node, Pane, PaneBuiltin, Split};
use crate::shellrun::quote;

// The agent starts in the context's directory, the parent of the checkouts.
// Each checkout is passed as an additional directory. This variable makes
// Claude Code load the instruction files of additional directories too.
const CLAUDE_ENV: &str = "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1";

fn claude(args: Option<&str>, launch: Launch, ctx: &Context) -> String {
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
    if !ctx.checkouts.is_empty() {
        command.push_str(" --add-dir");
        for checkout in &ctx.checkouts {
            command = format!("{command} {}", quote(&checkout.path.to_string_lossy()));
        }
    }
    // Claude Code sources this file before each shell command it runs.
    let env_file = quote(&crate::envfile::context_file(&ctx.path).to_string_lossy());
    // Pre-trust the directories so the session doesn't stop at a trust dialog.
    // Run through `sh` so the composed line parses the same everywhere: the
    // shell that ends up reading it may not speak POSIX quoting (fish).
    format!(
        "sh -c {}",
        quote(&format!(
            "ctx builtin claude trust; {CLAUDE_ENV} CLAUDE_ENV_FILE={env_file} exec {command}"
        ))
    )
}

/// How the builtin panes of a new session start.
#[derive(Debug, Clone, Copy)]
pub enum Launch<'a> {
    /// The context is new. The values are the user's key=value data for
    /// the builtins.
    Fresh(&'a HashMap<String, String>),
    /// The context had a session before. Builtins continue where they
    /// stopped.
    Resume,
}

/// Builtins store per-directory state outside the directory, keyed by its
/// path. Move that state after the directory moved from `from` to `to`.
///
/// XXX: Remove in 4.0, with the migration. Nothing else moves a directory.
pub fn directory_moved(from: &Path, to: &Path) {
    crate::claude_transcripts::relocate(from, to);
}

/// Prepare checkouts that were added to a running context for a builtin.
/// The builtin's own startup step has already run in that session.
pub fn checkouts_added(builtin: PaneBuiltin, checkouts: &[PathBuf]) {
    if builtin == PaneBuiltin::Claude {
        // Without this, Claude shows a trust dialog when it is given the directory.
        let resolved: Vec<PathBuf> = checkouts
            .iter()
            .map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone()))
            .collect();
        crate::claude_trust::trust(&resolved);
    }
}

/// The command a builtin pane runs in the session of `ctx`.
pub fn builtin_command(
    builtin: PaneBuiltin,
    args: Option<&str>,
    launch: Launch,
    ctx: &Context,
) -> String {
    match builtin {
        PaneBuiltin::Claude => claude(args, launch, ctx),
    }
}

/// Replace builtin and repo-scoped panes with plain command panes for
/// the session of `ctx`.
pub fn resolve_layout(node: &Node, launch: Launch, ctx: &Context) -> Node {
    match node {
        Node::Pane(pane) => {
            let command = match (&pane.builtin, &pane.command) {
                (Some(builtin), _) => builtin_command(*builtin, pane.args.as_deref(), launch, ctx),
                // The pane runs the picker, and the picker runs the command.
                (None, Some(command)) if pane.repo_scoped => {
                    format!("ctx internal in-repo -- {command}")
                }
                _ => return node.clone(),
            };
            Node::Pane(Pane {
                command: Some(command),
                focus: pane.focus,
                ..Pane::default()
            })
        }
        Node::Split(split) => Node::Split(Split {
            direction: split.direction,
            panes: split
                .panes
                .iter()
                .map(|pane| resolve_layout(pane, launch, ctx))
                .collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::SplitDirection;

    fn pane(command: &str) -> Node {
        Node::Pane(Pane {
            command: Some(command.to_string()),
            ..Pane::default()
        })
    }

    const LAUNCH: &str = "ctx builtin claude trust; \
        CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1 CLAUDE_ENV_FILE=/w/feat/.ctx/env.sh \
        exec claude";

    fn focused_pane(command: &str) -> Node {
        Node::Pane(Pane {
            command: Some(command.to_string()),
            focus: true,
            ..Pane::default()
        })
    }

    fn builtin_pane(builtin: &str, args: Option<&str>, focus: bool) -> Node {
        Node::Pane(Pane {
            builtin: PaneBuiltin::parse(builtin),
            args: args.map(str::to_string),
            focus,
            ..Pane::default()
        })
    }

    /// A context with one checkout per repo.
    fn ctx(repos: &[&str]) -> Context {
        let path = std::path::PathBuf::from("/w/feat");
        Context {
            name: "feat".to_string(),
            checkouts: repos
                .iter()
                .map(|repo| crate::contexts::Checkout {
                    repo: repo.to_string(),
                    path: path.join(repo),
                })
                .collect(),
            path,
        }
    }

    fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn resolve_claude_passes_the_prompt_as_one_word() {
        let node = resolve_layout(
            &builtin_pane("claude", None, true),
            Launch::Fresh(&values(&[("prompt", "explore the bug")])),
            &ctx(&[]),
        );

        let quoted_prompt = r#"'"'"'explore the bug'"'"'"#;
        assert_eq!(
            node,
            focused_pane(&format!("sh -c '{LAUNCH} {quoted_prompt}'"))
        );
    }

    #[test]
    fn resolve_claude_without_a_prompt() {
        let node = resolve_layout(
            &builtin_pane("claude", None, false),
            Launch::Fresh(&values(&[])),
            &ctx(&[]),
        );

        assert_eq!(node, pane(&format!("sh -c '{LAUNCH}'")));
    }

    #[test]
    fn resolve_claude_keeps_extra_args() {
        let node = resolve_layout(
            &builtin_pane("claude", Some("--model opus"), false),
            Launch::Fresh(&values(&[])),
            &ctx(&[]),
        );

        assert_eq!(node, pane(&format!("sh -c '{LAUNCH} --model opus'")));
    }

    #[test]
    fn resolve_claude_on_a_recreated_session_resumes() {
        let node = resolve_layout(
            &builtin_pane("claude", None, false),
            Launch::Resume,
            &ctx(&[]),
        );

        assert_eq!(node, pane(&format!("sh -c '{LAUNCH} --continue'")));
    }

    #[test]
    fn resolve_claude_on_a_recreated_session_keeps_extra_args() {
        let node = resolve_layout(
            &builtin_pane("claude", Some("--model opus"), false),
            Launch::Resume,
            &ctx(&[]),
        );

        assert_eq!(
            node,
            pane(&format!("sh -c '{LAUNCH} --model opus --continue'"))
        );
    }

    #[test]
    fn resolve_claude_hands_over_every_checkout_after_the_prompt() {
        let node = resolve_layout(
            &builtin_pane("claude", None, false),
            Launch::Fresh(&values(&[("prompt", "go")])),
            &ctx(&["api", "web"]),
        );

        assert_eq!(
            node,
            pane(&format!(
                "sh -c '{LAUNCH} go --add-dir /w/feat/api /w/feat/web'"
            ))
        );
    }

    #[test]
    fn resolve_claude_on_a_recreated_session_hands_over_every_checkout() {
        let node = resolve_layout(
            &builtin_pane("claude", None, false),
            Launch::Resume,
            &ctx(&["api"]),
        );

        assert_eq!(
            node,
            pane(&format!(
                "sh -c '{LAUNCH} --continue --add-dir /w/feat/api'"
            ))
        );
    }

    #[test]
    fn resolve_puts_the_picker_before_a_repo_scoped_command() {
        let node = Node::Pane(Pane {
            command: Some("lazygit --debug".to_string()),
            repo_scoped: true,
            focus: true,
            ..Pane::default()
        });

        let resolved = resolve_layout(&node, Launch::Resume, &ctx(&["api"]));

        assert_eq!(
            resolved,
            focused_pane("ctx internal in-repo -- lazygit --debug")
        );
    }

    #[test]
    fn resolve_leaves_command_panes_alone() {
        let node = Node::Split(Split {
            direction: SplitDirection::Column,
            panes: vec![pane("nvim"), builtin_pane("claude", None, false)],
        });

        let resolved = resolve_layout(&node, Launch::Fresh(&values(&[("prompt", "x")])), &ctx(&[]));

        assert_eq!(
            resolved,
            Node::Split(Split {
                direction: SplitDirection::Column,
                panes: vec![pane("nvim"), pane(&format!("sh -c '{LAUNCH} x'"))],
            })
        );
    }
}
