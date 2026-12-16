use std::collections::HashSet;

use toml::{Table, Value};

use crate::builtins::{self, Builtin, Launch, Place};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct LayoutError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    Row,    // panes side by side
    Column, // panes stacked
}

impl SplitDirection {
    const ALL: &[(&str, SplitDirection)] = &[
        ("row", SplitDirection::Row),
        ("column", SplitDirection::Column),
    ];

    fn parse(raw: &str) -> Option<SplitDirection> {
        Self::ALL
            .iter()
            .find(|(name, _)| *name == raw)
            .map(|(_, direction)| *direction)
    }

    fn names() -> String {
        Self::ALL
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pane {
    pub command: Option<String>, // None means a plain shell (unless a builtin is set)
    pub builtin: Option<&'static dyn Builtin>, // a builtin standing in for a command
    pub args: Option<String>,    // extra flags appended to a builtin's command
    // The pane's command runs in one checkout of the context at a time,
    // not in the context's directory.
    pub repo_scoped: bool,
    pub focus: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    pub direction: SplitDirection,
    pub panes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Pane(Pane),
    Split(Split),
}

pub fn default_layout() -> Node {
    Node::Pane(Pane::default())
}

pub fn parse_layout(data: &Table) -> Result<Node, LayoutError> {
    let node = parse_node(data)?;
    if count_focus(&node) > 1 {
        return Err(LayoutError("at most one pane may set focus".to_string()));
    }
    Ok(node)
}

fn unknown_keys(data: &Table, known: &[&str]) -> Option<String> {
    let mut unknown: Vec<&str> = data
        .keys()
        .map(String::as_str)
        .filter(|key| !known.contains(key))
        .collect();
    if unknown.is_empty() {
        return None;
    }
    unknown.sort_unstable();
    Some(unknown.join(", "))
}

/// A TOML value as the string Python's `str()` coercion would make of it.
pub(crate) fn coerce_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Python-style truthiness for TOML values.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Boolean(b) => *b,
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
        Value::Datetime(_) => true,
    }
}

