# Repository Agent Guardrails

These rules apply to coding agents working in EmuWiz.

## Founding mission (owner 2026-12-04, permanent)

Read [docs/FOUNDING_MISSION.md](docs/FOUNDING_MISSION.md) before any architecture,
roadmap or feature decision. In short: EmuWiz began with Ratarmount, and transparent
archive access is foundational architecture. The aim is one unified playable library
across local, compressed and remote storage: read games directly from archives, mount
on demand, avoid full downloads, extraction and duplication, stay provider-independent,
keep acquisition external, and keep originals untouched with saves, cheats, metadata and
indexes stored separately. Ease of use is an equal founding principle: add your
collection, choose a game and play, with EmuWiz absorbing the complexity. Measure every
feature against three questions: does it make games easier to access and play, does it
reduce unnecessary storage or technical work, and does it preserve the user's freedom
and control?

## Product principle: easy to use, powerful underneath (owner 2026-12-15, permanent)

These are core product requirements for every agent and every change, not optional design
preferences. EmuWiz must not feel like command-line tools with graphical buttons attached.

- **Easy to use, powerful underneath.** The engine keeps its full power; ordinary use never needs it.
- **GUI-first, not terminal-first.** The main GUI must be enough for normal operation; terminal
  commands are the exception.
- **One integrated workflow instead of many manual steps.** Where ten steps can safely become
  one operation, combine them. Everyday operations take as few clicks as reasonably possible.
- **Plain English.** No unexplained jargon. Say what is wrong, why it matters and what the user
  can do about it. Never show a bare message such as "verification required".
- **Automatic preparation and verification** (identification, verification, readiness checks,
  setup) wherever it can safely be done, without sending the user through a technical workflow.
- **Actionable solutions, not unexplained refusals.** Give a button that fixes the problem directly
  wherever possible.
- **Advanced detail available, never forced.** Hashes, logs, provenance and advanced options live
  in expandable details or Advanced mode.
- **Safety without user-facing bureaucracy.** Keep every protection underneath (backups, journals,
  Undo, read-only originals) but do not turn each into another obstacle. Ask the user only for a real
  choice or a consequential approval.
- **Consistent workflows** across the whole application. Mr Wizzy and AI features should help the
  user understand problems, find features and complete tasks.

Judge GUI completion by whether an ordinary person can complete the task, not by whether a button
exists or an automated test passes. A beginner should be able to play, organise, rename, enhance,
repair and manage games without a manual; an experienced user keeps full access to the engine.
Apply this directly to existing and future work: it is not a separate project, audit or framework.

## Product principle: EmuWiz adapts to the user's collection (owner 2026-12-17, permanent)

"EmuWiz should manage my collection, not dictate how I manage it." Apply to every existing and future feature; this is a check, not a project.

1. Support the user's existing folder layouts, naming, multiple drives, shares and archive mounts.
2. Identify games from fingerprints, catalogue evidence, archive members, metadata, filenames and system together; never depend on rigid naming.
3. Renaming is optional: artwork, verification, saves, cheats and launching must not require it.
4. Reconcile moved games and directories instead of creating duplicates or losing records.
5. Preserve artwork, favourites, collections, save associations, play history, verified identities, game settings and metadata across relocation and maintenance.
6. Archived games behave like ordinary files as far as technically possible (launch, identify, artwork, saves, cheats, Museum).
7. Reuse known emulators, DATs, providers and services; do not re-ask what EmuWiz already knows.
8. When matching fails, offer likely candidates, alternatives or a manual pick; no dead ends.
9. Search for Games and Clean Up Library cover everyday discovery, relocation, missing files and stale records.
10. One integrated application: Library, Save Centre, Museum, Cheat Assistant, Graphics, Mods, DATs and Mr Wizzy share existing knowledge.
11. Automate routine non-destructive work; confirm only consequential or destructive changes.
12. Honest compatibility: never invent verification; keep confirmed, likely and unknown apart.
13. Never require physical file changes to satisfy EmuWiz; keep existing protections, backups and Undo.

Normal flow: add games, identify, find artwork, recommend an emulator, play, enhance, discover secrets.

## Worktree safety

- Run `git status --short` before editing.
- Treat pre-existing dirty and untracked files as owned by someone else.
- Never reset, stash, restore, clean, discard, or overwrite unrelated work.
- Never stage unrelated files or fix unrelated warnings/errors without permission.
- If a task-required file is already dirty from another task, stop and report the overlap.

## File-scope contract

- Every task must have an explicit allowed file list or allowed area.
- Compare actual changed files with that scope before committing.
- Report unexpected modified or untracked files; do not silently absorb them.

Use a baseline for concurrent work:

```sh
scripts/task-preflight.sh --baseline /tmp/emuwiz-task-baseline.txt
scripts/task-postcheck.sh --baseline /tmp/emuwiz-task-baseline.txt \
  --allow path/to/allowed-file.rs
```

## GUI root architecture policy

