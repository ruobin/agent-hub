# Worktrees

Two agents in one folder overwrite each other's work. With `--worktree`, a thread gets its own folder and
branch of the same repository instead.

```bash
hub new --cwd ~/some/project --worktree                    # branch hub/<ID>
hub new --cwd ~/some/project --worktree --branch new-login
hub remove-worktree 3f2a                                   # deletes the folder, keeps the branch
```

Then merge the branch as usual, for example with `git merge new-login`. agent-hub never commits, merges or
deletes a branch.

## What a new worktree contains

The last commit of the folder you started from. It lives in `~/.agent-hub/worktrees/<ID>/<project>`. If you
start in a subfolder, the thread does too.

**It does not contain uncommitted changes, or files that git ignores,** such as `.env`, `node_modules` and
`.claude/settings.local.json`. `hub new` says how many uncommitted changes it left out. The same goes for the worktree of a copy (`hub fork`). Submodules stay empty.

The repository's hooks do not run while the worktree is made.

## What removing refuses to do

| Situation | What you can do |
|---|---|
| Uncommitted or untracked files | Commit or delete them. There is no way to force this |
| Files that git ignores. **Git itself would delete these without a word** | Check the list, then add `--ignored` |
| Commits that are on no branch | Make a branch for them |
| This thread, or another in the same folder, has a turn running or waiting | `hub stop` it |

After removal the thread stays readable but takes no more prompts.

## Limits

- **A worktree keeps agents out of each other's way. It is not a security boundary.** What an agent may do
  outside its folder depends on its access level, as always.
- A worktree's git data is in the original repository, outside the thread's folder. So Codex's sandbox
  blocks `git add` and `git commit` unless you approve them or your Codex rules allow them.
- If the daemon dies between making a worktree and saving its thread, the next start logs a warning with the
  folder's name. Nothing has used it, so remove it with `git worktree remove`.

## Checked

`tests/crash.rs` covers the table above, failed creation and the crash. `experiments/live_worktrees.py` had
real Codex and real Claude edit the same file at once and commit: 8 of 8 on 2026-12-27.
