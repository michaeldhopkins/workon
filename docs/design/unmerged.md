# `unmerged`: how much in a folder is not on the main branch

`workon list --json` and `workon destroy --json` carry `unmerged`: a whole number, or
`null` when workon could not tell. Another program may delete folders when it reads 0, so
0 is only ever the result of reading everything and finding nothing.

## What is counted

The commits in the folder's checkout that are not on the trunk, plus uncommitted work as one.

- The commits are `trunk..@` in a jj workspace (and `trunk..HEAD` of its git link, so a
  commit made there with git is seen), `trunk..HEAD` in a git worktree.
- jj's working-copy commit is uncommitted work. It counts as one when it holds anything,
  and edits jj has not recorded yet are the same one.
- A git worktree counts one when its files or its index differ from `HEAD`.
- Not counted: empty commits, and commits whose change is already on the trunk.
- Files workon generated and nobody edited are not work, as for `destroy`.

## "Already on the trunk"

One test: **merging the commit into the trunk tip changes nothing** (a three-way merge
whose result is the trunk's own tree, without conflict, rename detection off). It covers a
rebased or duplicated commit, and a squash, where every changed file already has that
content on the trunk. A stack squashed into one commit is judged by its end state: when
the changes from the trunk up to a commit merge to nothing, that commit and those under it
are on the trunk. A stack that nets to no change at all does not pass this way.

These cannot be told apart from work that is not on the trunk, so they are counted:

- a commit the trunk carried and then reverted (that is not on the trunk);
- a copy of a commit whose lines the trunk has changed since: nothing shows whether the
  trunk kept the change and built on it, or replaced it;
- a commit whose file the trunk has since renamed or removed;
- a merge commit that changes something (an empty merge is not counted);
- a conflicted commit.

## The trunk

The same search, in the same order, that `workspace` creation uses (`vcs::trunk::find`).
Nothing is fetched. Unlike creation, a query that fails or times out ends the search:
falling through to a later candidate could name a different trunk.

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

No trunk, a failed or slow (30 s) read, any part of the folder git could not open, a git
worktree part way through a rebase, merge, cherry-pick or revert, more than 5000 commits
above the trunk, a stale or unregistered folder, a jj workspace
registered more than once or not at this path, a folder that is its own repository, a
repository without a git directory, `already_gone`, and a removal that `destroy` is
finishing from its record. `list` and `destroy` use one function, so they agree.

## Limits

- Only the folder's checkout is read. Commits it sat on and moved away from
  (`jj new main` after committing) stay in the repository, survive `destroy`, and are not
  counted. So do stashes.
- Ignored files are not work here, including a separate repository inside an ignored folder.
- Comparing files reads all of them, so a listing of many large folders takes as long as
  reading them.

## Cost

No jj call per folder. Per repository: one `jj workspace list`, the trunk search (one to
a few `jj log`), and two git calls (the commits, the merges) plus one for your excludes
setting. Per folder: two git calls (`read-tree`, `status`) when its files have to be
compared, one more (`diff-tree`) for an undescribed working copy that holds something,
and for a git worktree one more (`diff-index`) for staged changes. Folders are read eight
at a time.