`crates/archivefs-gui/src/lib.rs` is a coordination boundary. (It was
`src/main.rs` until the GUI became a library with thin `src/bin/` launchers;
the policy is unchanged, only the path.) It may contain
application bootstrap, genuinely global `ArchiveFsApp` state, top-level
eframe/egui composition, thin cross-feature dispatch, and coordination that
really spans multiple subsystems.

It must not become the default home for feature business logic, parsers,
compatibility or repair calculations, feature-specific database logic, large
feature dialogs, action/outcome machinery, long rendering helpers, or feature
tests. Feature-specific source logic belongs in a focused controller/module.

Before adding significant code, state why an existing or new focused module is
not appropriate. If more than 30 net lines of feature logic would be added,
stop and reconsider placement. Small wiring changes are allowed.

## Feature ownership

- A feature owns its state, actions, rendering, and helpers.
- A controller owns focused orchestration and that feature's persistence/async coordination.
- the GUI library root owns app-wide coordination only.

Reuse focused modules where possible; do not create parallel models casually.

## Formatting policy

Use targeted `rustfmt` for touched Rust files. Do not run `cargo fmt --all` in
write mode during a focused task unless explicitly requested. `cargo fmt --all
-- --check` is suitable for validation. Avoid unrelated formatting churn.

## Cargo builds: one target directory per worktree

Run every Cargo command through `scripts/cargo-iso`, for example:

```sh
scripts/cargo-iso check --workspace --all-targets
scripts/cargo-iso test -p archivefs-gui --lib gui_v2::history_view
scripts/cargo-iso --low-debug test -p archivefs-gui --lib   # smaller target
scripts/cargo-iso --print-target                            # read-only: target + free disk
```

The wrapper builds into `~/.cache/emuwiz-cargo-targets/<worktree>-<12-hex path hash>`,
one directory per worktree, so concurrent worktrees can never corrupt each other's
build results or share a cache by accident. It passes all Cargo arguments and the exit
code through unchanged. It never cleans or deletes anything.

Rules:

- Do not run bare `cargo build/check/test/clippy` in a worktree, and never export a
  shared `CARGO_TARGET_DIR` or `build.target-dir`. Two worktrees must not share a target.
- Never use the legacy shared target `~/.cache/emuwiz-cargo-target`. The wrapper
  refuses it (including through `--target-dir`).
- Never run `cargo clean` on, or delete, a target directory that is not yours. Another
  agent may be using it.
- The wrapper refuses to build when less than 8 GiB is free (`EMUWIZ_MIN_FREE_GB`).
  Free space first; do not lower the threshold to force a build on a full disk.
- Release scripts (`scripts/build-release.sh`, `scripts/compare-release-builds.sh`) manage
  their own target explicitly and are not affected.

Keeping builds warm (a target is only reused by the same worktree path):

- A new worktree means a new, cold target: every dependency compiles again (several
  GiB and many minutes). Nothing is being deleted; the cost comes from creating
  worktrees. For review, rebase and integration work, reuse an existing worktree you own
  (`git switch` / `git switch --detach <sha>`) instead of adding one per candidate.
- The target is keyed by the worktree path, so it is reused across commits, rebases and
  test runs in that worktree. Do not rename or move a worktree you are still building in.
- Incremental compilation is OFF by default (review, verification, integration and
  short-lived worktrees) and ON only in worktrees you designate once with
  `scripts/cargo-iso --designate-dev` (undo: `--undesignate-dev`). Order of precedence:
  `--incremental`/`--no-incremental`, then `EMUWIZ_CARGO_INCREMENTAL=1|0`, then the
  designation, then off. A designated worktree overrides an inherited `CARGO_INCREMENTAL=0`.
  Measured on `archivefs-gui --lib` tests: edit-to-rebuild 106 s -> ~41 s (2026-11-13), at a
  one-off ~5 min priming build and ~2x the target size, so designate only the worktrees you
  build in all day. **At most two worktrees may be designated in total across target roots**
  (`~/.cache` and `/mnt/nvme2` together, not two per drive: records reading `on` in every
  known `<root>.incremental-mode/`, counted under one shared lock;
  `EMUWIZ_CARGO_MAX_DEV_WORKTREES`, default 2):
  `--designate-dev` is refused (exit 3) at the limit. Prefer reusing an already designated,
  idle, coordinated worktree over designating a new one. Release and other non-dev profiles
  (`--release`, `--profile X`) are never incremental unless asked explicitly. Opt-in
  automatic designation of a new branch worktree on its first build:
  `EMUWIZ_CARGO_AUTO_DESIGNATE=1` (off by default; detached, release, `--sccache` and
  explicit choices are never designated; the limit applies). `--sccache` builds a designated
  worktree non-incremental; `--sccache` with an explicit `--incremental` is refused.
  `--print-target` shows the decision. CI and `scripts/build-release.sh` never go through
  `cargo-iso` and are unaffected.
