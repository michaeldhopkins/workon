# Changelog

## [0.37.0] - 2027-01-01

### New

- `workon destroy` keeps an ignored file that exists only in the workspace. It moves the file to `~/.worktrees/.kept/` before deleting the folder. Files that match the project's copy, and rebuilt folders such as `target` and `node_modules`, are deleted as before.
- A project can list files that are safe to delete in `.workon-disposable`, one path or name per line.
- A project can list files that must never be copied into a workspace in `.workon-nocopy`, one path per line.
- `workon list --json` and `workon destroy --json` have a new field, `unmerged`. It says how much in a workspace isn't on the main branch. `0` means deleting the workspace loses nothing. `null` means workon couldn't tell, and `unmerged_unknown` says why.
- `workon list --json --no-count` skips that check, and `--count <WS>` checks only the workspaces you name. A long list is much faster this way.
- `require_for = true` in the config file makes `workon create` and `workon -w` refuse to start without `--for`. Add `for_prefix_number = "P"` to accept only labels such as `P12`.

### Fixed

- If `workon destroy` is interrupted, running it again finishes the job. Until then, `workon list` shows the workspace and other commands tell you how to finish.
- `workon destroy` keeps a workspace if a file is written to it while it is being deleted.
- `workon destroy` keeps a workspace that has another repository inside it, unless everything in that repository has been pushed to another machine.
- `workon destroy` can remove a workspace whose project was deleted, if that loses nothing.
- `workon destroy` with a name that doesn't exist now says it wasn't found and exits with 1.
- One repository that can't be read no longer makes `workon list` come back empty.

## [0.34.0] - 2026-12-30

### Features

- A `.worktreeinclude` file at the top of a repository chooses which gitignored files a new workspace gets. It uses gitignore syntax and replaces the default copy, so list dependency folders such as `node_modules/` if you want them. Without the file, nothing changes. An empty file copies nothing.
- `workon create --for TEXT` records what a workspace is for. `workon for` shows or edits those labels, and `workon list --for TEXT` finds workspaces by label.
- `workon destroy --json` now prints a result every time, including when the workspace is kept. Destroying a workspace that is already gone succeeds and says so.

### Fixes

- `workon destroy` no longer keeps a workspace because its jj working copy was out of date. It updates the copy first and saves anything it finds.
- `workon destroy` no longer mistakes a conflict you already saved for unsaved work.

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
