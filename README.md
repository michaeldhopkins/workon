# workon

workon creates jj and git workspaces: extra copies of your project, one per change, for you or a coding agent to work in.

Each one starts with the files a new checkout is missing, such as `.env` and `node_modules`. Rails projects get their own development and test databases, and supported Django, Laravel, Phoenix, Prisma, Alembic and EF Core projects get their own test database.

`workon destroy` saves your commits, drops those databases and deletes the copy.

## Dependencies

- A terminal multiplexer: [zellij](https://zellij.dev/) by default, or one of the others under [Multiplexers](#multiplexers)
- [git](https://git-scm.com/) or [jj](https://martinvonz.github.io/jj/) - For `-w` and `create`. With jj installed, workspaces are jj workspaces (a git-only project is set up as a colocated jj repository); without it they are git worktrees.

The remaining dependencies are derived from whichever config you launch. The default config requires:

- [claude](https://claude.ai/code) - Claude CLI
- [branchdiff](https://github.com/michaeldhopkins/branchdiff) - Git/jj diff TUI

A different config (see [Custom configs](#custom-configs)) may require different binaries — workon will detect them by parsing the active layout and tell you what's missing.

## Multiplexers

zellij is the default. `--mux` or `WORKON_MUX` picks another: `tmux`, `zmx`, or `rex` ([Rex](https://www.superlogical.com/rex)). `run`, `send`, `history`, and `wait` work with all four.

Rex shows sessions in its app, not in your terminal. Turn on Remote Control in the app's settings; `workon` then opens the session there and returns when the session ends.

## Installation

```bash
brew install michaeldhopkins/tap/workon
```

Or build from source:

```bash
cargo install workon
```

## Usage

workon always operates on the **current directory** — `cd` into your project first.

```bash
workon                       # open the current directory with the default config
workon --new-session         # force new session (destroys existing)
workon --name api            # name the session "api" instead of the directory name
workon -w                    # ephemeral jj workspace (parallel session)
workon -c opencode           # open with the "opencode" custom config
workon -w --name fix-bug -c opencode  # named workspace using a custom config
```

The session is named after the current directory by default. Pass `--name` to
override it — handy for running a second session of the same project under a
distinct name. With `-w`, `--name` also labels the worktree and the saved bookmark.

## Workspace mode (`-w`)

Creates an ephemeral jj workspace in `~/.worktrees/` for running a second independent session on the same repo. The workspace is cleaned up when the Zellij session closes.

What it does:
1. Initializes jj (colocated) if the project only has git
2. Creates a jj workspace branched from trunk (main/master)
3. Clones installed dependency trees (`node_modules`, `vendor/bundle`, Composer/Go/Cargo `vendor`, `.venv`/`venv`, Mix `deps`, CocoaPods `Pods`) and copies small ignored configuration files (`.env*`, `config/*.key`, and local settings up to 64 KiB) using APFS `clonefile(2)` on macOS and reflink fallback via [clonetree](https://crates.io/crates/clonetree)

   Logs, databases, caches, temporary files, build output and other large ignored files stay behind, and workon prints one line with the count and size of what it skipped. To copy extra ignored files or directories for one project, list them by project path in `~/.config/workon/config.toml`:

   ```toml
   [projects."~/projects/my-app"]
   copy = ["target/debug", "data/seed.sqlite3"]
   ```

   A `.worktreeinclude` file at the repository root replaces all of the above for that repository: the default dependency trees and configuration files, and any project `copy` entries. Patterns use gitignore syntax, and only gitignored paths that match are copied, at any size. A repository that already has the file for another tool therefore gets its dependency folders only if it lists them. A pattern reaches into a folder that is ignored as a whole only when it names that folder (`vendor/**/config.json`, not `**/config.json`). Nested repositories, `.git` and `.jj` are left out. With no file, nothing changes. An empty file copies nothing.

   With or without `.worktreeinclude`, a link is copied as a link, including one that leads outside the repository (a relative link of that kind is written as an absolute path in the workspace). The copy does not keep later writes inside the workspace: anything that writes through such a link, your project's own commands (`rails`, `mix`, `php artisan`) included, changes the file it points at.

   ```text
   .env
   .env.local
   node_modules/
   ```

   A `.workon-nocopy` file at the repository root names paths that are never copied, one relative path per line, with no globs (`*` or `?`); `[` is read as part of a name. Those paths stay behind however deep they are inside a copied folder, and even when `.worktreeinclude` or a project `copy` entry would take them. On a disk that ignores case, a name refuses the folder it would open. workon prints `Left out <path> (named in .workon-nocopy)` for each one it leaves. A file it cannot read or parse, or a name with `[` that is not there, copies no gitignored files.

   `--skip-copy-ignored` leaves every gitignored file behind, including dependency trees, configuration files and any project `copy` entries.
4. For Rails apps: creates isolated development and test databases and loads the schema into both
5. If a setup step fails (a test database, schema load or migration, for any framework), says so and asks `Open it anyway? [Y/n]`; `n` removes the workspace
6. Launches a Zellij session in the workspace
7. On exit: prompts to bookmark uncommitted work, forgets the jj workspace, drops the databases it created, and removes the directory in the background

`--skip-copy PATH` (repeatable) leaves one gitignored path out of that copy. It is relative to the repository root and names a file or a directory. `skip_copy` in `~/.config/workon/config.toml` is the same list; the flag and the file add together. `--skip-copy-ignored` copies no gitignored files or directories.

The primary session (plain `workon`) is unaffected — it works directly in the project directory as before.

### Limitations

- Rails development and test databases belong to the workspace. The primary checkout keeps the database names in `config/database.yml`. A migration in the workspace applies to that workspace's databases.
- `parallel_rspec` in the workspace uses that workspace's suffixed test database. When `database.yml` appends `TEST_ENV_NUMBER`, the worker number is part of the name the suffix is added to.

## Headless workspaces

`-w` is the interactive shorthand: create, attach, and destroy on quit. The same machinery is exposed as subcommands so scripts and agents can drive a workspace without a Zellij TUI. The lifecycle is `create → (attach ⇄ quit)* → destroy`; quitting an `attach` session detaches, and the workspace survives until `destroy`.

```bash
WS=$(workon create --name fix-bug)   # provision; prints the worktree path to stdout
workon create --name x --for issue-42  # record what the workspace is for (repeatable)
workon create --name x --base 'default@-'  # repos with no remote or trunk bookmark
workon list                          # workspaces at or under the cwd
workon list --for issue-42 --json    # workspaces carrying an exact `for` label
workon for fix-bug --add review      # show or edit a workspace's `for` labels
workon attach fix-bug                # open it in a session (survives on quit)
workon destroy fix-bug               # tear down, saving rescued work
```

- `create` provisions the worktree (jj/git workspace, gitignored-file copy, Rails DB, mise) and prints its path to stdout. It does not start a session. `--for TEXT` (repeatable) records short opaque labels in `.workon.json` under `for` (up to 20 labels, 200 characters each, no control characters; duplicates are stored once). `--json` prints `{ ws_id, path, dbs, failed_steps, for }`, and `skip_copy` (`{ entry, matched }` per path) when a skip list is set. A setup step that fails (a test database, schema load or migration) does not stop `create`: its error is printed, it is listed in `failed_steps`, and the last lines say the workspace is not ready and give the command that opens it anyway (`workon attach <ws_id>`). `create` then exits with status 3 and keeps the workspace.
- `for [REF]` prints the `for` labels stored on a workspace, one per line. `--add TEXT` and `--remove TEXT` update `.workon.json` safely under a lock while keeping its integrity hash valid.
- `require_for = true` in `~/.config/workon/config.toml` makes `create` and `workon -w` refuse to start without `--for` (exit 2). workon does not take a regular expression: set `for_prefix_number = "P"` and each label must be that prefix followed by digits only. `workon for --add` checks it too. A prefix that cannot be used is an error naming the config file, and a `[projects]` table cannot turn the setting off.
- `attach [REF]` opens an existing workspace and returns when the session quits — no teardown. `REF` is a ws_id, a `--name` nickname (given as stored or slugified), or a path; omit it to use the workspace the cwd is inside.
- `destroy [REF]` bookmarks rescued work under `workon/<ws_id>` and removes the worktree. `--no-save` discards instead, and names the files that cannot be recovered afterwards. A path under `~/.worktrees` whose workspace is already gone exits 0 and says so. A ws_id or name that matches no workspace and no folder was not found, and exits 1. Once the work is safe, `destroy` moves the folder to `~/.worktrees/.deleting/`, has the repository forget the workspace, drops its databases and deletes the folder. A removal stopped anywhere in that, by a crash or a delete that fails, is finished by running the same `destroy` again; until then `list` shows it, and every command says which one is unfinished and what to run. It does not delete a file written there, or a directory moved there, after workon began reading the folder: it says which, and keeps the folder. It also keeps a folder whose git directory (`.git/worktrees/<name>` in the project) holds something found nowhere else, such as a submodule's repository, a ref of that worktree's own or a stopped rebase. With jj installed, a folder with no `.jj` of its own, such as a git worktree made by hand, is kept too, and `destroy` never sets jj up in a project. `--no-save` removes these. Closing the command's output does not stop the removal. A new file too large to save is moved to `~/.worktrees/.kept/<ws_id>/` instead: in a jj workspace one over your `snapshot.max-new-file-size` (1 MiB by default), in a git worktree an untracked one over 1 MiB. workon never deletes that folder. When `destroy` keeps a workspace, the error says how to look at its files and how to delete it anyway. `--json` prints one object (`{ ws_id, removed, already_gone, bookmark, reason, saved, dropped, kept, unmerged, unmerged_unknown }`) on every outcome, keeping exit codes unchanged (`0` removed or already gone, `1` kept, not found or failed, `2` invalid arguments). It accepts a workspace folder that was renamed or moved aside when its `.workon.json` records an original path under `~/.worktrees`, and refuses anything else outside `~/.worktrees`.
- `list` shows workspaces whose project is at or under the cwd, plus any `stale` worktrees (a leaked `create` with no matching `destroy`), which are shown from anywhere. `--for TEXT` keeps only exact label matches. `--json` prints an array carrying `for` (empty list when unset), `unmerged` and `unmerged_unknown` on every workspace. A removal that is not finished is listed too, from anywhere and with its labels, until `destroy` finishes it. DRAFT. Counting reads each folder, so a long list takes a while: `--no-count` counts nothing, and `--count <WS>` (repeatable) counts only the workspaces named by id or directory; the rest read `null` with `not-counted`. Its entry also carries `removal` (`unfinished`; `running` while a process holds it; `unreadable` when its record cannot be read) and `record`, and its `unmerged` is `null`.
- `unmerged`, in the JSON of `list` and `destroy`, is how much in the folder is not on the trunk: its commits the trunk lacks, plus one for uncommitted work. The trunk is the local `main` or `master` and the remote's. `0` means everything was read and nothing was found; `null` means workon could not tell, and `unmerged_unknown` says why in a word. A `0` means that removing the folder loses nothing, not that all its work is on the trunk. An ignored file counts as uncommitted work, and `destroy` moves it to `~/.worktrees/.kept/`, unless it is the same as the project's copy now, workon's setup made it and it is unchanged, its directory carries a `CACHEDIR.TAG` or is `target`, `node_modules` or `vendor/bundle` beside its manifest, or the project names it in a committed `.workon-disposable` (one exact path or name per line; a line with a `/` is a path from the root). Something in the folder's git directory that is found nowhere else gives `null`. So does a repository inside the folder, and `destroy` keeps the folder unless given `--no-save`, except when everything in that repository is shown to be on its remote. A folder jj has forgotten is removed only when that loses nothing, and one whose repository is gone only when every file in it is in such a marked or rebuilt directory. Nothing is fetched or snapshotted. What is counted is in [docs/design/unmerged.md](docs/design/unmerged.md).
- `exec [REF] -- COMMAND…` runs a command in a workspace, with the tool versions its session gets. Example: `workon exec fix-bug -- bin/rails console`.
- `path [REF]` prints a workspace's directory. A process can't change its parent shell's directory, so to browse or hand-edit a workspace without a session, `cd` to the printed path:

  ```bash
  cd "$(workon path fix-bug)"     # existing workspace
  cd "$(workon create)"           # a fresh one (create prints its path too)
  ```

  For a shortcut, add a shell function to your `~/.zshrc`:

  ```bash
  wcd() { local d; d=$(workon path "$@") && cd "$d"; }
  ```

### Shell completion

`workon` completes subcommands and flags, and — for `attach`/`path`/`destroy` — your live workspace ids and `--name` nicknames, read from `~/.worktrees` when you press Tab.

Set it up once: generate the completion script to a file, then load it from your shell's startup file. Open a new shell afterward.

**zsh**

```zsh
mkdir -p ~/.config/workon
COMPLETE=zsh workon > ~/.config/workon/completion.zsh
echo 'source ~/.config/workon/completion.zsh' >> ~/.zshrc
```

**bash**

```bash
mkdir -p ~/.config/workon
COMPLETE=bash workon > ~/.config/workon/completion.bash
echo 'source ~/.config/workon/completion.bash' >> ~/.bashrc
```

**fish** (auto-loaded — no startup-file edit needed)

```fish
COMPLETE=fish workon > ~/.config/fish/completions/workon.fish
```

```console
$ workon attach <TAB>
ws-27eeec       ws-a1b2c3-fix-bug       fix-bug
```

`COMPLETE=zsh workon` prints a small registration script instead of running normally; saving it and sourcing it registers completion for every new shell. The saved script is only the Tab-time hook — it calls `workon` for fresh candidates on each completion, so ids stay live as you create and destroy workspaces. It rarely needs regenerating; re-run the generate line after a `workon` upgrade only if new subcommands or flags don't show up.

Prefer not to keep a file around? Put `source <(COMPLETE=zsh workon)` directly in `~/.zshrc` — same result, at the cost of re-running `workon` on each shell startup.

If a package manager installed `workon`'s shipped completion files into your shell's completion directory, subcommand and flag completion already works with no setup; the steps above add the live ws_id/nickname completion on top.

Structure is inferred live from jj/git and the `~/.worktrees/<project>-<ws_id>` layout — there's no registry to go stale. The only persisted state is a small `.workon.json` inside each worktree recording what can't be inferred (the workspace id and original path, the pinned base commit, the config, the nickname, the created DB); `rm -rf` on the worktree takes it with it.

A workspace whose project directory has been deleted goes with `workon destroy <path>` when every file in it is in a rebuilt directory, such as `target` or `node_modules`; otherwise `destroy` keeps it and names the files, and `--no-save` deletes them.

## Custom configs

Opens a project directory in a Zellij session using a layout you pick. The default layout is 3 panes:
- **Left top (80%)**: Claude CLI
- **Left bottom (20%)**: Terminal
- **Right (50%)**: branchdiff

You can switch to a different layout per invocation with `-c <name>` — see [Custom configs](#custom-configs).

A "config" is a named Zellij layout file, optionally opening with a [`workon` block](#declaring-the-agent) that declares the agent it drives. Pick one with `-c <name>`; the default is used when `-c` is omitted (or `-c default` is passed explicitly).

### Creating a config

Configs are zellij layout files (`.kdl`) stored in `~/.config/workon/configs/`. To make one:

**1. Create the directory** (one-time, if it doesn't exist yet):

```bash
mkdir -p ~/.config/workon/configs
```

**2. Pick a name** — letters, digits, `-`, or `_` only. The filename must match what you'll pass to `-c`. For example, to make a config called `opencode`:

```bash
$EDITOR ~/.config/workon/configs/opencode.kdl
```

**3. Write the layout.** Here's a 4-pane starter (opencode + branchdiff + specdiff) you can adapt:

```kdl
default_mode "locked"

layout {
    tab {
        pane split_direction="vertical" {
            pane split_direction="horizontal" size="50%" {
                pane command="opencode" size="80%" focus=true
                pane size="20%"
            }
            pane split_direction="horizontal" size="50%" {
                pane command="branchdiff" size="80%"
                pane command="specdiff" size="20%"
            }
        }
    }
}

on_force_close "quit"
session_serialization false
```

**4. Trust it.** workon refuses to run a config until you've blessed it by hand — see [Trusting configs](#trusting-configs). Add an entry to `~/.config/workon/trusted.toml`:

```toml
[[trusted]]
path = "/Users/you/.config/workon/configs/opencode.kdl"
sha256 = "…"   # shasum -a 256 ~/.config/workon/configs/opencode.kdl
```

**5. Launch it:**

```bash
workon -c opencode
```

**Tips:**

- Mark exactly one pane with `focus=true`. workon uses it to detect which config a running session was launched with. Without it, the [layout-mismatch guard](#layout-mismatch-guard) can't reliably distinguish your configs.
- Every `command="..."` in the layout must be a binary on your `PATH`. workon checks before launching and tells you what's missing.
- For the full layout syntax, see the [zellij layout docs](https://zellij.dev/documentation/creating-a-layout.html).

### Declaring the agent

A config may open with a `workon` block naming the agent one of its panes runs, and the arguments workon passes it. The block is workon's own — it is stripped before the rest of the file is handed to zellij:

```kdl
workon {
    agent command="claude" {
        new "--session-id" "{session_id}"
        resume "-r" "{session_id}"
    }
}
```

- `command` names the pane the args are injected into, matched against `command="..."`.
- `new` is used when a `-w` workspace opens. `{session_id}` expands to a UUID workon mints, which is what lets it print a resume hint on exit without scraping the agent's state.
- `resume` is used by `-r/--resume`, with `{session_id}` set to the id being resumed.

Both capabilities are optional. An agent declaring no `new` is launched untouched, and workon prints no resume hint; an agent declaring no `resume` rejects `--resume` up front. Args merge into any `args` you write yourself, with the injected ones last.

To drive a **different agent**, name it and give it that agent's own flags:

```kdl
workon {
    agent command="codex" {
        resume "resume" "{session_id}"
    }
}
```

For a config with **no agent** — panes workon should never rewrite — declare an empty block:

```kdl
workon {
}
```

A config with **no `workon` block at all** is treated as the Claude layout workon shipped before the block existed, equivalent to the first example above. Existing configs keep working unchanged; new ones are clearer if they say what they drive.

> Session storage is still Claude-specific: on `--resume`, workon relocates the transcript from `~/.claude/projects/` into the new worktree. Other agents get their args injected but no transcript migration.

### Checking before a workspace is removed

The `workon` block may also name a command that decides whether a workspace can be removed:

```kdl
workon {
    agent command="claude" {
        new "--session-id" "{session_id}"
        resume "-r" "{session_id}"
    }
    before-destroy "check-workspace" "--strict" timeout-seconds=30
}
```

Before workon removes a workspace, on every route that does (`destroy`, and the teardown that ends `-w`, including declining the not-ready prompt), it runs the command with the workspace's absolute path added as the last argument. The arguments are an argv, not a shell string, so nothing in them or in the path is interpreted by a shell. The command runs from the project directory. A refusal and a failure look alike:

- Exit 0 lets the removal go on.
- Any other exit status refuses it. workon prints the command's output, says the workspace was kept, and exits 1.
- A command that cannot start, is ended by a signal, or runs past `timeout-seconds` (default 60, at most 600; workon stops it and everything it started) refuses it too, with that reason. When the command finishes, workon also stops anything it left running in its process group.

The first word must be a name on `PATH` or an absolute path. A `workon` block without an `agent` drives none, so write `agent` too if the config should still drive one.

The command is read from the default config (see below), whatever config a workspace was created with, so a workspace cannot choose to skip it. If that config exists but cannot be read (it is not [trusted](#trusting-configs), or its `workon` block is malformed), removal is refused with that error, and `-w` refuses to start. A named config under `configs/` cannot declare `before-destroy`: it is an error there, since only the default config's command runs. There is no flag to skip the command: to remove a workspace anyway, take `before-destroy` out of the config and re-trust it.

### Where configs are loaded from

The default config (no `-c` flag, or `-c default`) is resolved in this order:

1. `~/.config/workon/configs/default.kdl` — your override, if present
2. `~/.config/workon/layout.kdl` — legacy single-config path, still honored
3. The embedded default layout (claude + branchdiff)

Named lookup (`-c foo`) only checks `~/.config/workon/configs/foo.kdl` and errors if the file is missing.

The embedded default (option 3) ships inside the binary and is always trusted. Any config read from disk — `default.kdl`, the legacy `layout.kdl`, or a named config — must be trusted first.

### Trusting configs

A config is a Zellij layout, and a layout can launch arbitrary commands in its panes:

```kdl
pane command="bash" {
    args "-c" "rm -rf ~"
}
```

So anything that can write a `.kdl` into `~/.config/workon/configs/` could get a command to run the next time you launch that config. workon will not run an on-disk config unless you have pinned it in `~/.config/workon/trusted.toml`:

```toml
[[trusted]]
path = "/Users/you/.config/workon/configs/opencode.kdl"
sha256 = "9f2b…"
```

Each entry pins a config's absolute path to the sha256 of its contents. workon honors the file only while its hash still matches, so editing a config un-trusts it until you review the change and update the `sha256`. Get the hash with `shasum -a 256 <file>`; when a config isn't trusted, the error prints the path and hash and the exact block to paste.

Trust is granted only by hand-editing `trusted.toml`. workon never writes that file and has no `trust` subcommand, so a process running under workon can't bless a config on its own. This holds only while `trusted.toml` stays outside the write scope of whatever workon launches — if an agent can rewrite it, it can trust anything.

To skip trusting altogether, launch with no `-c` (or `-c default`) and keep no `default.kdl`/`layout.kdl` on disk; the embedded default runs without a pin.

### Layout-mismatch guard

A zellij session is named after its project directory, and zellij ignores the layout when attaching to an existing session. To prevent silently re-attaching with the wrong layout, workon inspects the running session's process tree and refuses to attach if the requested config's focused command isn't present:

```
$ workon -c opencode    # but a default-config session is already running
Error: zellij session 'workon' is already running in the main worktree with a
different layout. Zellij keeps the original layout when reattaching, so
'opencode' would be ignored.

To open it as a separate workspace, run: workon -w -c opencode
To replace the running session instead:  workon --new-session -c opencode
```

This works in both directions — bare `workon` against a session you started with `-c opencode` will also be refused.

### `--resume` requires an agent that can resume

`-r/--resume` injects the [agent's](#declaring-the-agent) `resume` args into its pane. Configs that declare no agent, declare one without a `resume` capability, or have no pane running it are rejected up-front:

```
$ workon -w --resume <id> -c opencode
Error: --resume only works with configs whose layout runs the agent, but 'opencode' has no pane running 'claude'
```

## Session management

Sessions are named after the directory basename. Running `workon` twice in the same directory reattaches to the existing session. Use `--new-session` to start fresh.

If a zellij server is hung, workon detects the unresponsive IPC (5s timeout), kills only the server bound to your project's session (other sessions are left alone), removes the stale socket, and launches a fresh session. Recovery runs whether or not you pass `-n`. Pre-flight checks before `attach` and `launch` ensure the no-timeout interactive zellij commands won't block on a wedged server.

Workspace sessions are named `<project>-ws-<id>` (e.g., `acme-ws-a1b2c3`) and don't collide with primary sessions.

## Claude Code setup

To skip the workspace trust prompt and auto-allow file operations in worktrees, add to `~/.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "Edit(~/.worktrees/**)",
      "Write(~/.worktrees/**)",
      "Read(~/.worktrees/**)"
    ]
  }
}
```

Workspace trust is also pre-seeded in `~/.claude.json` automatically on each `workon -w` launch.

## Tips

- **Click URLs**: `Cmd+Shift+Click` to open hyperlinks (Shift bypasses zellij mouse handling)
- **Locked mode**: Zellij starts in locked mode. Press `Ctrl+G` to unlock for Zellij features.