fn parse_node(data: &Table) -> Result<Node, LayoutError> {
    if data.contains_key("split") {
        if let Some(unknown) = unknown_keys(data, &["split", "panes"]) {
            return Err(LayoutError(format!("unknown split key(s): {unknown}")));
        }
        let raw = coerce_string(&data["split"]);
        let Some(direction) = SplitDirection::parse(&raw) else {
            return Err(LayoutError(format!(
                "split must be one of {}, got '{raw}'",
                SplitDirection::names()
            )));
        };
        let panes = match data.get("panes") {
            Some(Value::Array(panes)) if !panes.is_empty() => panes,
            _ => {
                return Err(LayoutError(
                    "a split needs a non-empty 'panes' list".to_string(),
                ));
            }
        };
        let panes = panes
            .iter()
            .map(|pane| match pane {
                Value::Table(table) => parse_node(table),
                _ => Err(LayoutError(
                    "each entry in 'panes' must be a table".to_string(),
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(Node::Split(Split { direction, panes }));
    }
    if let Some(unknown) = unknown_keys(data, &["command", "builtin", "args", "scope", "focus"]) {
        return Err(LayoutError(format!("unknown pane key(s): {unknown}")));
    }
    if data.contains_key("command") && data.contains_key("builtin") {
        return Err(LayoutError(
            "a pane takes either a command or a builtin, not both".to_string(),
        ));
    }
    let builtin = match data.get("builtin").map(coerce_string) {
        None => None,
        Some(raw) => match builtins::find(&raw) {
            Some(builtin) => Some(builtin),
            None => {
                return Err(LayoutError(format!(
                    "unknown pane builtin '{raw}' (supported: {})",
                    builtins::names()
                )));
            }
        },
    };
    if data.contains_key("args") && !data.contains_key("builtin") {
        return Err(LayoutError("pane args require a builtin".to_string()));
    }
    let repo_scoped = match data.get("scope").map(coerce_string).as_deref() {
        None | Some("context") => false,
        Some("repo") => true,
        Some(other) => {
            return Err(LayoutError(format!(
                "scope must be one of context, repo, got '{other}'"
            )));
        }
    };
    if repo_scoped && !data.contains_key("command") {
        return Err(LayoutError(
            "a pane scoped to a repo needs a command".to_string(),
        ));
    }
    Ok(Node::Pane(Pane {
        command: data.get("command").map(coerce_string),
        builtin,
        args: data.get("args").map(coerce_string),
        repo_scoped,
        focus: data.get("focus").is_some_and(truthy),
    }))
}

fn count_focus(node: &Node) -> usize {
    match node {
        Node::Pane(pane) => pane.focus as usize,
        Node::Split(split) => split.panes.iter().map(count_focus).sum(),
    }
}

/// All creation-time value keys the layout's builtin panes consume.
pub fn accepted_keys(node: &Node) -> HashSet<&'static str> {
    match node {
        Node::Pane(pane) => match &pane.builtin {
            Some(builtin) => builtin.keys().iter().copied().collect(),
            None => HashSet::new(),
        },
        Node::Split(split) => split.panes.iter().flat_map(accepted_keys).collect(),
    }
}

/// The builtins the layout's panes use.
pub fn builtins_used(node: &Node) -> Vec<&'static dyn Builtin> {
    let mut used: Vec<&'static dyn Builtin> = Vec::new();
    let mut panes = vec![node];
    while let Some(node) = panes.pop() {
        match node {
            Node::Pane(pane) => {
                if let Some(builtin) = pane.builtin
                    && !used.contains(&builtin)
                {
                    used.push(builtin);
                }
            }
            Node::Split(split) => panes.extend(&split.panes),
        }
    }
    used
}

/// Replace builtin and repo-scoped panes with plain command panes for
/// a session in `place`.
pub fn resolve_layout(node: &Node, launch: Launch, place: &Place) -> Node {
    match node {
        Node::Pane(pane) => {
            let command = match (&pane.builtin, &pane.command) {
                (Some(builtin), _) => builtin.command(pane.args.as_deref(), launch, place),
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
                .map(|pane| resolve_layout(pane, launch, place))
                .collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;

    fn parse(text: &str) -> Result<Node, LayoutError> {
        let table: Table = toml::from_str(text).expect("valid TOML");
        parse_layout(&table)
    }

    fn pane(command: &str) -> Node {
        Node::Pane(Pane {
            command: Some(command.to_string()),
            ..Pane::default()
        })
    }

    fn err(text: &str) -> String {
        parse(text).expect_err("layout must be rejected").0
    }

    #[test]
    fn empty_pane_gives_defaults() {
        assert_eq!(parse("").unwrap(), Node::Pane(Pane::default()));
    }

    #[test]
    fn pane_takes_command_and_focus() {
        let node = parse("command = \"nvim\"\nfocus = true").unwrap();

        assert_eq!(
            node,
            Node::Pane(Pane {
                command: Some("nvim".to_string()),
                focus: true,
                ..Pane::default()
            })
        );
    }

    #[test]
    fn split_holds_panes() {
        let node = parse("split = \"row\"\npanes = [{}, { command = \"htop\" }]").unwrap();

        assert_eq!(
            node,
            Node::Split(Split {
                direction: SplitDirection::Row,
                panes: vec![Node::Pane(Pane::default()), pane("htop")],
            })
        );
    }

    #[test]
    fn splits_nest() {
        let node = parse("split = \"column\"\npanes = [{ split = \"row\", panes = [{}, {}] }, {}]")
            .unwrap();

        assert_eq!(
            node,
            Node::Split(Split {
                direction: SplitDirection::Column,
                panes: vec![
                    Node::Split(Split {
                        direction: SplitDirection::Row,
                        panes: vec![Node::Pane(Pane::default()), Node::Pane(Pane::default())],
                    }),
                    Node::Pane(Pane::default()),
                ],
            })
        );
    }

    #[test]
    fn pane_takes_a_builtin_with_args() {
        let node = parse("builtin = \"claude\"\nargs = \"--model opus\"\nfocus = true").unwrap();

        assert_eq!(
            node,
            Node::Pane(Pane {
                builtin: builtins::find("claude"),
                args: Some("--model opus".to_string()),
                focus: true,
                ..Pane::default()
            })
        );
    }

    #[test]
    fn pane_rejects_command_and_builtin_together() {
        assert!(
            err("command = \"claude\"\nbuiltin = \"claude\"")
                .contains("either a command or a builtin")
        );
    }

    #[test]
    fn pane_rejects_an_unknown_builtin() {
        assert!(err("builtin = \"clod\"").contains("unknown pane builtin 'clod'"));
    }

    #[test]
    fn pane_rejects_args_without_a_builtin() {
        assert!(err("command = \"nvim\"\nargs = \"-R\"").contains("args require a builtin"));
    }

    #[test]
    fn unknown_pane_key_rejected() {
        assert!(err("comand = \"nvim\"").contains("unknown pane key"));
    }

    #[test]
    fn unknown_split_key_rejected() {
        assert!(err("split = \"row\"\npanes = [{}]\nfocus = true").contains("unknown split key"));
    }

    #[test]
    fn unknown_direction_rejected() {
        assert!(err("split = \"diagonal\"\npanes = [{}]").contains("split must be one of"));
    }

    #[test]
    fn empty_panes_rejected() {
        assert!(err("split = \"row\"\npanes = []").contains("non-empty 'panes'"));
    }

    #[test]
    fn missing_panes_rejected() {
        assert!(err("split = \"row\"").contains("non-empty 'panes'"));
    }

    #[test]
    fn multiple_focus_rejected() {
        assert!(
            err("split = \"row\"\npanes = [{ focus = true }, { focus = true }]")
                .contains("at most one pane")
        );
    }

    fn builtin_pane(builtin: &str, args: Option<&str>, focus: bool) -> Node {
        Node::Pane(Pane {
            builtin: builtins::find(builtin),
            args: args.map(str::to_string),
            focus,
            ..Pane::default()
        })
    }

    #[test]
    fn accepted_keys_collects_builtin_keys_across_the_tree() {
        let node = Node::Split(Split {
            direction: SplitDirection::Row,
            panes: vec![
                builtin_pane("claude", None, false),
                pane("nvim"),
                Node::Pane(Pane::default()),
            ],
        });

        assert_eq!(accepted_keys(&node), HashSet::from(["prompt"]));
    }

    #[test]
    fn accepted_keys_is_empty_without_builtins() {
        assert_eq!(accepted_keys(&pane("claude")), HashSet::new());
    }

    #[test]
    fn scope_repo_marks_a_command_pane() {
        let node = parse("command = \"lazygit\"\nscope = \"repo\"").unwrap();

        let Node::Pane(pane) = node else {
            panic!("expected a pane")
        };
        assert!(pane.repo_scoped);
        assert!(!matches!(
            parse("command = \"nvim\"\nscope = \"context\"").unwrap(),
            Node::Pane(Pane {
                repo_scoped: true,
                ..
            })
        ));
    }

    #[test]
    fn scope_rejects_unknown_values_and_panes_without_a_command() {
        assert!(err("command = \"x\"\nscope = \"tab\"").contains("scope must be one of"));
        assert!(err("scope = \"repo\"").contains("needs a command"));
        assert!(err("builtin = \"claude\"\nscope = \"repo\"").contains("needs a command"));
    }

    #[test]
    fn builtins_used_lists_each_builtin_once() {
        let node = Node::Split(Split {
            direction: SplitDirection::Row,
            panes: vec![
                pane("nvim"),
                builtin_pane("claude", None, false),
                builtin_pane("claude", None, false),
            ],
        });

        assert_eq!(builtins_used(&node), [builtins::find("claude").unwrap()]);
    }

    /// A builtin that prints what it is given.
    struct Echo;

    impl Builtin for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }

        fn command(&self, args: Option<&str>, launch: Launch, place: &Place) -> String {
            let mut words = vec!["echo".to_string()];
            words.extend(args.map(str::to_string));
            match launch {
                Launch::Fresh(values) => words.extend(values.get("word").cloned()),
                Launch::Resume => words.push("again".to_string()),
            }
            words.extend(place.checkouts.iter().map(|dir| dir.display().to_string()));
            words.join(" ")
        }
    }

    /// A context directory with one checkout per repo.
    fn place(repos: &[&str]) -> Place {
        let dir = PathBuf::from("/w/feat");
        Place {
            checkouts: repos.iter().map(|repo| dir.join(repo)).collect(),
            env_file: dir.join(".ctx/env.sh"),
            dir,
        }
    }

    fn focused_pane(command: &str) -> Node {
        Node::Pane(Pane {
            command: Some(command.to_string()),
            focus: true,
            ..Pane::default()
        })
    }

    #[test]
    fn resolve_puts_the_picker_before_a_repo_scoped_command() {
        let node = Node::Pane(Pane {
            command: Some("lazygit --debug".to_string()),
            repo_scoped: true,
            focus: true,
            ..Pane::default()
        });

        let resolved = resolve_layout(&node, Launch::Resume, &place(&["api"]));

        assert_eq!(
            resolved,
            focused_pane("ctx internal in-repo -- lazygit --debug")
        );
    }

    #[test]
    fn resolve_leaves_command_panes_alone() {
        let node = Node::Split(Split {
            direction: SplitDirection::Column,
            panes: vec![
                pane("nvim"),
                Node::Pane(Pane {
                    builtin: Some(&Echo),
                    args: Some("-n".to_string()),
                    ..Pane::default()
                }),
            ],
        });
        let values = HashMap::from([("word".to_string(), "x".to_string())]);

        let resolved = resolve_layout(&node, Launch::Fresh(&values), &place(&["api"]));

        assert_eq!(
            resolved,
            Node::Split(Split {
                direction: SplitDirection::Column,
                panes: vec![pane("nvim"), pane("echo -n x /w/feat/api")],
            })
        );
    }

    #[test]
    fn resolve_tells_a_builtin_that_the_context_is_reopened() {
        let node = Node::Pane(Pane {
            builtin: Some(&Echo),
            ..Pane::default()
        });

        let resolved = resolve_layout(&node, Launch::Resume, &place(&[]));

        assert_eq!(resolved, pane("echo again"));
    }
}
