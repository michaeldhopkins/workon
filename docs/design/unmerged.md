# `unmerged`: how much in a folder is not on the main branch

`workon list --json` and `workon destroy --json` carry `unmerged`: a whole number, or
`null` when workon could not tell. Another program may delete folders when it reads 0, so
0 is only ever the result of reading everything and finding nothing.

When it is `null`, `unmerged_unknown` carries one word saying why; with a number it is
`null`.

A 0 means that removing this folder loses nothing, not that all its work is on the trunk:
work split, squashed or copied elsewhere in the repository reads 0 while a commit of it is
still off the trunk, and survives the removal there.

## Ignored files

DRAFT. An ignored file is uncommitted work, unless one of these is true of it:

1. It holds what the project's own copy holds now, and that copy is a real file outside the
   folder.
2. workon's setup made it, and it is unchanged since (`made` in `.workon.json`, by hash). A
   file `create` copied in is never recorded.
3. It is in a directory its tool shows it rebuilds: one with a `CACHEDIR.TAG` carrying the
   standard signature, or `target` beside `Cargo.toml`, `node_modules` beside `package.json`,
   `vendor/bundle` beside `Gemfile`.
4. The project names it in `.workon-disposable`, as committed on the trunk.

Nothing is left out for its name, its extension or what it starts with. Three files workon
writes itself are judged by their hashes: `.workon.json` while nobody has edited it, and
`.env.test.local` or `.env.testing` while nobody has edited it and, apart from the lines
workon set, it holds what the project's copy holds now.

`.workon-disposable` has one exact path or name per line, with no patterns. A line with a `/`
is a path from the repository root and covers what is under it; a line without one is a name,
and covers every file and directory called that. It is read from the trunk's commit, never
from the folder or an uncommitted file. Where local and remote trunks have parted, a line
counts only if each has it. A file with any line that is not a path or name, or over 64 KiB,
or not UTF-8, names nothing, and workon says so.

With the repository gone, and for a repository inside a folder, only the third rule applies.
`.workon.json` is still left out while nobody has edited it. DRAFT. A record from workon 0.24 to
0.31 has no digest; it is unedited when writing its values back as those releases did gives the
same bytes.
A file over 256 MiB is neither compared nor recorded. A file that cannot be read is work; a
directory that cannot be read, or anything that goes while it is being read, leaves no
number, and `destroy` keeps the folder. Links are not work. `destroy` moves ignored work to
`~/.worktrees/.kept/`.

## What is counted

The folder's commits that are not on the trunk, plus uncommitted work as one.

- A folder's commits are what is above the trunk under: its checked-out commit (jj) and
  git's `HEAD` for its link; every commit its jj workspace had checked out before, as it
  is now, that jj still shows (`jj new main` after committing does not lose them); and every
  commit a git worktree's reflog names, less those amended in place (a rebase may be
  aborted, so it drops none; after one that finished the number can be high).
- In a jj folder, the reflog's commits too, where git was run: those git made there, and
  any with no `change-id` header. One jj wrote that git only checked out is jj's to keep or
  abandon.
- jj's working-copy commit is uncommitted work. It counts as one when it holds anything,
  and edits jj has not recorded yet are the same one.
- A git worktree counts one when its files or its index differ from `HEAD`.
- Not counted: empty commits, abandoned commits in a jj folder, and commits whose change
  is already on the trunk.
- Files workon generated and nobody edited are not work, as for `destroy`.

## The trunk

The local `main` and `master`, the `main` and `master` of `origin` (else of the first
remote), and in a jj repository the revision `create` branches from
(`vcs::trunk::find`). A commit on any of them is in the repository for good. Those that
have parted are each a trunk; those behind another are not asked. Nothing is fetched.

## "Already on the trunk"

A commit reachable from a trunk is. Otherwise one test: **merging the commit into a trunk
tip changes nothing** (a three-way merge whose result is that tip's own tree, without
conflict, rename detection off). It covers a rebased or duplicated commit, and a squash,
where every changed file already has that content on the trunk. A stack squashed into one
commit is judged by its end state: when the changes from the trunk up to a commit merge to
nothing, that commit and those under it are on the trunk. A stack that nets to no change
at all does not pass this way.

Most of these need no merge. For each changed file: when the trunk has the commit's own
entry, that file adds nothing; when the trunk still has the entry from before the commit,
the merge would change it, so the answer is no. Only a file where the trunk has neither is
merged.

These cannot be told apart from work that is not on the trunk, so they are counted:

- a commit the trunk carried and then reverted (that is not on the trunk);
- a copy of a commit whose lines the trunk has changed since: nothing shows whether the
  trunk kept the change and built on it, or replaced it;
- a commit that changes a file the trunk has since renamed or removed (one that only
  deletes it is not counted: the path is gone from the trunk already);
- a merge commit that changes something (an empty merge is not counted);
- a conflicted commit.

## Where earlier commits are named

jj's operation store keeps a view per operation, and each names every workspace's
working-copy commit. The views written since the oldest folder asked about was made are
read, once per repository. A commit since rewritten is found by its jj change id, which jj
writes into the git commit. This is jj's own file format, so what is read is checked: the
folder's current commit must be among those found and carry a change id, else the answer
is `null` (`history-unread`).

