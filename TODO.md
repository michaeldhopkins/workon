# TODO

## Two line scanners still disagree with the structural matcher

`Config::parse` now has the layout parsed, and `count_panes_running` /
`inject_into` decide things structurally. Two older scanners still read the same
layout as *text* and can therefore contradict them:
`layout::command_in_line` (behind `focused_command`) and `deps::extract_commands`.

Concrete divergences, all currently possible:

- `pane command=r#"claude"# focus=true` — structural: matches. Line scan: finds
  nothing, so `focused_command` returns `None`, the session-mismatch guard
  (`src/session.rs`) silently passes, and `deps::check_all` never checks that
  `claude` is on PATH.
- `pane command="clau\u{64}e"` — structural: `claude`. Line scan: the literal
  `clau\u{64}e`, so `deps::check_all` hard-fails on a valid config.
- `// pane command="claude"` alongside a real `pane command="opencode"` —
  structural: no match. Line scan: yields `claude`, demanding it on PATH, and
  with no `focus=true` the fallback picks the commented-out pane as focused,
  producing a bogus layout-mismatch bail.
- `pane command="vim" command="claude"` — KDL says last wins, so zellij runs
  `claude`; the line scan resolves `vim`.

These predate the agent block (both scanners are documented as deliberately
naive), so this isn't a regression — but the justification in `src/deps.rs`
("a real KDL parser would be overkill") no longer holds now that `Config` holds
a `KdlDocument`. Derive the focused command and the dependency list from that
document and the whole class disappears.

## `workon attach` mints a session id it then throws away

Pre-existing, noticed while moving the agent knowledge into config. `cmd_attach`
(`src/workspace.rs`) calls `attach(&ws, &cfg, None)`, so `session_layout` mints a
fresh session id and injects it, then discards the return value. Re-attaching a
persistent workspace therefore starts the agent on a *new* session each time,
orphaning the previous transcript, and prints no hint for recovering it. Either
persist the id in `.workon.json` and reuse it on attach, or accept the fresh
session and say so. Decide before adding more session-id surface area.

## Agent generalization

The `workon { agent ... }` block moved an agent's *arguments* into config data.
Three Claude-specific behaviors are still hardcoded, deliberately: there is only
one real data point to generalize against, and guessing a second agent's shape
would bake in the wrong abstraction.

- **Transcript migration.** `migrate_claude_session` (`src/workspace.rs`) scans
  `~/.claude/projects/` for `<session_id>.jsonl` and copies it into a directory
  named by `encode_claude_project_path`. It runs only when the declared agent is
  `claude`. Generalizing means expressing one vendor's storage layout as config
  (a path template, plus its path-encoding scheme) — worth doing once a second
  agent needs it, not before.
- **Workspace trust.** `provision` calls `claude_trust::approve_workspace`
  unconditionally, writing `~/.claude.json` even for a config that drives codex
  or no agent. Harmless (best-effort, ignored on error) but untidy; it should be
  gated on the declared agent once `provision` has the parsed config.
- **`--remote-control`.** The block can already express it —
  `new "--remote-control" "{name}"` — but there is no `{name}` placeholder yet,
  and plain (non-`-w`) sessions never inject at all: `Config::resolve` is called
  without args, and only the workspace flow reaches
  `resolve_with_agent_args`. Wiring remote control means adding a `{name}`
  expansion and an injection point on the plain path. Decide one spelling for
  `{name}` first — the `-w` flow would supply the capitalized tab name
  (`My-app`) while a plain session supplies the project dir name
  (`my-app`), and those should not diverge on a phone screen.

## The generated `postgresql://` URL names no driver

SQLAlchemy 2.1 changed what a bare `postgresql://` means: it now loads psycopg
(v3) where 2.0 loaded psycopg2. The Alembic fixture broke on exactly this in CI
on 2026-09-27 (it installed only psycopg2-binary and resolved SQLAlchemy 2.1.1);
the fixture is now pinned. A real project on SQLAlchemy 2.1 that still uses
psycopg2 gets the same failure from the `DATABASE_URL` workon writes, because
workon replaces the project's URL, driver suffix and all. Options: keep a
`+driver` suffix from a URL the project already configures, or read which of
psycopg/psycopg2 the venv has. Undecided; `run_step` at least prints the failure
now.

## Multiplexers beyond zellij, tmux, zmx, and Rex

workon drives zellij (the default), tmux, zmx, and Rex. `--mux` or `WORKON_MUX` selects one. Headless `run`, `send`, `history`, and `wait` work on all four. The spellings `create --background` and `logs` were not added.

Still to do:

- Test by hand, with the Rex app open, that `workon --mux rex` shows the session, inside a Rex terminal and outside one, and what it says with Remote Control off.
- GNU screen, herdr, WezTerm, kitty, and shpool. Each one needs the same end-to-end test before workon claims it.
- tmux split direction, pane percentages, and `remain-on-exit`.
- One layout model in place of the two line scanners above, so every multiplexer sees the same panes.
- A `mux` key in a workon config, beside the flag and `WORKON_MUX`.
- zmx labels, and `zmx wait` instead of polling history. herdr's agent wait, once herdr is a backend.
- Persist the multiplexer, `created_at`, and the agent session id, and reuse that id when `attach` opens the workspace.
- Live multiplexer state on `workon list`.
- The gitignored workspace context file the agent reads.
