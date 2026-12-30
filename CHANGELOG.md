# Changelog

## [0.34.0] - 2026-12-30

### Features

- A `.worktreeinclude` file at the repository root now chooses which gitignored files a new workspace gets. Patterns use gitignore syntax, and matching gitignored paths are copied at any size. It replaces the default copy, including project `copy` entries, so a repository that already has the file for another tool gets its dependency folders only if it lists them. With no file, nothing changes. An empty file copies nothing. A file that cannot be read or parsed, or whose pattern leaves the repository, is reported in one line and the default copy is used. Nested repositories, `.git`, `.jj` and links that lead outside are left out.
- `workon create --for TEXT` (repeatable) stores short opaque labels in `.workon.json` under `for` (up to 20 labels per workspace, up to 200 characters each, no control characters; duplicates are stored once). Older `.workon.json` files without `for` keep working, and older versions of workon can read the new files.
- `workon for [WORKSPACE]` prints a workspace's `for` labels one per line. `--add TEXT` and `--remove TEXT` edit them under a lock while keeping `meta_sha256` valid.
- `workon list --json` includes `for` for every workspace (an empty array when unset), and `workon list --for TEXT` keeps only exact matches (with or without `--json`).
- `workon destroy WORKSPACE --json` prints one JSON object on every outcome (`ws_id`, `removed`, `already_gone`, `bookmark`, `reason`, `saved`, `dropped`, `kept`) while keeping exit codes unchanged and listing them in `workon destroy --help`. Destroying a workspace that is already gone now exits 0 and says so.

## [0.33.2] - 2026-12-29

### Fixes

- `workon destroy` refreshes a stale jj working copy with `jj workspace update-stale` before recording it, finds any recovery commit jj creates for differing files, and saves it under `workon/<ws_id>-<id>` instead of keeping the workspace.
- `workon destroy` no longer treats an empty, undescribed single-parent `@` that only inherits a conflict from an already-saved parent commit as unsaved work. Partial conflict resolutions or file edits in `@` are still saved first.

## [0.33.1] - 2026-12-29

### Fixes

- A workspace created from inside another workspace links git at the repository's common git directory, so git works there. If that link cannot be made, create says so in one line and leaves no `.git` file.

## [0.33.0] - 2026-12-29

### Features

- New workspaces copy only installed dependency trees (`node_modules`, `vendor/bundle`, Composer/Go/Cargo `vendor`, `.venv`/`venv`, Mix `deps`, CocoaPods `Pods`) and small ignored configuration files (`.env*`, `config/*.key`, and local settings up to 64 KiB) instead of every gitignored file. Logs, databases, caches, temporary files and build output stay behind, and workon prints one line with the count and size of skipped ignored files.
- A project that needs extra ignored files or directories lists them under `[projects."<path>"].copy` in `~/.config/workon/config.toml`. `--skip-copy-ignored` and `--skip-copy` work as before.
- `workon destroy` accepts a workspace folder that was renamed or moved aside. It reads the workspace identity and original path from `.workon.json`, saves commits and unsaved edits under `workon/<ws_id>`, forgets the jj workspace or git worktree, and still refuses anything that is not a workspace of ours or a folder outside `~/.worktrees` unless its record names one inside.

## [0.32.1] - 2026-12-26

### Fixes

- `workon list` is much faster with many workspaces: about 1.5 seconds instead of 234 for 1,700 of them.

## [0.32.0] - 2026-12-24

### Features

- `--mux rex` and `WORKON_MUX=rex` run sessions in [Rex](https://www.superlogical.com/rex). `workon` shows the session in the Rex app, which uses Remote Control.

### Fixes

- `send`, `exec` and `attach` with `--mux` pass everything after `--` through unchanged. Before, `send --mux tmux -- --help` failed, and `exec --mux tmux REF -- CMD` also passed `--mux tmux` to `CMD`.
- Commands that workon suggests now include `--mux` when you need it, so you can copy and run them as shown.
- `workon destroy` no longer re-registers a workspace that jj has already forgotten. This happened with jj 0.45.1.

## [0.31.1] - 2026-12-24

### Fixes

- `workon destroy` no longer loses files written since the last jj command. It records them first, then saves them with the rest of the unsaved work.
- A workspace is kept when workon cannot record it, check it for unsaved work or save it, and the error says why.
- `workon destroy` moves new files too large to save to `~/.worktrees/.kept/<ws_id>/`, saves the rest, and no longer stops for them. In a jj workspace the limit is your `snapshot.max-new-file-size`; in a git worktree, untracked files over 1 MiB are moved too instead of committed. `--json` adds `kept`.
- When the files change while the `[Y/n]` question is open, workon asks again about the files as they are now, three times at most, instead of stopping.
- When a workspace is kept, the error says how to look at the files (`cd`) and how to delete them with the workspace (`destroy --no-save`), and lists files jj did not record one per line. A `before-destroy` refusal is unchanged.
- Deleting without saving (`--no-save`, or answering `n`) names the files jj never recorded, which cannot be recovered. In a git worktree it no longer points at `jj log`.

## [0.31.0] - 2026-12-22

### Features

- `workon --workspace` and `workon create` take `--skip-copy PATH` (repeatable), which leaves one gitignored file or directory out of the copy. `skip_copy` in `~/.config/workon/config.toml` is the same list for every new workspace. Everything gitignored is still copied by default. ([#9](https://github.com/michaeldhopkins/workon/issues/9))
- With a skip list, `create --json` adds `skip_copy`: `{ entry, matched }`.

### Documentation

- The README says what a new workspace copies, `.env` files, keys and local databases included.

## [0.30.1] - 2026-12-07

### Fixes

- Update serde_json to 1.0.157.
