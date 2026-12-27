//! Git worktrees: a folder and branch of its own for a thread. See `docs/worktrees.md`.

use crate::model::Worktree;
use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// Runs git, and returns what it prints. The error is git's own.
async fn git<S: AsRef<OsStr>>(dir: &Path, args: impl IntoIterator<Item = S>) -> Result<String> {
    let mut command = Command::new("git");
    // A daemon started from a hook would otherwise work on that hook's repository.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_PREFIX"] {
        command.env_remove(name);
    }
    // Making a folder should not run the repository's scripts.
    command.args(["-c", "core.hooksPath=/dev/null", "-C"]).arg(dir).args(args);
    let out = command.env("LC_ALL", "C").stdin(Stdio::null()).output().await.context("cannot run git")?;
    if !out.status.success() {
        bail!("git: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    String::from_utf8(out.stdout).context("git printed a name that is not valid text")
}

/// How many files have changes that a new worktree will not have.
pub async fn uncommitted(dir: &Path) -> Result<usize> {
    Ok(git(dir, ["status", "--porcelain"]).await?.lines().count())
}

/// The branch that is checked out, if any, and how many files have uncommitted changes.
pub async fn state(dir: &Path) -> Result<(Option<String>, usize)> {
    let branch = git(dir, ["branch", "--show-current"]).await?.trim().to_owned();
    Ok(((!branch.is_empty()).then_some(branch), uncommitted(dir).await?))
}

/// Makes a worktree of the repository around `cwd`, in `parent`, on a new branch from the last commit.
/// Returns it with the folder in it that matches `cwd`.
pub async fn add(cwd: &Path, parent: &Path, branch: &str) -> Result<(Worktree, String)> {
    let show = |what: &'static str| git(cwd, ["rev-parse", "--path-format=absolute", what]);
    let top = show("--show-toplevel").await?;
    let top = Path::new(top.trim_end_matches('\n'));
    // Not `top`, which may itself be a worktree that is removed one day.
    let repo = show("--git-common-dir").await?.trim_end_matches('\n').to_owned();
    if git(cwd, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).await.is_err() {
        bail!("{} has no commits yet, so there is nothing to start from", top.display());
    }
    let inside = cwd.strip_prefix(top).context("the folder is not inside its repository")?;
    if !inside.as_os_str().is_empty() {
        let committed = git(cwd, ["cat-file", "-e", "HEAD:./"]).await;
        committed.with_context(|| format!("{} is not in the last commit", inside.display()))?;
    }
    let path = parent.join(top.file_name().unwrap_or(OsStr::new("repo")));
    let text = |p: &Path| p.to_str().map(str::to_owned).context("the folder's name is not valid text");
    let (path_text, cwd) = (text(&path)?, text(&path.join(inside))?);
    let head = head(top).await?;
    let made = git(Path::new(&repo), ["worktree", "add", "--quiet", "-b", branch, &path_text, &head]);
    if let Err(e) = made.await {
        // Only if git left it empty.
        let _ = std::fs::remove_dir(parent);
        return Err(e);
    }
    Ok((Worktree { repo, path: path_text, branch: branch.to_owned() }, cwd))
}

/// The commit that is checked out in `top`, which the repository itself may not have checked out.
async fn head(top: &Path) -> Result<String> {
    Ok(git(top, ["rev-parse", "HEAD"]).await?.trim().to_owned())
}

/// Deletes the worktree's folder but never its branch. Refuses if that would lose anything.
/// `ignored` allows deleting files that git ignores.
pub async fn remove(w: &Worktree, ignored: bool) -> Result<()> {
    let path = PathBuf::from(&w.path);
    if path.exists() {
        let status = git(&path, ["status", "--porcelain", "--ignored", "--untracked-files=normal"]).await?;
        let (skipped, changed): (Vec<_>, Vec<_>) = status.lines().partition(|l| l.starts_with("!! "));
        if !changed.is_empty() {
            bail!("{} has uncommitted changes. Commit or delete them first:\n{}", w.path, first(&changed));
        }
        if !skipped.is_empty() && !ignored {
            bail!(
                "{} has files that git ignores, which would be deleted. Add --ignored to allow that:\n{}",
                w.path,
                first(&skipped)
            );
        }
        let kept =
            ["for-each-ref", "--count=1", "--contains=HEAD", "refs/heads", "refs/remotes", "refs/tags"];
        if git(&path, kept).await?.is_empty() {
            bail!("{} has commits that are on no branch. Make a branch for them first", w.path);
        }
    }
    // Without --force, so git checks once more. It also clears a folder that was deleted by hand.
    git(Path::new(&w.repo), ["worktree", "remove", &w.path]).await?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

fn first(lines: &[&str]) -> String {
    let mut text = lines.iter().take(10).map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n");
    if lines.len() > 10 {
        text += &format!("\n  and {} more", lines.len() - 10);
    }
    text
}
