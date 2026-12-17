# Architecture

- Stay abstract over integration points: the forge (GitHub, GitLab, ...), the
terminal multiplexer (tmux, zellij), and the agent system (Claude, Codex,
OpenCode, ...) feeding statuses. Provider specifics live only behind their
interface (the forge derived from a repo's remote, the config-selected
`multiplexer` backend, the `.ctx/agent-status` file contract, and the
`Builtin` a tool integration implements).

# Commits

- Commits are self-contained, with a single purpose.
- Use conventional commits. The changelog is generated from commit titles:
  `feat`, `fix`, `perf`, `deps`, `revert`, and `docs` become entries, so use
  each once per visible change or the changelog fills with noise.
- Use `imp` for incremental steps on the way to a larger change.

# Checks

Run `./lint.sh` before every commit. It is the source of truth for checks;
CI runs it too.

# TUI

- Prompts: assume the user knows what an action does. Never explain it.
- Keys are panel-scoped, lazygit-style. A key reused across panels must keep the
  same spirit (d removes the panel's kind of thing, n creates one).
- Keys that do the same thing are written `a / b` in help text.

# Code review

Call out when a PR makes the code notably more or less maintainable, in exactly
this format: `<emoji> <introduces|slays> <aspect>, <reason>`, e.g.
`🐉 introduces brittleness, parses session name from string`. Use 🗡️ for an
improvement, 🐉 for a small cost, 🐉🐉 for a large one worth avoiding.
`<aspect>` is one of:
- complexity: more to understand before changing connected code
- brittleness: breaks when something it doesn't own changes
- coupling: ties independent parts together, so changing one forces changing
  the other; worst when the link is implicit
- weak abstractions: interfaces that don't absorb complexity, aren't
  cohesive, or special-case one particular input
- duplication: logic copied rather than shared
- inconsistency: a second way of doing what the codebase already does one way

Judge callouts on the PR's whole diff against main, never against an earlier
push of the PR: a dragon introduced and then fixed within the PR is neither
introduced nor slain, so drop it.

A maintainability callout alone doesn't block approval.
