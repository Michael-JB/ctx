---
name: ctx
description: Manage isolated work contexts (fresh repo checkout + multiplexer session) with the ctx CLI. Use when asked to interact with ctx.
---

# Working with ctx contexts

A context is a directory containing a fresh clone of zero or more registered
repos (`ctx repo list`), all on a branch named after the context, plus a
terminal multiplexer session. Create one in the background:

    ctx new <name> -r <repo> --detach

To work on several repos in one context, list them. Each is cloned to
`<context>/<repo>`:

    ctx new <name> -r <repo>,<repo> --detach

To add a repo to an existing context (it is cloned to `<context>/<repo>`,
and the session keeps running):

    ctx add <name> <repo>

Sessions and agents start in the context's directory, which is the parent
of the clones. Run git and repo tooling inside `<context>/<repo>`.

- Without `--detach` the command switches the user's terminal to the new
  session. Pass `--detach` unless the user asks to jump straight in.
- Report the name so the user can jump in with `ctx open <name>`.
- `-r <repo>@<branch>` bases that repo on a branch other than its default.

Given a task, seed it into the context:

    ctx new <name> -r <repo> --detach --set prompt="investigate the flaky login test"

The seeded prompt is answered by the agent inside the new context, not by
you. After creating the context, report its name and stop: do not work on
the task yourself.

If `--set` is rejected, let the user know that seeding requires a builtin pane
in their ctx layout, and create the context unseeded.

`ctx new` also checks out the user's default repos (`ctx repo default`), if
any are set. To get only the repos you name, or no repos at all, pass
`--no-defaults`:

    ctx new <name> --no-defaults --detach

Clean up after yourself: archive contexts with `ctx archive <name>` when you're
done. Permanently delete a context with `ctx rm <name>`; do this only when
explicitly instructed. `ctx --help` covers the rest.

`ctx list` may include an agent column: `working` (mid-turn), `monitoring`
(waiting on background work it started; it resumes by itself), `blocked`
(waiting on the user), or `idle` (waiting for instructions). Only idle
contexts are free; a monitoring one is still on its task.

## Upgrading ctx

1. Capture the installed version: `ctx --version`.
2. Upgrade the binary (e.g. `cargo install ctx-tui`).
3. Run `ctx changelog` and apply the Upgrade Notes sections between the
   old and the new version.
4. Refresh this skill: `ctx agent-docs > <this skill's file>`.

The user's ctx config lives at `$XDG_CONFIG_HOME/ctx/config.toml`.