A folder jj has forgotten records, in `.jj/working_copy/checkout`, its workspace name and
the operation it was last written at. jj is asked for that workspace as of then, and the
folder is judged like any other.

## Reading without recording

A listing never snapshots anyone's working copy: every jj command has
`--ignore-working-copy`. So jj's record of a folder can be older than its files, and the
record alone would say 0 for work it has not seen. When the working-copy commit is not
already counted, workon compares the files themselves with it: a throwaway git directory
and index, outside the repository, reading `.gitignore`, `info/exclude` and your global
excludes. Every file's content is read; no timestamps are trusted.

The repository and your folders are not written to. Merges and comparisons run in
throwaway git directories that borrow the repository's objects, so no repository config,
hook, merge driver or attribute takes part.

## When it is `null`

A failure costs only what it touched: a repository-wide read its repository's folders, a
merge that fails or runs past 30 s the folders whose commits were in its batch, anything
else one folder. `list` still lists every folder when jj cannot load one of the repositories.

| `unmerged_unknown` | |
|---|---|
| `no-repo` | not in a git or jj repository, or the repository is gone |
| `own-repo` | the folder is its own repository |
| `no-trunk` | no `main` or `master`, here or on the remote |
| `forgotten` | jj has forgotten the workspace and its record cannot be followed |
| `registered-twice` | jj registers more than one workspace at this path |
| `git-link` | the git link names another repository, or a worktree's is gone |
| `mid-operation` | part way through a rebase, merge, cherry-pick or revert |
| `nested-repo` | a repository inside the folder could lose something |
| `changed` | git's `HEAD` or reflog changed, or jj recorded a commit for it, while judged |
| `missing-commit` | the checked-out commit is not in the repository |
| `history-unread` | jj's operation store, or the reflog, could not be read or understood; a git worktree has no reflog |
| `too-many` | more than 5000 commits above the trunk |
| `unreadable` | git could not open part of the folder |
| `timeout` | a read ran past 30 s |
| `read-failed` | any other failed read |
| `gone` | `destroy` found the workspace already gone |
| `finishing` | the folder is being removed, or was in a removal that did not finish |
| `not-read` | `destroy` stopped before reading the folder |
| `not-counted` | DRAFT. `list` was asked not to count this folder |

`list` and `destroy` use one function, so they agree.

DRAFT. `list --json --no-count` counts nothing, and `list --json --count <WS>`, repeatable,
counts only the workspaces named by id or directory. Every workspace is still listed; one
not counted reads `null`, `not-counted`, never 0.

## Everything that goes is claimed

Removing a folder deletes its files and, for a git worktree, the directory git keeps for it.
Each thing in them has one judge, and what none claims keeps the folder.

- Tracked and untracked files: the count above.
- Ignored files: the rules above.
- A repository inside the folder, one with no working folder too: its own check. One
  function says which directories are repositories, and the ignored-file walk leaves to the
  check only what that function names.
- The git admin directory: git's own files for the checkout. A submodule's repository
  (`modules`), a ref or its log of the worktree's own, an unfinished rebase, another
  worktree's directory whose checkout is still there, and anything git does not write there
  read `nested-repo`, and `destroy` keeps the folder. DRAFT.

The root's own `.jj` is jj's and is not looked at.

## Limits

- Stashes are not counted.
- Build output a tool neither marks nor documents as rebuilt from a manifest counts, so its
  folder is not 0 until the tool marks it or the project names it.
- DRAFT. A file written, or a directory moved in, once `destroy` has started reading the
  folder keeps it. A directory that was changed and then moved in looks the same as one moved
  in unchanged, and both keep it.
- A repository below the folder gives `nested-repo` unless it has no `.jj`, stash, local change,
  ignored work, hook, linked worktree, submodule or LFS store; its `.git` holds only what git
  writes there, its `info/exclude` only comments and its configuration only git's own
  settings (a branch description is not one); every remote is on a network; and every branch
  and commit, reflog ones too, is on one. Remote-tracking refs are taken at their word.
  DRAFT. An address is this machine when it is a loopback address or a name the hosts file
  gives one, or this machine's hostname with or without `.local`. An SSH alias, or any other
  name that only this machine's lookups turn back into it, is taken for another machine.
  Files put inside `objects`, `refs` or `logs` are not looked for. `destroy` keeps such a
  folder unless given `--no-save`.
- A jj folder's git index, and refs that belong to one git worktree, are not looked at.
- A git worktree's earlier commits are only as old as its reflog.
- Comparing files reads all of them, so a listing of many large folders takes as long as
  reading them. DRAFT. A folder's files are compared on 8 threads, two chunks of 64 KiB at a
  time each; hashing what setup made reads one file whole, at most 256 MiB.

## Cost

Per repository: a few `jj log` and `jj workspace list`, the recent operation views, and a
handful of git calls, plus one merge call per 32 files-in-dispute. No jj call per folder
except a forgotten one. Per folder: two git calls (`read-tree`, `status`) when its files
have to be compared, one more (`diff-tree`) for an undescribed working copy that holds
something, and for a git worktree one more (`diff-index`) for staged changes. Folders are
read eight at a time. A folder not counted costs none of this: no git call and no jj call of
its own.
