# Changelog

## [0.31.0] - 2026-12-22

### Features

- `workon --workspace` and `workon create` take `--skip-copy PATH` (repeatable), which leaves one gitignored file or directory out of the copy. `skip_copy` in `~/.config/workon/config.toml` is the same list for every new workspace. Everything gitignored is still copied by default. ([#9](https://github.com/michaeldhopkins/workon/issues/9))
- With a skip list, `create --json` adds `skip_copy`: `{ entry, matched }`.

### Documentation

- The README says what a new workspace copies, `.env` files, keys and local databases included.

## [0.30.1] - 2026-12-07

### Fixes

- Update serde_json to 1.0.157.