- At most two `cargo-iso` builds run at once (`EMUWIZ_CARGO_MAX_BUILDS`, default 2; `0` = no
  limit), across all worktrees and target roots: a third waits on a lock and starts the
  moment a slot frees (no sleep loop; it says so once). This limits concurrent builds, not
  jobs per build. `--rust-analyzer` takes no slot.
- Debug mode is recorded per target and kept. A target with no compiler output to keep
  (new worktree, or retired with a verified receipt: `worktree-check --cargo-state-only`
  says CLEAR) builds
  with `--low-debug` by default: full debug info
  is ~93% of each test executable (measured on `verified_game_fixture`: 563 MB -> 37 MB;
  cold target 3.2 GB -> 1.5 GB, build 3m08s -> 2m06s). An existing target built before
  the record keeps its old behaviour. `scripts/cargo-iso --print-target` shows the mode.
- Switching mode (`--low-debug` / `--full-debug`) recompiles the workspace and keeps both
  copies until the target is retired, so never switch an existing worktree mid-task. Use
  `--full-debug` from the start only when you need a debugger or line-numbered
  backtraces; panic and assert messages give `file:line` either way.
- A shell that exports `CARGO_INCREMENTAL=0` (older `~/.bashrc` files do) recompiles a
  whole crate on every edit. `scripts/cargo-iso --incremental ...` (or
  `EMUWIZ_CARGO_INCREMENTAL=1`) turns it back on for that run. Measured on the
  archivefs-gui tests: edit-to-rebuild ~92-104 s without, ~26-33 s with, after a one-off
  ~390 s priming build, and the target roughly doubles in size. Use it in long-lived
  worktrees with plenty of free disk.
- `scripts/cargo-iso --sccache ...` (opt-in; or `EMUWIZ_CARGO_SCCACHE=1`) routes rustc
  through sccache with its own 2 GiB-capped cache (`~/.cache/emuwiz-sccache`, port 4241),
  keeps each worktree's own target, and forces incremental off (it cannot be combined with
  `--incremental`). Measured on `build -p archivefs-core` across two worktrees at different
  commits: 139 hits / 352 compiles on the second worktree and 173.7 s against 183.3 s with
  no cache, so about 5% - modest. A cold sccache run adds some overhead. Do not expect
  it to replace reusing a worktree's own warm target.

Shells that still carry the old shared target: some long-lived shells and agent
sessions started before this change inherited
`CARGO_TARGET_DIR=~/.cache/emuwiz-cargo-target` from `~/.bashrc`. `scripts/cargo-iso`
overrides it (and prints a one-line note), so using the wrapper is always safe. Bare
`cargo` in such a shell would still use the shared target, so do not use it. In an
interactive shell you can also run `unset CARGO_TARGET_DIR`. Once the global defaults are
removed (a separate, coordinated step), new shells no longer carry it.

### Development worktrees and full local test passes

- **New development worktrees build on `/mnt/nvme2`**, keeping the root disk free. Right
  after `git worktree add`, before the first build, create the worktree's ignored
  `.claude/settings.local.json` with
  `{ "env": { "EMUWIZ_TARGET_ROOT": "/mnt/nvme2/emuwiz-cargo-targets" } }`; check with
  `scripts/cargo-iso --print-target`, then `--designate-dev` if you build there all day
  (the two-worktree limit applies). Shell commands outside the agent session need the same
  `EMUWIZ_TARGET_ROOT`. Never repoint a worktree that already has a target: two same-named
  targets on different roots make `--finish-task` and the cleaner's `--only` refuse. The
  default root stays `~/.cache` (the only root the automatic cleaner covers).
- **Full local test pass:** `scripts/emuwiz-test-lanes` builds the workspace tests once,
  then runs the CI shard partition (`scripts/ci_test_shards.py`, full tier) from a shared
  queue in parallel lanes sharing one thread budget (default 2 lanes, 20 threads, leaving
  four CPUs free on larger machines; `-l`, `-t`, `-c` to change). It goes through
  `cargo-iso`, so the two-build limit applies. Measured on Saltbox (2026-11-27): 1,260 s
  against 3,253 s running the shards one after another; edit-to-rebuild of one
  archivefs-core line 392 s -> ~131 s in a designated worktree. Run it for a completed
  change, not after every edit.
- **Targeted tests:** keep the package selection the worktree was built with. After a
  `--workspace` build, run `scripts/cargo-iso test --workspace --lib -- <test filter>`
  (2 s); switching to `-p <crate>` changes feature unification and rebuilt 40 crates (7 min).
- **Keep `TMPDIR` under `/tmp`**: several sandbox tests require their temp files there
  (9 fail under `/mnt`). The `launch::amiga_hdf_working_copy` tests need about 77 GB free
  on TMPDIR's filesystem; below that they fail with "not enough free space", which is the
  machine, not the code.

## Coding sessions and code indexing

