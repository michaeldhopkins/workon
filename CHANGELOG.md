# Changelog

## [0.37.0] - 2026-12-30

### Features

- A gitignored file is work: `unmerged` is not 0, and `destroy` moves it to `~/.worktrees/.kept/`. It is not when it is the same as the project's copy now, workon's setup made it and it is unchanged, its directory carries a `CACHEDIR.TAG` or is `target`, `node_modules` or `vendor/bundle` beside its manifest, or the project names it.
- A project names what is disposable in a committed `.workon-disposable`, one exact path or name per line.
- DRAFT. `list --json --no-count` lists every workspace without counting `unmerged`, and `--count <WS>` counts only those named; the rest read `null`, `not-counted`.
- A repository inside a folder no longer keeps it when everything in that repository is on a remote on another machine. A loopback address, or one git rewrites to a folder, does not count. A bare repository inside is noticed.
- A folder jj has forgotten, or whose repository is gone, is removed when that loses nothing, and is otherwise kept with its files named.

### Fixes

- A folder is kept when the directory git keeps for it holds something only it has, such as the repository of a deinitialized submodule, and when a directory inside it looks like a repository but has a linked `objects` or `refs`.
- This machine's own hostname, and the other names of the loopback address, are not taken for a remote on another machine.
- `destroy` keeps a folder when a file is written, or a directory moved in, after it has started reading it.
- `destroy` no longer sets jj up in a project that has none. A git worktree made by hand in one is refused with nothing changed, or removed with `--no-save`.
- A `.workon.json` written by workon 0.24 to 0.31 is known as workon's own while it is byte for byte what those releases wrote.
- `unmerged` is `changed` when jj records a commit in a folder while it is being judged.
- Finishing a stopped removal keeps files moved in with an old modification time, runs the `before-destroy` hook, and keeps the record when the folder cannot be put back. A file written after the work was saved keeps the folder, whatever it is called. An unreadable removal record is named, and one naming a folder outside `.deleting/` is not followed.
- `list` shows every removal that did not finish, with its labels, and a `removal` field in its JSON. Before, the workspace was missing from the list, so a program that looked for it there never finished it. `destroy <ws_id>` also reaches one whose old path has been taken again.

## [0.36.1] - 2026-12-30

### Fixes

- `unmerged` no longer reads 0 for a commit made with git in a jj folder and then left, or for one kept by a rebase that was aborted. A git worktree with no reflog is `history-unread`, and a folder whose `HEAD` or reflog changes while it is judged is `changed`.
- A folder with another repository inside it, ignored or tracked, is `nested-repo`, and `destroy` keeps it unless given `--no-save`.
- A repository jj cannot load no longer empties `list`: its folders are listed, with `unmerged` null, and the others as usual.

## [0.36.0] - 2026-12-30

### Features

- `list --json` and `destroy --json` carry `unmerged`: the commits in a folder that the trunk does not hold, plus one for uncommitted work, or `null` with a word in `unmerged_unknown` when it could not be told. The trunk is the local `main` or `master`, the remote's, and the one `create` branches from. A commit whose change merges into the trunk without changing anything (rebased, duplicated or squashed there) is not counted. The listing snapshots no working copy and fetches nothing.

## [0.35.0] - 2026-12-30

### Features

- `require_for = true` in `~/.config/workon/config.toml` makes `create` and `workon -w` refuse to start without `--for` (exit 2). workon has no regular-expression dependency, so `for_prefix_number = "P"` requires each label to be that prefix followed by digits only. `workon for --add` checks it too. A prefix that cannot be used is an error naming the config file, and a `[projects]` table cannot turn the setting off.

## [0.34.1] - 2026-12-30

### Fixes

- A `workon destroy` that was stopped partway, by a crash or a delete that failed, is finished by running it again. The folder is moved to `~/.worktrees/.deleting/` before the repository forgets the workspace, and a file written there afterwards is not deleted without `--no-save`. Every command names an unfinished removal and the command that finishes it.
- `workon destroy` finishes when its output is closed, as in `destroy … | head`.
- Saving again in a git worktree moves the `workon/<ws_id>` branch forward instead of failing because it exists.
- `workon run --command` waits for a new zellij session's shell before typing. zellij dropped text sent earlier and reported success.
- `workon destroy NAME` finds a folder of that name under the workspaces folder, including one that starts with a dot. A name that is not there says it was not found.
- The commands `workon` prints work from any directory: they give paths, and `jj` and `git` commands name the project.
- A git worktree whose entry under `.git/worktrees` is gone can be removed with `--no-save`.
- A repository can list paths in `.workon-nocopy`, one relative path per line and no globs. Those paths are never copied into a workspace, however deep, even when `.worktreeinclude` or a project `copy` entry would take them. workon prints `Left out <path> (named in .workon-nocopy)` for each one it leaves. A file it cannot read or parse, or a name with `[` that is not there, copies no gitignored files.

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
