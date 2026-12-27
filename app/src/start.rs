//! Starts the daemon as a process of its own, which goes on when the app quits.

use agent_hub::client::Client;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};

/// Settling what an earlier run left open can take a while.
const START: Duration = Duration::from_secs(60);
/// Some setups take many seconds the first time.
const SHELL: Duration = Duration::from_secs(30);
const MAX_LOG: u64 = 5 * 1024 * 1024;

/// `hub`: next to this program in the installed app, or in the repository.
fn program() -> Result<PathBuf> {
    let beside = std::env::current_exe()?.with_file_name("hub");
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/release/hub");
    [beside, built]
        .into_iter()
        .find(|p| p.is_file())
        .context("cannot find the `hub` program. Build it with `cargo build --release`")
}

/// Starts the daemon that uses `home`, and returns once it answers.
pub async fn daemon(home: &Path) -> Result<()> {
    // A terminal has already set everything up. Finder gives an app almost nothing.
    let env = match std::env::var_os("TERM") {
        Some(_) => None,
        None => Some(environment().await),
    };
    run(&program()?, home, env).await
}

async fn run(program: &Path, home: &Path, env: Option<HashMap<OsString, OsString>>) -> Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(home)?;
    let log_path = home.join("daemon.log");
    if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > MAX_LOG) {
        std::fs::rename(&log_path, home.join("daemon.log.old"))?;
    }
    let log = File::options().create(true).append(true).mode(0o600).open(&log_path)?;
    let from = log.metadata()?.len() as usize;
    let mut command = Command::new(program);
    if let Some(env) = env {
        command.env_clear().envs(env);
    }
    command.arg("daemon").env("AGENT_HUB_HOME", home).current_dir("/");
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
    own_session(&mut command);
    let mut child = command.spawn().with_context(|| format!("cannot start {}", program.display()))?;
    let end = Instant::now() + START;
    loop {
        if Client::connect(home).await.is_ok() {
            // Collects it when it ends. It is not stopped by this program's end.
            tokio::spawn(async move { child.wait().await });
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            let text = std::fs::read(&log_path).unwrap_or_default();
            let text = String::from_utf8_lossy(text.get(from..).unwrap_or_default()).into_owned();
            let last = text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it ended at once");
            bail!("It did not start: {last}");
        }
        if Instant::now() > end {
            tokio::spawn(async move { child.wait().await });
            bail!("It is still not ready. Its log is {}", log_path.display());
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Apart from this program's terminal, whose end would end it too.
fn own_session(command: &mut Command) {
    let setsid = || nix::unistd::setsid().map(drop).map_err(Into::into);
    // SAFETY: between fork and exec it makes one system call, and does not allocate.
    unsafe { command.pre_exec(setsid) };
}

/// What a new terminal window would have, so that the agents and their tools are found.
async fn environment() -> HashMap<OsString, OsString> {
    let shell = std::env::var_os("SHELL").unwrap_or("/bin/zsh".into());
    let mut env = match timeout(SHELL, ask_shell(&shell)).await {
        Ok(Ok(env)) => env,
        _ => {
            let mut env: HashMap<_, _> = std::env::vars_os().collect();
            let home = std::env::home_dir().unwrap_or_default();
            let mut path = OsString::from("/opt/homebrew/bin:/usr/local/bin:");
            path.push(home.join(".local/bin"));
            path.push(":/usr/bin:/bin:/usr/sbin:/sbin");
            env.insert("PATH".into(), path);
            env
        }
    };
    // About this app or that shell, not about the user's setup.
    env.retain(|name, _| {
        let name = name.to_string_lossy();
        !matches!(&*name, "_" | "PWD" | "OLDPWD" | "SHLVL")
            && !name.starts_with("__CF")
            && !name.starts_with("XPC_")
    });
    env
}

async fn ask_shell(shell: &std::ffi::OsStr) -> Result<HashMap<OsString, OsString>> {
    // Startup files may print something too.
    const MARK: &str = "agent-hub-environment";
    let mut command = Command::new(shell);
    command.args(["-i", "-l", "-c", &format!("printf {MARK}; /usr/bin/env -0; printf {MARK}")]);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    own_session(&mut command);
    let mut child = command.spawn()?;
    let mut out = child.stdout.take().context("just piped")?;
    let mut text = Vec::new();
    // Not until the end of the output, which something in the background may hold open.
    let inside = loop {
        if out.read_buf(&mut text).await? == 0 {
            bail!("the shell printed no environment");
        }
        let marks: Vec<_> = text
            .windows(MARK.len())
            .enumerate()
            .filter(|(_, w)| *w == MARK.as_bytes())
            .map(|(i, _)| i)
            .collect();
        if let [start, .., end] = marks[..] {
            break &text[start + MARK.len()..end];
        }
    };
    let pairs = inside.split(|b| *b == 0).filter_map(|pair| {
        let at = pair.iter().position(|b| *b == b'=')?;
        Some((OsString::from_vec(pair[..at].to_vec()), OsString::from_vec(pair[at + 1..].to_vec())))
    });
    let env: HashMap<_, _> = pairs.collect();
    if !env.contains_key(std::ffi::OsStr::new("PATH")) {
        bail!("the shell has no PATH");
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn takes_the_environment_from_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        // Greets, leaves something running, and has a value with several lines.
        let text = "echo welcome; sleep 30 & export PATH=/mine:/usr/bin TWO='a\nb=c'; shift 3; eval \"$1\"; echo bye";
        let shell = script(dir.path(), "shell", text);
        let env = timeout(Duration::from_secs(5), ask_shell(shell.as_os_str())).await.unwrap().unwrap();
        assert_eq!(env[std::ffi::OsStr::new("PATH")], "/mine:/usr/bin");
        assert_eq!(env[std::ffi::OsStr::new("TWO")], "a\nb=c");
        let silent = script(dir.path(), "silent", "exit 0");
        assert!(ask_shell(silent.as_os_str()).await.is_err());
    }

    #[tokio::test]
    async fn says_why_the_daemon_did_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("daemon.log"), "an old problem\n").unwrap();
        let hub = script(dir.path(), "hub", "echo \"hub: no space for $1\" >&2; exit 1");
        let e = run(&hub, &home, None).await.unwrap_err().to_string();
        assert_eq!(e, "It did not start: hub: no space for daemon");
        let quiet = script(dir.path(), "quiet", "exit 1");
        let e = run(&quiet, &home, None).await.unwrap_err().to_string();
        assert_eq!(e, "It did not start: it ended at once");
    }
}
