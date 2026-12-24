# Changelog

## [0.32.0] - 2026-12-24

### Features

- `--mux rex` and `WORKON_MUX=rex` run sessions in [Rex](https://www.superlogical.com/rex). `workon` shows the session in the Rex app, which uses Remote Control.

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
