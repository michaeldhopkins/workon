# `unmerged`: how much in a folder is not on the main branch

`workon list --json` and `workon destroy --json` carry `unmerged`: a whole number, or
`null` when workon could not tell. Another program may delete folders when it reads 0, so
0 is only ever the result of reading everything and finding nothing.

When it is `null`, `unmerged_unknown` carries one word saying why; with a number it is
`null`.

## What is counted

The folder's commits that are not on the trunk, plus uncommitted work as one.

- A folder's commits are what is above the trunk under: its checked-out commit (jj) and
  git's `HEAD` for its link; every commit its jj workspace had checked out before, as it
  is now, that jj still shows (`jj new main` after committing does not lose them); and for
  a git worktree, every commit its reflog names, less those amended or rebased in place.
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
- a commit whose file the trunk has since renamed or removed;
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
else one folder.

| `unmerged_unknown` | |
|---|---|
| `no-repo` | not in a git or jj repository, or the repository is gone |
| `own-repo` | the folder is its own repository |
| `no-trunk` | no `main` or `master`, here or on the remote |
| `forgotten` | jj has forgotten the workspace and its record cannot be followed |
| `registered-twice` | jj registers more than one workspace at this path |
| `git-link` | the git link names another repository, or a worktree's is gone |
| `mid-operation` | part way through a rebase, merge, cherry-pick or revert |
| `missing-commit` | the checked-out commit is not in the repository |
| `history-unread` | jj's operation store could not be read or understood |
| `too-many` | more than 5000 commits above the trunk |
| `unreadable` | git could not open part of the folder |
| `timeout` | a read ran past 30 s |
| `read-failed` | any other failed read |
| `gone` | `destroy` found the workspace already gone |
| `finishing` | `destroy` is finishing an earlier removal from its record |
| `not-read` | `destroy` stopped before reading the folder |

`list` and `destroy` use one function, so they agree.

## Limits

- Stashes are not counted.
- Ignored files are not work here, including a separate repository inside an ignored folder.
- A git worktree's earlier commits are only as old as its reflog.
- Comparing files reads all of them, so a listing of many large folders takes as long as
  reading them.

## Cost

Per repository: a few `jj log` and `jj workspace list`, the recent operation views, and a
handful of git calls, plus one merge call per 32 files-in-dispute. No jj call per folder
except a forgotten one. Per folder: two git calls (`read-tree`, `status`) when its files
have to be compared, one more (`diff-tree`) for an undescribed working copy that holds
something, and for a git worktree one more (`diff-index`) for staged changes. Folders are
read eight at a time.