Start every coding session at the root of the worktree assigned to the task
(`cd <worktree> && claude`). Never start one in the home directory (`/home/davedap` on
the maintainer's machine), in a folder that holds several checkouts, or in a
subdirectory of the worktree unless you mean to (see below).

Why: Claude Code starts the `rust-analyzer` language server the first time a session
edits a `.rs` file with Edit or Write, rooted at the directory the session was started
in. Started from a home directory with 198 Cargo workspaces under it, one server loaded
all 198 and reached 24 GB of memory plus 20 GB of swap; three of them filled the
machine twice in one night (measured 2026-11-14).

The language server is off by default in this repository. `.claude/settings.json`
disables the `rust-analyzer-lsp` plugin for a session started at the root of a worktree
whose branch contains that file. Before the first `.rs` edit, `claude plugin list` run
from the directory the session was started in must say `disabled`. Search with
`grep`/`rg`. Take build and correctness evidence only from `scripts/cargo-iso check`,
`clippy` and `test`; nothing a language server reports counts as validation.

An enabled server rooted in one worktree loads only that workspace, but it is still
heavy: more than 6 GB within its first 30 seconds on this repository, and in that time
it compiled at least 0.5 GB of build scripts and proc macros with plain `cargo` into
`<worktree>/target`, outside `cargo-iso` and the Cargo budget. That is a cost to know
about, not permission to build there. `scripts/emuwiz-rust-analyzer` is the managed
route that keeps those builds in the `cargo-iso` target; the plugin uses it only when a
`rust-analyzer` link to it is first on the session's `PATH`, which is the owner's
decision and is not set up by this file.

When a task genuinely needs code navigation (go to definition, find references):

1. Treat it like a build. Tell the owner, or note it in the maintainer's coordination
   ledger (`COORDINATION.md`), first. One language server at a time on the machine:
   `pgrep -x rust-analyzer` must print nothing before you start.
2. Start that one session in a subdirectory of the worktree, for example
   `<worktree>/crates`. Claude Code reads `.claude/settings.json` only from the
   directory a session starts in, so that session alone has the plugin on. Check that
   `claude plugin list` run there says `enabled`. If it says `disabled`, the owner has
   turned the plugin off for every worktree on that machine: ask the owner, and do not
   enable it yourself. In that session the worktree root is outside the working
   directory: run repository scripts by path (`../scripts/cargo-iso …`; it finds the
   worktree itself) and expect approval prompts outside the subdirectory. Do not add
   the root with `--add-dir` or `/add-dir`: that loads `enabledPlugins` from its
   `.claude/settings.json`.
3. End that session when the task is done, then check that no `rust-analyzer` of yours
   is left: `ps -o pid,ppid,lstart,cmd -C rust-analyzer` (yours has your session's
   `claude` process as its parent). Stop a leftover of your own only by that verified
   PID. Never stop a language server that belongs to another session; ask its owner.

Do not use `claude plugin enable` for this. With `--scope local` it writes the main
checkout's `.claude/settings.local.json`, which every linked worktree reads, so it turns
the plugin on for sessions in every worktree. With `--scope project` it edits the
tracked file.

Know these limits:

- A session started in a subdirectory does not read `.claude/settings.json` and has the
  plugin on.
- A worktree whose branch does not contain `.claude/settings.json` still has the plugin
  on. It gets the file when its branch next takes `main` in the normal course; do not
  merge or rebase only for this. Turning it off for all existing worktrees at once (one
  `claude plugin disable rust-analyzer-lsp@claude-plugins-official --scope local`, which
  also turns it off in subdirectories) is the owner's decision.
- A session that was already running when a setting changed may keep the plugin. Only
  ending that session is certain; `/reload-plugins`, typed by the person at that
  session, is the documented alternative.
- `claude --settings '{"enabledPlugins":…}'` and `--plugin-dir` did not turn it on over
  the project setting (tested with Claude Code 2.1.325).
- This changes nothing in `cargo-iso`, `sccache`, the Cargo budget, or
  `~/.config/rust-analyzer`.
- On the maintainer's machine the plugin is also off for sessions started from the home
  directory (`~/.claude/settings.local.json`) and, since 2026-11-14, for every worktree
  of this repository, subdirectories included (the main checkout's
  `.claude/settings.local.json`). Each file has a backup beside it. The first only
  catches a stray session; it is not a reason to start one there.
- Never delete an existing `<worktree>/target` because of this section. Its owner and
  whether it is in use must be established first (see the Cargo cache release rules
  below).

## Temporary files

Use `tempfile::TempDir`, `/tmp/emuwiz-<task>...`, or a deliberate checked-in
fixture directory for generated test data. Never drop generated files in the
repository root. Do not add broad `*.bin`, `*.sys`, or wildcard ignore rules
that could hide legitimate fixtures.

## Storage hygiene (owner 2026-12-17, permanent)

The development machine's main disk must stay usable (aim for 250 GB free). These
practices apply to every agent and session. They protect the "treasure" first: Museum
discoveries, research, evidence, recipes, screenshots, tools, local commits and stashes,
unmerged work, real games, BIOS, saves and memory cards, production databases and
configurations, and useful backups and rollback versions. None of it is ever disposable.

1. **Preserve useful commits regularly.** Push work-in-progress commits to a branch (or
   `git bundle` them into your ledger folder with SHA-256s) as you go. A commit that
   exists only in a local reflog is not preserved.
2. **Reuse stable worktrees.** One worktree per line, reused between tasks. Do not create
   a new worktree for each small task; check for an existing one first.
3. **Release finished caches.** When a task is truly finished, run
   `scripts/cargo-iso --finish-task --task <own>`. Keep the warm cache of a worktree you
   still build in, so nothing is rebuilt from cold.
4. **Approved disposable categories are managed automatically**, with the existing hooks
   and checks unchanged: verified idle reproducible compilation caches, synthetic
   performance-test data, and obsolete merged worktrees (each after its reflog and
   worktree check). A new category needs one consolidated owner proposal.
5. **Preserve valuable research immediately** in permanent storage (versioned scripts,
   recipes and notes; large evidence in a private, backed-up folder with a checksum
   manifest). No permanent feature or recipe may depend on a temporary scratchpad path.
6. **Pin an active line's cache.** While a line is actively developing, pin its cache with
   `emuwiz-cargo-retention pin --reason active-development` and release the pin when the line
   stops. Only disposable compiler output is ever cleaned automatically; nothing else.
7. **No duplicate test environments.** Do not keep several copies of the same program
   bundle, profile clone or extracted game copy. Reuse a test profile instead of copying it
   again. Keep one preserved program set per accepted head and one scratch profile per
   active task, and record what remains.

## Commits

Keep one coherent responsibility per commit where practical. Report starting
and resulting SHAs. Do not push unless explicitly requested.

## Guard commands

`main.rs` growth is checked by:

```sh
scripts/check-main-rs-boundary.sh
scripts/check-main-rs-boundary.sh --base <sha>
```

The threshold is 30 net added lines in a diff. `main.rs` may shrink freely;
this is a ratchet, not a permanent maximum line count. An explicit conscious
exception is available with `EMUWIZ_ALLOW_MAIN_RS_GROWTH=1`; it prints a
warning and must not be used by CI by default.

The scope guard accepts exact paths or directory prefixes and can ignore
pre-existing dirt recorded in a baseline:

```sh
scripts/check-working-tree-scope.sh --write-baseline /tmp/emuwiz-task.txt
scripts/check-working-tree-scope.sh --baseline-file /tmp/emuwiz-task.txt \
  crates/archivefs-gui/src/navigation.rs \
  crates/archivefs-gui/src/tests/
```

If a required file is already dirty, do not work around the ownership boundary
by overwriting it. Stop and report the exact path and overlap.

## Proportionate risk policy (owner directive 2026-11-17)

This section takes precedence over any older process rule in this file that asks
for more review, testing or approval than it does. The owner explicitly accepts
reasonable, recoverable risk so that development is fast. A working application
matters more than process and paperwork.

| Risk | Examples | How to work |
|---|---|---|
| **Low** | UI work, ordinary fixes, tests, docs, inactive build caches, recoverable development artefacts (scratch fixtures, sandboxes, your own targets) | Implement, run the lightweight source checks, push, open a PR and merge it (head pinned) when CI passes. No separate approval, review, compile gate or local test run. |
| **Medium** | Recoverable application installs, database migrations with a backup, service changes | Take a backup or rollback point, then act on an existing owner approval for that kind of work. Don't ask again for every step. Report the rollback path. |
| **High** | Irreplaceable data, unique source, other people's collections, genuinely destructive operations | Keep the full safeguards: read-only by default, journal, backup, rollback and explicit owner approval. |

Stop doing:
- Independent reviews of low-risk changes. Keep them for high-risk preservation,
  filesystem, transaction and recovery code.
- Repeated full test runs. Run focused tests locally and let CI run the rest.
- Speculative investigations, research phases and plans that nobody asked for.
- Approval loops for steps the owner already approved, and handoffs that leave work
  half-finished.

These protections stay non-negotiable: game files and source archives are
read-only, real user data is never used for destructive tests, the HOLD lists and
guard hooks are never weakened or bypassed, no virtual input devices, stop only your
own processes, `gh pr merge --auto` only in the pinned form authorised in the CI section (own PR, required checks
and reviews passed, base protected `main`, no owner HOLD), and hints never become verified identity.

## Automatic repair and security policy

This policy applies equally to Claude Code and Codex. Automatic production
repairs apply to implementation tasks within their approved scope; they do not
authorise edits during read-only research or independent review. All existing
ownership, file-scope, Git, filesystem safety, testing and release requirements
remain in force. Task-specific restrictions still apply.

### Automatic defect repair

Investigate and repair bugs discovered within the assigned implementation scope.
When an error, failed test or security defect appears:

1. Determine the root cause.
2. Reproduce the failure using synthetic fixtures and capture pre-fix evidence.
3. Add a regression test that fails before the correction.
4. Implement the smallest safe correction.
5. Rerun the affected tests.
6. Continue until the defect is resolved or a genuine blocker is reached,
   subject to the attempt limit below.

Ordinary compilation errors and routine test failures do not require owner
permission to investigate, correct or retest within scope. Unrelated defects
must be reported rather than silently repaired outside the file-scope contract.

### Security and preservation first

Prioritise unexpected file deletion or overwriting, filesystem identity and
symlink races, database corruption and backup integrity, save-game preservation,
incorrect Undo or recovery results, stale user approvals, credential exposure,
unsafe temporary files, and misleading success messages.

Never weaken a security check just to make tests pass. Never remove a failing
test without a justified replacement that preserves its safety coverage.
Keep credentials out of fixtures, logs, command lines and reports. If safe
operation cannot be demonstrated, fail closed rather than claim success.

### Avoid endless repair loops

Allow at most three focused implementation attempts per defect. Track each
focused correction and its affected retest as one attempt. If the defect remains,
reconsider the underlying architecture instead of stacking additional checks or
resetting the count by renaming the defect.

Document the evidence, unresolved root-cause questions and design options. If
the design requires a substantial change, request owner approval before that
change. Do not keep rewriting unrelated code or exceed the approved scope.

### Independent review stays independent

When explicitly assigned a READ-ONLY INDEPENDENT REVIEW, do not modify the
candidate or perform production repairs. Reproduce suspected defects using
isolated fixtures or a separate harness, subject to the review's restrictions.
Report exact evidence and source locations, return PASS, PASS WITH CONDITIONS
or FAIL, and recommend the smallest safe correction.

The implementation owner, not the reviewer, performs production repairs.
Security-sensitive fixes require independent re-review of the exact final
commit; approval of an earlier version does not cover subsequent changes.

### Ownership and isolation

Before editing, check current Git state and active file ownership in addition
to the existing worktree and file-scope checks. Never overwrite another agent's
dirty work, and respect existing worktree boundaries.

Use `scripts/cargo-iso` for Cargo operations and private HOME/XDG/TMP/application
roots for tests. Never test destructive operations on real user data, including
libraries, databases, saves, profiles, installations or approval files. Use an
existing appropriately owned worktree when suitable; create an isolated worktree
only when needed. Do not create duplicate Cargo caches for the same worktree or
unnecessary build caches for documentation-only work.

### Cargo cache release and worktree removal order

Finishing a Cargo command is not finishing a task. When your task is done, **while the
worktree still exists**, run from it:

```
scripts/cargo-iso --finish-task --task <short-name>
```

A final `scripts/task-postcheck.sh` invocation can instead include
`--complete-task <short-name>`; it releases ownership only after the scope and integrity
checks succeed. Use this option only for conclusive task completion.

This releases the worktree's Cargo cache for automatic retirement (idempotent; pins remain).
The release refuses while a `cargo-iso` build holds the target's shared lifecycle lock; retry
after it exits. It reports whether the worktree may be removed. Keep the
worktree until `scripts/emuwiz-cargo-maintain worktree-check <worktree>` reports `CLEAR`.
Retirement verifies ownership from the source worktree, so removing the worktree first
strands the cache for manual cleanup. There is no mandatory inactivity delay. Release only
when the task is conclusively completed, promoted or explicitly abandoned, required commits
and evidence are preserved, and no agent owns or expects to reuse the target. Age alone
never authorises retirement. All process, open-handle, executable, pin, owner, path identity,
symlink/mount, approval and audit gates remain mandatory. Never release the running GUI target. The check never removes anything. There is no automatic hook into `git worktree
remove`; any cleanup workflow must call `worktree-check` before removing a worktree.

The explicit exception for a genuinely absent historical target is
`scripts/emuwiz-cargo-maintain worktree-reconcile <worktree> --remove`. This separate
command repeats independent Git, ownership, pin and host-process checks under lifecycle
locks and removes only the checkout; old cache retirement remains `UNKNOWN`. Never
substitute a saved reconciliation result for fresh authorization. See the legacy
reconciliation section of `docs/CARGO_CACHE_RETENTION.md`.

### Automatic completion

Within the approved implementation scope, continue through:

Implementation → Tests → Repair → Retest → Local commit → Report.

Stop only for genuine safety, ownership, scope, evidence or architectural
blockers, including an unresolved defect requiring architectural reconsideration
after the attempt limit. Explain the blocker and the evidence or decision needed
to proceed. Read-only assignments retain their own review/report completion path.

Low-risk work (see "Proportionate risk policy") is pushed, opened as a PR and
merged with its head pinned once CI passes, without separate permission. Releases,
installs and dangerous operations still need owner approval, and an existing
approval for that kind of work covers every step of it.

### Reporting

At completion, report the defects discovered, root causes, repairs implemented,
new regression tests, final test results, remaining limitations, exact local
commit SHA, and whether independent review is required. Distinguish independently
executed validation from reported or proposed tests. If blocked, state what
remains unresolved and do not claim completion.

Every report for a task that built with `scripts/cargo-iso` must also state the
Cargo release outcome: either `scripts/cargo-iso --finish-task --task <short-name>`
was run from the worktree (quote its result and the `worktree-check` verdict), or
the target is intentionally kept (open PR, unmerged or dirty work, pin) with the
reason. Unreleased targets are never auto-retired and are the main cause of the
Saltbox SSD filling up (2026-11-05 incident: 114 GB of IDLE targets unreleased).

## Batched development and CI efficiency (owner 2026-12-17, permanent)

Batched development with stacked pull requests is the default for every agent and
every new session. Its aim is more finished functionality with fewer redundant builds,
fewer CI cycles and less waiting. It adds no approval gate and keeps every required
check, CodeQL, branch protection, data protection and the owner's approval for
production installation unchanged. Never manufacture a passing check.

1. **Batch related work.** Group related improvements (GUI wording, icons, compatible
   data additions, one feature's follow-ups) into one coherent batch. Keep each commit
   meaningful and separately identifiable so a problem can be isolated and reverted.
2. **Stack dependent stages.** Build the next stage on the previous stage's branch and
   make that branch the PR base. Open a stacked PR that waits on its base as a DRAFT
   (drafts skip the expensive test jobs), mark it ready when its base merges, and
   retarget it to `main`. A PR whose base is not `main` is never armed with `--auto`.
   Never idle waiting for a base: start the next stage.
3. **Integration branches for independent changes.** Compatible independent changes go
   into one `integration/<theme>-<n>` branch cut from `main`. A PR into an integration
   branch needs only the cheap checks (formatting, scope, `scripts/security-scan.sh`)
   and merges at once (the pinned form without `--auto`). One PR from the integration
   branch to `main` then runs the full required CI and CodeQL once on the combined
   candidate and merges on green by the pinned `--auto` form.
4. **Merge on its own when faster.** Urgent fixes, fixes to a failure shared by every
   branch, and a finished feature that would otherwise wait on unrelated work may merge
   individually.
4a. **GitLab is the primary development test platform (owner 2026-12-17).** GitHub's CI runs
   only for pull requests into `main`. A draft, a stacked PR or a PR into an integration
   branch is linted, built and tested on GitLab automatically (no label to remember; see
   `docs/GITLAB_CI.md`): read the `gitlab/lint`, `gitlab/build` and `gitlab/test` statuses on
   the head, and use `gitlab-ci dev build|test|lint <PR or SHA>` for a one-off. Do not wait in
   a local build queue for a result GitLab can give. The statuses are advisory; GitHub's
   required checks still decide merges. Use the label `gitlab-skip` only to opt one PR out.
5. **No repeated validation.** Use cheap targeted checks while developing. Do not push
   once per small change: one push per review round. Do not restart a successful run.
   Do not merge `main` into a branch just to refresh it; merge it once, together with
   your next real change, when you need a shared fix. Fox and GitLab are optional tools
   and never a mandatory twin of GitHub's validation of the same unchanged code.
6. **Failures.** Find the failing commit, not just the failing PR. Fix a shared failure
   centrally once (the owner of that registry or table, or ORACLE), then tell every
   affected developer in the same turn. Split healthy work away from a failing change,
   keep validated work, and rerun only the failed jobs for an infrastructure failure
   (`gh run rerun <run-id> --failed`). A rerun reuses the old merge ref, so a branch
   that needs a fix merged to `main` since then must merge `main` once, not only rerun.
7. **Measure.** ORACLE keeps the baseline and the current figures (CI runs, runner
   minutes, cancelled runs, queue waits, time from implementation to merge, time between
   preview builds) in `~/emuwiz-audit-ledger/2026-12-17-batching/`, produced by the
   `ci-usage-report.py` kept there.

## AI Agent Efficiency and Usage Policy

This is the canonical usage policy for both Codex and Claude Code. Apply it
alongside all existing safety, permissions, filesystem, Undo, journal and Git
rules; efficiency never overrides those guarantees.

1. Assign one implementation owner per task and file set. Never let two agents
   modify the same files concurrently.
2. Default to one active implementation agent per task. Use additional active
   implementers only for explicitly authorised parallel work with disjoint file
   sets. Do not launch subagents automatically for routine work. Reserve
   independent review for high-risk preservation, filesystem, transaction and
   recovery changes, or an explicit review requirement. Low-risk changes get none.
3. Never repeatedly poll builds, process lists, logs or Cargo locks using AI
   model turns. Use bounded shell waiters that write completion status and
   results to disk; inspect the result after completion or the bounded timeout.
   Run long builds in the background and wait for the completion notification
   instead of foreground `sleep`/`until` loops. For GUI automation never use a
   fixed `sleep 90`-`sleep 120` before a screenshot or click: wait on a condition
   with `scripts/qa/gui_wait.py` (`--window NAME --stable 2`, `--window-gone`,
   `--log FILE --pattern RE --new-only`, `--pid-exit PID`, bounded `--timeout`),
   or `xdotool search --sync`.
4. GitHub's required CI is the primary compiler and validator (owner 2026-12-11). Local
   builds, Fox and GitLab are optional tools for a demonstrable advantage, never a
   compulsory stage; don't repeat the full suite locally.
5. Reuse successful test and review evidence. Repeat it only when subsequent
   changes invalidate that evidence; safety-sensitive changes still require
   independent review of the exact final commit.
6. Read source selectively. Avoid repeatedly loading unchanged files, full logs
   or enormous diffs into context.
7. Keep command output concise. Save full diagnostic logs to disk and show only
   relevant errors, summaries and test totals.
8. After two unsuccessful attempts at the same approach, diagnose the underlying
   cause and change strategy instead of blindly retrying. The existing maximum
   of three focused correction/retest attempts per defect still applies; a
   strategy change does not reset it.
9. When changing tasks or replacing a large session, preserve a concise handoff:
   worktree, branch, HEAD, dirty files and ownership, completed tests and their
   candidate, blockers, and the next action.
10. Avoid excessive planning, speculative investigations, redundant documentation
    and unnecessary agent-to-agent status chatter.
11. Use appropriately priced models and reasoning levels for routine tasks when
    model selection is available and authorised. Reserve expensive reasoning for
    difficult or safety-sensitive work.
12. Avoid overlapping full builds. `cargo-iso` lets at most two builds run at once and
    queues the rest; do not bypass it (`EMUWIZ_CARGO_MAX_BUILDS=0`) to jump the queue.
    Respect worktree-specific Cargo targets and retention rules.
13. Never sacrifice correctness, required independent safety review, final
    validation or preservation guarantees to save usage.
14. Do not start a new development campaign while assigned work is unfinished
    unless explicitly authorised.
15. After the lightweight source checks (format, scope, security/credential scan; no
    compile, Clippy or test run is required before a push, owner 2026-12-11), push
    (low-risk work is pre-authorised; see "Proportionate risk policy"), open/update the PR, and verify CI targets the exact reviewed head. Then
    (owner policy 2026-11-17):
    - Arm the pinned auto-merge when you open an eligible PR (form below); GitHub merges it
      when the required checks pass, so nothing needs to watch it.
    - For an authorised long-running job, monitor with sensible cadence: first check
      after about 10 minutes, then every 5 minutes, until it finishes or a defined
      timeout. On the maintainer's machine this is exactly one
      `~/.claude/bin/ci-wait pr <N> --repo OWNER/NAME --sha <full head>` run in the
      background, which enforces that cadence, the timeout and one monitor per PR.
    - Never use `gh run watch`, `gh pr checks --watch`, hand-rolled `sleep`+`gh`
      loops, a loop around the monitor, duplicate monitors, repeated log polling or
      artifact downloads; a guard hook denies them. This applies equally to subagents.
    - When CI passes, complete an already-authorised merge only after verifying the
      exact head SHA, the required checks and the merge state on GitHub.
    - Branch freshness is NOT required (owner 2026-12-10): `strict_required_status_checks_policy`
      on the "Protect main" ruleset is false. Do not update, rebase or re-validate a branch
      solely because another PR merged first; a PR whose required checks (CI gate and the
      CodeQL checks) passed on its own head merges. Never restore strict freshness
      automatically. Agents may enable the pinned auto-merge
      (`gh pr merge <N> -R EmuWiz/emuwiz --auto --merge --match-head-commit <full head SHA>`)
      on their own PRs without asking the owner when required checks and reviews pass, the
      base is protected `main` and no explicit owner HOLD exists. If an integration
      regression reaches `main`, investigate and promptly fix or revert the offending
      change. `main` keeps being fully validated, and an exact commit that failed validation
      is never installed. Merge queue activation, repository transfer and removal of
      required CodeQL checks need separate owner approval.
    - When CI fails, report the actual failure (failing job and log excerpt) instead
      of checking again.
    - Before a release or an installation, run `scripts/require-validated-commit.sh <full commit>`;
      a refusal is final until those checks have run and passed on that commit.
    Never claim green CI early or merge without approval; all security, preservation,
    reproducibility and exact-head merge protections remain mandatory.

### Completion standard

DONE means the assigned scope is fully implemented; Core and Blue are connected
where applicable; realistic user journeys are tested where applicable; confirmed
in-scope defects are fixed; relevant final checks pass on the exact candidate;
and independent review is complete where safety risk justifies it.
Documentation-only changes use formatting, scope and consistency checks rather
than Rust builds or application journeys.

For authorised integration tasks, DONE also requires a normal push and verification
of the exact SHA on GitHub main. Without explicit push permission, report a local
candidate awaiting authorised integration rather than claiming integrated DONE.
Never force-push or bypass existing promotion and preservation safeguards.

DONE also requires the Cargo release step from "Cargo cache release and worktree
removal order" once the work is merged, promoted or abandoned. This is a release
request only; it does not weaken any retention safeguard, pin or ownership check.
