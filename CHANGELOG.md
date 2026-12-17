# Changelog

## [3.1.1](https://github.com/Michael-JB/ctx/compare/v3.1.0...v3.1.1) (2026-12-17)


### Bug Fixes

* retry clones that race a mirror write ([4135c56](https://github.com/Michael-JB/ctx/commit/4135c569c71525765db30e9262c1848e032c6e04))

## [3.1.0](https://github.com/Michael-JB/ctx/compare/v3.0.1...v3.1.0) (2026-12-17)


### Features

* a narrow TUI keeps names and repos visible, dropping branches first ([3e32ccc](https://github.com/Michael-JB/ctx/commit/3e32ccc873f16eaeb186c2f627ce19c081682efe))
* the TUI groups a context's repos under its name ([e47726a](https://github.com/Michael-JB/ctx/commit/e47726a724ce3f5746aea927cc2e9e8bcd460c24))


### Bug Fixes

* archiving or deleting the current context keeps the client attached ([4eb286e](https://github.com/Michael-JB/ctx/commit/4eb286ec63d9d8d05cad8a58d5eddd6070f44734))

## [3.0.1](https://github.com/Michael-JB/ctx/compare/v3.0.0...v3.0.1) (2026-12-17)


### Performance Improvements

* the TUI opens faster with many contexts and repos ([7009c0c](https://github.com/Michael-JB/ctx/commit/7009c0cb2b863461c3da91e6a49bf6724ea6eed2))

## [3.0.0](https://github.com/Michael-JB/ctx/compare/v2.14.0...v3.0.0) (2026-12-17)


### ⚠ BREAKING CHANGES

* `ctx new` takes the name first and repos with `-r`; `-b` and `ctx scratch` are removed
* a context is now a directory `<contexts_dir>/<name>/` with one checkout per repo

### Features

* a context is a directory with one checkout per repo ([9708d8f](https://github.com/Michael-JB/ctx/commit/9708d8f46087145e89e484efc6dc1ec43e9934da))
* ctx add adds repos to an existing context ([f2484af](https://github.com/Michael-JB/ctx/commit/f2484af5ee0a230e087c0973ee80b2f28f2665f5))
* ctx new takes a name and any number of repos ([ed99ed1](https://github.com/Michael-JB/ctx/commit/ed99ed1fb09ecffda0c7a5a557292031e003a270))
* CTX_CONFIG selects the config file ([e29a4fe](https://github.com/Michael-JB/ctx/commit/e29a4fed6219bb59b45902d853af79f90d3b7b08))
* panes with `scope = "repo"` run in a checkout you select ([4a771a9](https://github.com/Michael-JB/ctx/commit/4a771a95228711d1f81252659896cfea8b720773))
* per-repo environment files, loaded in every context that has the repo ([17eedfd](https://github.com/Michael-JB/ctx/commit/17eedfdf6a07ec18cb611dda5afec381dd6b0aac))
* renaming a context keeps its session running ([a81f870](https://github.com/Michael-JB/ctx/commit/a81f8701571756b55dbd84367248d975d6de745b))
* several repos can be default repos ([3b3ed90](https://github.com/Michael-JB/ctx/commit/3b3ed90c55d47f94a57e3787c187d1b692a5218a))
* the github status builtin is named pr ([a675ef5](https://github.com/Michael-JB/ctx/commit/a675ef5e64e45277080e0a59e3022294090b1121))
* unknown config keys are rejected everywhere ([041cc8b](https://github.com/Michael-JB/ctx/commit/041cc8b8514672422566e4dfbb2e4ed923089a53))


### Bug Fixes

* `ctx archive` and `ctx rm` in the context's own session move the client to another context ([6c6fb61](https://github.com/Michael-JB/ctx/commit/6c6fb61bd3bbc8dc3e32de12dd766c595048fb8d))
* a new session no longer shows the agent status of a dead one ([a2a0fbb](https://github.com/Michael-JB/ctx/commit/a2a0fbbbe7156a6e105e9230ef1ba4ebe1b7fdac))
* emptying or pruning the archive ends a session an archived context still has ([f146586](https://github.com/Michael-JB/ctx/commit/f146586788c91ad587226d78a6987a6cccc3d39c))
* pane launcher scripts no longer pile up in the temp directory ([45af397](https://github.com/Michael-JB/ctx/commit/45af39793e67a5f05230720a88d99e1422526804))
* the github status column no longer asks GitHub about a GitLab repo ([e17277b](https://github.com/Michael-JB/ctx/commit/e17277b0be4fddc5756ce2372e51dd19067950de))
* the pr status column keeps to its time limit ([b6b3e3b](https://github.com/Michael-JB/ctx/commit/b6b3e3b8d4f00e8979a52916c1ba2569d524cd05))
* the TUI no longer offers a plain delete when it cannot check for unsaved work ([8635baa](https://github.com/Michael-JB/ctx/commit/8635baa09405fff54ae2fcc556462b30ffac3a7f))


### Upgrade Notes

* ensure `archive_dir` is removed from your config after running `ctx migrate`; archived contexts now stay in `contexts_dir` ([e719d4f](https://github.com/Michael-JB/ctx/commit/e719d4fefad7c45a4058e789f0d800065d2aa0a1))
* ensure all ctx sessions are closed, then run `ctx migrate` once ([9708d8f](https://github.com/Michael-JB/ctx/commit/9708d8f46087145e89e484efc6dc1ec43e9934da))
* ensure custom agent status hooks write to `<contexts_dir>/<name>/.ctx/agent-status` instead of the checkout's `.git/agent-status` ([9708d8f](https://github.com/Michael-JB/ctx/commit/9708d8f46087145e89e484efc6dc1ec43e9934da))
* ensure each `<contexts_dir>/<repo>/.envrc` (after `ctx migrate`: `<contexts_dir>/.legacy/<repo>/.envrc`) is rewritten as `~/.config/ctx/env/<repo>.sh` with plain `export` lines, and add `[ -f "$CTX_ENV" ] && . "$CTX_ENV"` to your shell rc ([17eedfd](https://github.com/Michael-JB/ctx/commit/17eedfdf6a07ec18cb611dda5afec381dd6b0aac))
* ensure layout panes that need a repo (e.g. `lazygit`) set `scope = "repo"` ([4a771a9](https://github.com/Michael-JB/ctx/commit/4a771a95228711d1f81252659896cfea8b720773))
* ensure scripts call `ctx new [name] -r <repo>[@<branch>]` instead of `ctx new <repo> [name] [-b <branch>]`, and `ctx new [name] --no-defaults` instead of `ctx scratch [name]` ([ed99ed1](https://github.com/Michael-JB/ctx/commit/ed99ed1fb09ecffda0c7a5a557292031e003a270))
* ensure status columns say builtin = "pr" where they said builtin = "github". ([a675ef5](https://github.com/Michael-JB/ctx/commit/a675ef5e64e45277080e0a59e3022294090b1121))
* ensure you create contexts in the TUI with `n`, which now opens a repo checklist; `s`, `N` and enter on a repo are removed ([e27bcf9](https://github.com/Michael-JB/ctx/commit/e27bcf93f97e0a6b2ea01c0ac072c982e15c1641))
* ensure your config has no unknown keys, because ctx now refuses to start with one. ([041cc8b](https://github.com/Michael-JB/ctx/commit/041cc8b8514672422566e4dfbb2e4ed923089a53))

## [2.14.0](https://github.com/Michael-JB/ctx/compare/v2.13.3...v2.14.0) (2026-11-16)


### Features

* use zellij's compact bar in session layouts ([3a2909c](https://github.com/Michael-JB/ctx/commit/3a2909c0f1896ebd47ebf2ae17f2b059a969cf21))

## [2.13.3](https://github.com/Michael-JB/ctx/compare/v2.13.2...v2.13.3) (2026-10-29)


### Bug Fixes

* enter applies the TUI filter so its matches can be browsed ([af95286](https://github.com/Michael-JB/ctx/commit/af95286da4b558be9f0391ae1ddc3a0b58656e73))
* statuses that land while filtering survive clearing the filter ([9d89170](https://github.com/Michael-JB/ctx/commit/9d89170aaa07d5b35abdd259e35d870d9f9967af))

## [2.13.2](https://github.com/Michael-JB/ctx/compare/v2.13.1...v2.13.2) (2026-10-28)


### Bug Fixes

* repos rank by their archived contexts too ([548be23](https://github.com/Michael-JB/ctx/commit/548be230e0085af0350e4af2fe70569c551d7e46))

## [2.13.1](https://github.com/Michael-JB/ctx/compare/v2.13.0...v2.13.1) (2026-10-17)


### Bug Fixes

* contexts reopened after a reboot load the shell environment again ([c3a01f2](https://github.com/Michael-JB/ctx/commit/c3a01f2322c7d4d992c11792b73f703a432f744b))

## [2.13.0](https://github.com/Michael-JB/ctx/compare/v2.12.0...v2.13.0) (2026-10-16)


### Features

* context names slug whitespace to dashes ([b6fbf21](https://github.com/Michael-JB/ctx/commit/b6fbf21449bd5bcfc56aed87c61c2f8559b281b6))
* p archives all stale contexts in the TUI ([45f9398](https://github.com/Michael-JB/ctx/commit/45f939815884372e6264eb9fdedc08e04684bedf))

## [2.12.0](https://github.com/Michael-JB/ctx/compare/v2.11.0...v2.12.0) (2026-10-11)


### Features

* ctx scratch starts a session in an empty directory ([a2cc10f](https://github.com/Michael-JB/ctx/commit/a2cc10f27cec8d6ba7406c69eaadeb471def8715))
* name sessions ctx--&lt;repo&gt;--&lt;name&gt; ([6b1a20a](https://github.com/Michael-JB/ctx/commit/6b1a20a42f51070eef096f89b1c69697c75b729e))
* s starts a scratch context in the TUI ([d595484](https://github.com/Michael-JB/ctx/commit/d5954849646ba9a24248139a5eaf9f0f49e4b14f))
* set the default repo with * in the TUI, not s ([e2d4c46](https://github.com/Michael-JB/ctx/commit/e2d4c4660c6cdc8d1100f8112e3d673875b79b02))


### Bug Fixes

* list repos whose names start with a dot ([8b1ced8](https://github.com/Michael-JB/ctx/commit/8b1ced856cbc71256461628f430749b09f41d8da))
* o reports what git says instead of the forge CLI's error ([0d3b384](https://github.com/Michael-JB/ctx/commit/0d3b384de065fb99e5e8491981ed33dfd3c2470b))
* validate repo names ([f7c5171](https://github.com/Michael-JB/ctx/commit/f7c517185b3bdc03599e7d8aff6b40169cad9a8c))

## [2.11.0](https://github.com/Michael-JB/ctx/compare/v2.10.0...v2.11.0) (2026-10-11)


### Features

* prune old archived contexts past a configurable age ([a42b8bd](https://github.com/Michael-JB/ctx/commit/a42b8bd1a157d589caddc4b8fcd6c1ce18cfece1))

## [2.10.0](https://github.com/Michael-JB/ctx/compare/v2.9.0...v2.10.0) (2026-09-28)


### Features

* sort repos by their most recently touched context ([8c2f16f](https://github.com/Michael-JB/ctx/commit/8c2f16f6b5c8dbbf11de4c9fcebed1c904bfa4ef))

## [2.9.0](https://github.com/Michael-JB/ctx/compare/v2.8.0...v2.9.0) (2026-09-28)


### Features

* ask for the credentials an https repo needs ([8894a15](https://github.com/Michael-JB/ctx/commit/8894a156cfa5439d1cfbe8b94885a4650ed358b9))
* ask for the name when adding a repo in the TUI ([441eaec](https://github.com/Michael-JB/ctx/commit/441eaec3b6787951e34761c2f40f260c18e2c11d))

## [2.8.0](https://github.com/Michael-JB/ctx/compare/v2.7.0...v2.8.0) (2026-09-21)


### Features

* dim contexts untouched for a day ([e8fef08](https://github.com/Michael-JB/ctx/commit/e8fef0886ecc54d342868b095d668c0a857b334c))


### Bug Fixes

* blank agent status once its context is stale, not after an hour ([577df1c](https://github.com/Michael-JB/ctx/commit/577df1c4321a65f53e86da73764cbd2a94762831))
* rank contexts by creation as well as opening ([311a74f](https://github.com/Michael-JB/ctx/commit/311a74f90aa226f83a8f369b1a6ee185b4412e1e))

## [2.7.0](https://github.com/Michael-JB/ctx/compare/v2.6.0...v2.7.0) (2026-09-21)


### Features

* make space unarchive and open in the archived panel, like enter ([81a720f](https://github.com/Michael-JB/ctx/commit/81a720fc813db2982a208695e2e0f9a0d8556fc6))

## [2.6.0](https://github.com/Michael-JB/ctx/compare/v2.5.0...v2.6.0) (2026-09-20)


### Features

* show how long ago each context was archived instead of its branch ([4d4aaee](https://github.com/Michael-JB/ctx/commit/4d4aaee0e51631a6eb1e2b41b93b463e50304616))

## [2.5.0](https://github.com/Michael-JB/ctx/compare/v2.4.0...v2.5.0) (2026-09-20)


### Features

* refresh the TUI with R instead of r ([d629ab9](https://github.com/Michael-JB/ctx/commit/d629ab916601a0f7356b9e31b4f516ac4e5c5fd1))
* rename contexts from the TUI and CLI ([4aafbb5](https://github.com/Michael-JB/ctx/commit/4aafbb563f8e4aa308700c0e5bf981b9fe9145ca))

## [2.4.0](https://github.com/Michael-JB/ctx/compare/v2.3.1...v2.4.0) (2026-09-20)


### Features

* mark in the TUI when a newer release exists ([0d456c8](https://github.com/Michael-JB/ctx/commit/0d456c83761885e12e5ae4efa8e03d71da61ffbc))

## [2.3.1](https://github.com/Michael-JB/ctx/compare/v2.3.0...v2.3.1) (2026-09-18)


### Performance Improvements

* new contexts from the TUI open sooner ([44080ec](https://github.com/Michael-JB/ctx/commit/44080ec58efffcb1d83086ce008b67598aeb4fe4))

## [2.3.0](https://github.com/Michael-JB/ctx/compare/v2.2.1...v2.3.0) (2026-09-15)


### Features

* order contexts by when they were last opened ([65f770b](https://github.com/Michael-JB/ctx/commit/65f770bcc98479d7419fbe1115f94ed2d1350ec9))


### Bug Fixes

* keep transcripts of claude sessions in contexts an agent created ([77310b3](https://github.com/Michael-JB/ctx/commit/77310b39fdb16078cf1c1b94f25b2cc43c8945cf))


### Reverts

* keep transcripts of claude sessions in contexts an agent created ([b141662](https://github.com/Michael-JB/ctx/commit/b1416628ce883e422b33839fdcdfc717a1b3a208))

## [2.2.1](https://github.com/Michael-JB/ctx/compare/v2.2.0...v2.2.1) (2026-09-09)


### Performance Improvements

* return from deletes once the checkout is renamed away ([ec335e8](https://github.com/Michael-JB/ctx/commit/ec335e839fd727c1bf06b11642527e18d5a897a5))

## [2.2.0](https://github.com/Michael-JB/ctx/compare/v2.1.0...v2.2.0) (2026-09-08)


### Features

* ask to overwrite when a new context reuses a taken name ([755e3af](https://github.com/Michael-JB/ctx/commit/755e3af9acc97bf3ecf3b2e6ed50f1145b7bdb36))

## [2.1.0](https://github.com/Michael-JB/ctx/compare/v2.0.4...v2.1.0) (2026-09-08)


### Features

* show the version in the TUI ([2ba49bf](https://github.com/Michael-JB/ctx/commit/2ba49bfe5ae9b3badacc6d11cecfd7e01418816f))

## [2.0.4](https://github.com/Michael-JB/ctx/compare/v2.0.3...v2.0.4) (2026-09-07)


### Bug Fixes

* show monitoring while the agent waits on background work ([51e3f11](https://github.com/Michael-JB/ctx/commit/51e3f1119f9cfa2ad9d8ac66ab6d45efbcd43d12))


### Documentation

* name the agent states in the agent docs and website ([4c959e1](https://github.com/Michael-JB/ctx/commit/4c959e15d8639bfe68d9de232e6c3b495846c4a1))


### Upgrade Notes

* ensure Claude Code is 2.1.145 or newer; its Stop hook payload carries the background tasks and crons that the monitoring state is read from, and older versions keep showing idle ([51e3f11](https://github.com/Michael-JB/ctx/commit/51e3f1119f9cfa2ad9d8ac66ab6d45efbcd43d12))

## [2.0.3](https://github.com/Michael-JB/ctx/compare/v2.0.2...v2.0.3) (2026-09-01)


### Documentation

* gate ctx rm behind explicit instruction ([2f9b60b](https://github.com/Michael-JB/ctx/commit/2f9b60b9a745f43efe3135c2f4696e9fd597e532))
* tell agents not to answer a seeded prompt themselves ([b999fe8](https://github.com/Michael-JB/ctx/commit/b999fe83fda9a296a013d5d245851fb597031e41))

## [2.0.2](https://github.com/Michael-JB/ctx/compare/v2.0.1...v2.0.2) (2026-08-31)


### Bug Fixes

* ignore agent-created worktrees in the context scan ([d6631e8](https://github.com/Michael-JB/ctx/commit/d6631e85be903704299757eeba89c2c09c6b5a84))

## [2.0.1](https://github.com/Michael-JB/ctx/compare/v2.0.0...v2.0.1) (2026-08-30)


### Upgrade Notes

* ensure ctx is reinstalled via 'cargo install ctx-tui' (or a GitHub release binary) and any Python install removed with 'uv tool uninstall ctx-tui'; contexts, repos, and config carry over unchanged ([14325e6](https://github.com/Michael-JB/ctx/commit/14325e6b71bc7fb323c1cf1b6069e868df67f0c0))

## [2.0.0](https://github.com/Michael-JB/ctx/compare/v1.0.4...v2.0.0) (2026-08-30)


### ⚠ BREAKING CHANGES

* ctx now installs from crates.io or GitHub release binaries; existing PyPI installs stay on 1.0.4 and no longer receive updates.

### Features

* rewrite ctx in Rust ([884dfff](https://github.com/Michael-JB/ctx/commit/884dfff29723e5a2e0fd1b4fceae1b0951ff8579))


### Documentation

* add project website ([7e9a577](https://github.com/Michael-JB/ctx/commit/7e9a577407a5a6afd7c3908e63e807cd5cb902b1))
* bind the instant picker to leader+g ([17d1c9b](https://github.com/Michael-JB/ctx/commit/17d1c9b00bab1df9dd1e75111518fe7914ec1009))
* refine agent setup instructions ([70e740e](https://github.com/Michael-JB/ctx/commit/70e740e8017224dcb087cda8527924262c2609fc))

## [1.0.4](https://github.com/Michael-JB/ctx/compare/v1.0.3...v1.0.4) (2026-08-27)


### Bug Fixes

* launcher panes take keyboard input again ([7f63bc3](https://github.com/Michael-JB/ctx/commit/7f63bc3b65c04f2a64b5eef1d4832ae64a475f50))

## [1.0.3](https://github.com/Michael-JB/ctx/compare/v1.0.2...v1.0.3) (2026-08-27)


### Bug Fixes

* pane commands run in the user's shell environment again ([1b98aeb](https://github.com/Michael-JB/ctx/commit/1b98aeb1cefde89ab3ae9c56a67ab953974c575d))

## [1.0.2](https://github.com/Michael-JB/ctx/compare/v1.0.1...v1.0.2) (2026-08-21)


### Bug Fixes

* ctx new --detach inside zellij no longer opens tabs in the current session ([4c236a4](https://github.com/Michael-JB/ctx/commit/4c236a44b51c1f271acd83373e67e4e667e160cd))

## [1.0.1](https://github.com/Michael-JB/ctx/compare/v1.0.0...v1.0.1) (2026-08-21)


### Bug Fixes

* a delete or archive that fails no longer leaves the session running ([083301e](https://github.com/Michael-JB/ctx/commit/083301ebe867b6f53b1e615ee88f4aab5e75ff3d))
* deleting or archiving the current context no longer leaves the checkout behind ([a61771c](https://github.com/Michael-JB/ctx/commit/a61771cd25498b309bdb4d1f61854c6132d6b1e3))

## [1.0.0](https://github.com/Michael-JB/ctx/compare/v0.9.1...v1.0.0) (2026-08-21)


### ⚠ BREAKING CHANGES

* ctx claude-hook is gone. Update Claude Code hook configs to invoke ctx builtin claude status-hook instead.

### Features

* move builtin entry points under a hidden ctx builtin group ([e681421](https://github.com/Michael-JB/ctx/commit/e6814212762e41b157208e800c29c8e5aec597a0))
* pre-answer Claude Code's trust dialog for context checkouts ([299b9d9](https://github.com/Michael-JB/ctx/commit/299b9d919ff36047241553fa230002d75cade278))

## [0.9.1](https://github.com/Michael-JB/ctx/compare/v0.9.0...v0.9.1) (2026-08-20)


### Bug Fixes

* tmux no longer truncates long pane commands ([56c5830](https://github.com/Michael-JB/ctx/commit/56c58302fa0ea99899aec2058ef92921398b1cb1))

## [0.9.0](https://github.com/Michael-JB/ctx/compare/v0.8.0...v0.9.0) (2026-08-20)


### Features

* hand a new context's Claude an initial prompt via ctx new --set ([c15a51c](https://github.com/Michael-JB/ctx/commit/c15a51c66cfb85cdc46d42a6b86a929780ad5b6e))
* make agents ctx-aware via ctx agent-docs ([138e477](https://github.com/Michael-JB/ctx/commit/138e4773d960bb2269ed328213da73aff22894a1))
* print the installed version's changelog via ctx changelog ([a886018](https://github.com/Michael-JB/ctx/commit/a8860188e77d206f362a1e07088bcc5c5b6568b0))
* resume the Claude conversation when a session is recreated ([8679f19](https://github.com/Michael-JB/ctx/commit/8679f19528fd8f71cefb5ff5783707746029078a))
* run Claude Code in a pane via the claude layout builtin ([effcea7](https://github.com/Michael-JB/ctx/commit/effcea74b1b102b33711990f1360ea7a64f398d2))
* start a context's session without attaching via ctx new --detach ([cc47888](https://github.com/Michael-JB/ctx/commit/cc47888a6e86d52b1968a705594693b74f3ce29c))


### Bug Fixes

* escape quotes and newlines in zellij layout strings ([d41dec4](https://github.com/Michael-JB/ctx/commit/d41dec4979f5addec4a42bfdd75a89d0e89d7247))
* leave no broken context behind when a deletion is interrupted ([92abe66](https://github.com/Michael-JB/ctx/commit/92abe6673b8ed7c92eee22b262d0b121488a5727))
* list a damaged checkout as branchless instead of crashing ([b1ab1f9](https://github.com/Michael-JB/ctx/commit/b1ab1f99f5f3ae503211a8f2a698ec4ca04fb92a))
* **tui:** finish interrupted deletions at startup ([df21866](https://github.com/Michael-JB/ctx/commit/df21866ebb0a1c142d1b79677879a8a8e312dbe8))
* **tui:** kill a context's session even when its removal is interrupted ([62d1119](https://github.com/Michael-JB/ctx/commit/62d11196ac8dc39f1f6381448dd61ded95e1d79c))


### Upgrade Notes

* ensure layout panes running Claude use builtin = "claude" rather than a command ([effcea7](https://github.com/Michael-JB/ctx/commit/effcea74b1b102b33711990f1360ea7a64f398d2))
* ensure the agent docs are installed as a skill (README &gt; Agent docs) ([138e477](https://github.com/Michael-JB/ctx/commit/138e4773d960bb2269ed328213da73aff22894a1))

## [0.8.0](https://github.com/Michael-JB/ctx/compare/v0.7.2...v0.8.0) (2026-08-18)


### Features

* default new-context names to a random adjective-animal pair ([7fcc091](https://github.com/Michael-JB/ctx/commit/7fcc0911e5bedc0b0776be1c89ff022861154178))


### Bug Fixes

* **tui:** style dialog inputs with the configured theme ([9f1d9dd](https://github.com/Michael-JB/ctx/commit/9f1d9dd17dfce573e82a960040f7c653e804ca3f))

## [0.7.2](https://github.com/Michael-JB/ctx/compare/v0.7.1...v0.7.2) (2026-08-17)


### Bug Fixes

* adopt an existing local branch instead of failing to fork it ([51ab9ed](https://github.com/Michael-JB/ctx/commit/51ab9ed30dd78fd6f9173d5dc657606208717210))

## [0.7.1](https://github.com/Michael-JB/ctx/compare/v0.7.0...v0.7.1) (2026-08-17)


### Bug Fixes

* create contexts even when run from a deleted directory ([79025fa](https://github.com/Michael-JB/ctx/commit/79025fa1defed8042e1cfb24738f9e6a52d37a31))

## [0.7.0](https://github.com/Michael-JB/ctx/compare/v0.6.2...v0.7.0) (2026-08-14)


### Features

* shift+D permanently deletes a context from the contexts panel ([6eb2a44](https://github.com/Michael-JB/ctx/commit/6eb2a4418427a173d4578856e1e382cfb1171b0a))

## [0.6.2](https://github.com/Michael-JB/ctx/compare/v0.6.1...v0.6.2) (2026-08-14)


### Bug Fixes

* fetch LFS objects into repo mirrors so clones can smudge locally ([1de48a1](https://github.com/Michael-JB/ctx/commit/1de48a1994426e79f70e85f89d59d5c4b215daf8))
* remove the partial checkout left behind by a failed clone ([9d45c37](https://github.com/Michael-JB/ctx/commit/9d45c37a947e8d4021ca2669aa6e32e5bcd027a3))
* surface git stderr in error messages instead of just the exit status ([be74f50](https://github.com/Michael-JB/ctx/commit/be74f506c37eeed6b86e1e25f61aa683720bd039))
* unstick the TUI after archiving the context it is running in ([49dceeb](https://github.com/Michael-JB/ctx/commit/49dceeb0c76b595b2e06c67232b7c654eba8e23f))

## [0.6.1](https://github.com/Michael-JB/ctx/compare/v0.6.0...v0.6.1) (2026-08-13)


### Performance Improvements

* paint the empty panels before the first data load ([6b5ad4f](https://github.com/Michael-JB/ctx/commit/6b5ad4fa1f4763915c6ccad8e7d7e10dd8c73688))
* read the current branch from .git/HEAD instead of spawning git ([4bf23d0](https://github.com/Michael-JB/ctx/commit/4bf23d00b5e43602f752385f267c1df43efc4169))

## [0.6.0](https://github.com/Michael-JB/ctx/compare/v0.5.0...v0.6.0) (2026-08-13)


### Features

* agent column shows how long active states have run ([40d9c80](https://github.com/Michael-JB/ctx/commit/40d9c8073067d44bff56da482150bf4ec7c6ab07))
* builtin status cells render as coloured nerd-font glyphs ([f8767cf](https://github.com/Michael-JB/ctx/commit/f8767cf5e1f75e0150e10944c318479efba10dd7))
* ctx claude-hook drives the agent status column ([1f12d17](https://github.com/Michael-JB/ctx/commit/1f12d175c4a0d278afe41207e7b968157bec222a))
* d archives a context instantly; delete confirms in the archived panel ([2a7d518](https://github.com/Michael-JB/ctx/commit/2a7d5189bba5a3b8096349c861d6bf8169e084f0))
* default repo for new contexts ([4ad08fe](https://github.com/Michael-JB/ctx/commit/4ad08fe646cc69196264f91d477c86ab80994ef7))
* fuzzy filter the focused panel by name with / ([50557b2](https://github.com/Michael-JB/ctx/commit/50557b263ebcbba13fa6ae184afce41f1a798d77))
* github column collapses the branch's PR into one cell ([361b1fc](https://github.com/Michael-JB/ctx/commit/361b1fcd476804e9d320f7aff6ab01185609dbe4))
* o opens the context's PR in the browser ([a42711d](https://github.com/Michael-JB/ctx/commit/a42711d0ed1aee40f478a46ef6fb52e81b1b0f06))
* pin the attached context on top and start the cursor below it ([02c6e4b](https://github.com/Michael-JB/ctx/commit/02c6e4b48edf5d7c9b15c0326feaf7f30adbaaba))
* theme colours configurable via a [theme] table ([81f75ca](https://github.com/Michael-JB/ctx/commit/81f75caf6b588ee592d69710a403f8f1a877cdef))


### Bug Fixes

* late status results no longer crash the closing TUI ([33b9e02](https://github.com/Michael-JB/ctx/commit/33b9e023a22b2735f67b5f1de864ea4eae188f00))
* lazygit-style dark cursor row keeps status colours readable ([4f25e04](https://github.com/Michael-JB/ctx/commit/4f25e045dc3ac27b6caa606f33afee54f71025a5))
* removing the current context no longer kills your client ([e26d3ec](https://github.com/Michael-JB/ctx/commit/e26d3ec724572347da478454faf059e278ff828b))
* slim gray scrollbars instead of the wide blue default ([e62d564](https://github.com/Michael-JB/ctx/commit/e62d56413c1068bdacc2a72464517cea8ae35631))
* unreadable blue table headers under ansi rendering ([1b631df](https://github.com/Michael-JB/ctx/commit/1b631df0bbdfad24a8d2519fb5f165a35b5409a6))


### Documentation

* agent-guided setup checklist and refreshed usage guide ([883a869](https://github.com/Michael-JB/ctx/commit/883a86984c9d933bdd796f1d69fd1253f19d4247))

## [0.5.0](https://github.com/Michael-JB/ctx/compare/v0.4.0...v0.5.0) (2026-08-08)


### Features

* keep context names unique whether archived or not ([36ae559](https://github.com/Michael-JB/ctx/commit/36ae559214a8e8c9747e3704262d748ced39f9ff))
* navigate with the arrow keys as well as h/j/k/l ([989fb9a](https://github.com/Michael-JB/ctx/commit/989fb9afea992ca56239094c68cdb89b8f80fb6e))


### Bug Fixes

* quit immediately even while a fetch or clone is running ([ae65476](https://github.com/Michael-JB/ctx/commit/ae65476b8386cfb13ed173b8b88e09f28cd0a85e))
* show the error popup instead of crashing when a git command fails ([af01e6d](https://github.com/Michael-JB/ctx/commit/af01e6d5cae83259050c6188337119f8b1cd1eeb))
* stop new contexts hanging and freezing the TUI ([5d717d0](https://github.com/Michael-JB/ctx/commit/5d717d05a3d07a08cf92bde772af9e89dfbb903a))
* stop slow status lookups delaying other status columns ([d6be30d](https://github.com/Michael-JB/ctx/commit/d6be30d1be17da3e0533f7f5e5710f2cbb3e4794))

## [0.4.0](https://github.com/Michael-JB/ctx/compare/v0.3.1...v0.4.0) (2026-08-08)


### Features

* compact the STATUS column to * and ↑n ([8c43c44](https://github.com/Michael-JB/ctx/commit/8c43c44216e7cb2f059c9fcbd14a2cf578fa2428))
* show agent, PR, and CI state via configurable status columns ([bc1e0bd](https://github.com/Michael-JB/ctx/commit/bc1e0bd714e3675509006b1bb03494c04cedd0da))
* **tui:** give the contexts table the full width ([0100b04](https://github.com/Michael-JB/ctx/commit/0100b04b436a193f94ddf58b4f8ce8ac82abe5a7))


### Bug Fixes

* **zellij:** drop the ZELLIJ_SOCKET_DIR override that broke switching ([d740e8e](https://github.com/Michael-JB/ctx/commit/d740e8ed484da4f3079759b10801c0dcd25098af))
* **zellij:** shorten session names past the macOS socket path limit ([ed81ec3](https://github.com/Michael-JB/ctx/commit/ed81ec361e6faee17b1a7ef0975b72845a4b62c7))
* **zellij:** surface switch failures in the TUI instead of dying silently ([cff6592](https://github.com/Michael-JB/ctx/commit/cff6592c97fe367b0bd52ede3b15ae241d2de220))

## [0.3.1](https://github.com/Michael-JB/ctx/compare/v0.3.0...v0.3.1) (2026-08-06)


### Bug Fixes

* support spaces in context names ([ccfc4ad](https://github.com/Michael-JB/ctx/commit/ccfc4adbcb46c822f716ab3a2f8edcc4c7669103))

## [0.3.0](https://github.com/Michael-JB/ctx/compare/v0.2.0...v0.3.0) (2026-08-05)


### Features

* archive contexts ([e23ace3](https://github.com/Michael-JB/ctx/commit/e23ace3a1cf0bdf8e18f2cd99b70e5b53d3ba09e))
* **tui:** panel-contextual keybindings help ([5522b5c](https://github.com/Michael-JB/ctx/commit/5522b5ceb415a77e88324e667fe70c905151bfe0))


### Bug Fixes

* **tui:** wrap long dialog messages ([046eb7b](https://github.com/Michael-JB/ctx/commit/046eb7b6bbcd08f396cd97511c4c3d57f3e11900))


### Documentation

* describe archiving in the README ([0801bc6](https://github.com/Michael-JB/ctx/commit/0801bc60e315edf217dd75b3bfadfb80cdfaeb3c))

## [0.2.0](https://github.com/Michael-JB/ctx/compare/v0.1.1...v0.2.0) (2026-08-04)


### Features

* sort contexts by recency ([a7bf82a](https://github.com/Michael-JB/ctx/commit/a7bf82a67553864f1b3378860165c891e808adf6))

## [0.1.1](https://github.com/Michael-JB/ctx/compare/v0.1.0...v0.1.1) (2026-08-04)


### Bug Fixes

* support repos without commits ([d214519](https://github.com/Michael-JB/ctx/commit/d2145194f893d9114911ed1d2de52ddcda51e8d0))

## 0.1.0 (2026-08-02)

Initial release.
