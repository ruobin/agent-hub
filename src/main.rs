//! `hub`: the daemon and its command-line client.

use agent_hub::api;
use agent_hub::client::Client;
use agent_hub::hub::{Config, Hub};
use agent_hub::model::*;
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tokio::signal::unix::{SignalKind, signal};

/// Run coding agents side by side.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon in this terminal
    Daemon,
    /// Stop the daemon and its agents, wherever it runs. Their turns can be sent again
    Quit,
    /// Create a thread and print its ID
    New(New),
    /// Send a prompt and follow the answer
    Send {
        thread: String,
        prompt: String,
        /// Return at once instead of following the answer
        #[arg(long)]
        detach: bool,
        /// If the agent is working, bring this into that work instead of waiting for its end
        #[arg(long)]
        now: bool,
        /// Also show what commands print
        #[arg(long)]
        output: bool,
    },
    /// Copy a conversation, also while its agent works, and send the copy a prompt. Both then run side by side
    Fork {
        thread: String,
        prompt: String,
        /// Work in the same folder, instead of a new worktree made from the last commit
        #[arg(long)]
        same_folder: bool,
    },
    /// Set the model of a thread from its next prompt on, or list those that an agent offers
    Model {
        /// Without one, the models of --provider are listed
        thread: Option<String>,
        /// Without one, the models of the thread's agent are listed
        model: Option<String>,
        /// Such as low, medium or high
        #[arg(long)]
        effort: Option<String>,
        #[arg(long, default_value = "codex", value_parser = provider)]
        provider: Provider,
    },
    /// Send a thread's last prompt again, if it did not complete
    Retry {
        thread: String,
        /// Also show what commands print
        #[arg(long)]
        output: bool,
    },
    /// Show a thread's recent turns, then follow it
    Watch {
        thread: String,
        /// Also show what commands print
        #[arg(long)]
        output: bool,
    },
    /// Answer an approval request
    Approve {
        approval: String,
        /// Say no
        #[arg(long, conflicts_with = "session")]
        deny: bool,
        /// Say yes, and allow the same thing for the rest of the session
        #[arg(long)]
        session: bool,
    },
    /// Stop a thread's turn, its commands, and its waiting prompts
    Stop { thread: String },
    /// Delete the folder of a thread's worktree, if nothing would be lost. Its branch stays
    RemoveWorktree {
        thread: String,
        /// Also delete files that git ignores, such as builds and .env files
        #[arg(long)]
        ignored: bool,
    },
    /// Hide a finished thread, and those it delegated to, from the list. Nothing is deleted
    Archive {
        thread: String,
        /// Show it again
        #[arg(long)]
        undo: bool,
    },
    /// Find conversations that you had with an agent elsewhere
    Sessions {
        /// Words from its title or folder
        text: Option<String>,
        #[arg(long, default_value = "codex", value_parser = provider)]
        provider: Provider,
        /// Only those for this folder. Antigravity needs one
        #[arg(long)]
        folder: Option<PathBuf>,
        /// Also those that a program started
        #[arg(long)]
        scripted: bool,
    },
    /// Make a thread of such a conversation, or add what is new in it. The agent's own copy stays as it is
    Import {
        /// Its full ID, from `hub sessions`
        session: String,
        #[arg(long, default_value = "codex", value_parser = provider)]
        provider: Provider,
        /// Its folder. Only Antigravity needs it
        #[arg(long, default_value = ".")]
        folder: PathBuf,
        /// Ask before any change, in later turns
        #[arg(long)]
        read_only: bool,
        /// For later turns, if the session's own is gone
        #[arg(long)]
        model: Option<String>,
    },
    /// Show which agents a thread started, and which they started in turn
    Map {
        /// The start of its ID is enough
        thread: String,
    },
    /// Show how much of each agent's plan is used. Sends no prompt
    Usage,
    /// List threads
    List {
        /// Those that are archived
        #[arg(long)]
        archived: bool,
    },
    /// Serve a thread's agent, which runs this itself
    #[command(hide = true)]
    Mcp { thread: String, home: PathBuf },
}

#[derive(Args)]
struct New {
    /// The folder the agent works in
    #[arg(long, default_value = ".")]
    cwd: PathBuf,
    /// Which agent runs the thread: codex, claude or antigravity
    #[arg(long, default_value = "codex", value_parser = provider)]
    provider: Provider,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    effort: Option<String>,
    /// Ask before any change
    #[arg(long, conflicts_with = "full_access")]
    read_only: bool,
    /// Never ask, and do not limit what commands can touch
    #[arg(long)]
    full_access: bool,
    /// Work in a new folder and branch, made from the last commit
    #[arg(long)]
    worktree: bool,
    /// Name the new branch, instead of hub/<ID>
    #[arg(long, requires = "worktree")]
    branch: Option<String>,
    /// Let the agent give work to other agents, which uses your plans
    #[arg(long)]
    delegate: bool,
}

fn provider(name: &str) -> Result<Provider, String> {
    [Provider::Codex, Provider::Claude, Provider::Antigravity]
        .into_iter()
        .find(|p| p.as_str() == name)
        .ok_or_else(|| "use codex, claude or antigravity".into())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().command).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hub: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<ExitCode> {
    if let Command::Mcp { thread, home } = command {
        return agent_hub::mcp::serve(thread, home).await.map(|()| ExitCode::SUCCESS);
    }
    let config = Config::from_env()?;
    if let Command::Daemon = command {
        return daemon(config).await.map(|()| ExitCode::SUCCESS);
    }
    let mut hub = Client::connect(&config.home).await?;
    match command {
        Command::Daemon | Command::Mcp { .. } => unreachable!("handled above"),
        Command::Quit => {
            let _: Value = hub.call("hub.stop", json!({})).await?;
            // It closes the connection once the agents have ended.
            while hub.event().await.is_ok() {}
        }
        Command::New(new) => {
            let cwd = std::fs::canonicalize(&new.cwd)
                .with_context(|| format!("cannot find {}", new.cwd.display()))?;
            let thread = Thread {
                id: new_id(),
                provider: new.provider,
                cwd: cwd.to_str().context("the folder's name is not valid text")?.to_owned(),
                model: new.model,
                effort: new.effort,
                access: match (new.read_only, new.full_access) {
                    (true, _) => Access::ReadOnly,
                    (_, true) => Access::Full,
                    _ => Access::Workspace,
                },
                native_id: None,
                worktree: None,
                delegate: new.delegate,
                parent_turn: None,
                forked_from: None,
                title: None,
            };
            let thread: Thread = if new.worktree {
                let request = json!({ "thread": thread, "branch": new.branch });
                hub.call("thread.new_in_worktree", request).await?
            } else {
                hub.call("thread.new", json!(thread)).await?
            };
            // Only the ID goes to stdout, for scripts.
            println!("{}", thread.id);
            if let Some(w) = &thread.worktree {
                eprintln!("branch {} in {}", clean(&w.branch), clean(&w.path));
                let left_out = agent_hub::worktree::uncommitted(&cwd).await?;
                if left_out > 0 {
                    eprintln!("note: {left_out} uncommitted changes in {} are not in it", cwd.display());
                }
            }
        }
        Command::Send { thread, prompt, detach, now, output } => {
            let thread_id = find(&mut hub, "thread", &thread).await?;
            let mut view = View { output, ..View::default() };
            if !detach {
                // Watch first, so the start of the answer is not missed.
                let snap: Snapshot = hub.call("thread.watch", json!({ "thread_id": thread_id })).await?;
                view.skip(&snap);
            }
            let turn_id = new_id();
            let request = json!({ "thread_id": thread_id, "turn_id": turn_id, "prompt": prompt, "now": now });
            let turn: Turn = hub.call("turn.send", request).await?;
            if !detach {
                view.skipped.remove(&turn.id);
                view.added = Some(turn_id).filter(|id| *id != turn.id);
                return view.follow(&mut hub, Some(&turn.id)).await;
            }
        }
        Command::Fork { thread, prompt, same_folder } => {
            let from = find(&mut hub, "thread", &thread).await?;
            let request = json!({ "from": from, "id": new_id(), "turn_id": new_id(), "prompt": prompt,
                "worktree": !same_folder });
            let thread: Thread = hub.call("thread.fork", request).await?;
            println!("{}", thread.id);
            if let Some(w) = &thread.worktree {
                eprintln!("branch {} in {}", clean(&w.branch), clean(&w.path));
            }
        }
        Command::Model { thread, model, effort, provider } => {
            let thread: Option<Thread> = match thread {
                Some(t) => {
                    let id = find(&mut hub, "thread", &t).await?;
                    let snap: Snapshot = hub.call("thread.watch", json!({ "thread_id": id })).await?;
                    Some(snap.thread)
                }
                None => None,
            };
            if let Some(t) = thread.as_ref().filter(|_| model.is_some() || effort.is_some()) {
                let model = model.or(t.model.clone());
                let request = json!({ "thread_id": t.id, "model": model, "effort": effort });
                let t: Thread = hub.call("thread.set_model", request).await?;
                let or = |v: Option<String>| clean(v.as_deref().unwrap_or("its default"));
                println!("model {}, effort {}", or(t.model), or(t.effort));
                return Ok(ExitCode::SUCCESS);
            }
            let provider = thread.map_or(provider, |t| t.provider);
            let all: Vec<ModelInfo> = hub.call("model.list", json!({ "provider": provider })).await?;
            for m in all {
                println!("{:28}  {:20}  {}", clean(&m.id), clean(&m.name), clean(&m.efforts.join(" ")));
            }
        }
        Command::Retry { thread, output } => {
            let thread_id = find(&mut hub, "thread", &thread).await?;
            let snap: Snapshot = hub.call("thread.watch", json!({ "thread_id": thread_id })).await?;
            let last = snap.turns.last().context("this thread has no prompts yet")?;
            if !last.status.is_over() || last.status == TurnStatus::Completed {
                bail!("the last prompt is {}, so there is nothing to retry", last.status.as_str());
            }
            let turn_id = new_id();
            let request = json!({ "thread_id": thread_id, "turn_id": turn_id, "prompt": last.prompt });
            let mut view = View { output, ..View::default() };
            view.skip(&snap);
            let _: Turn = hub.call("turn.send", request).await?;
            return view.follow(&mut hub, Some(&turn_id)).await;
        }
        Command::Watch { thread, output } => {
            let thread_id = find(&mut hub, "thread", &thread).await?;
            let snap: Snapshot = hub.call("thread.watch", json!({ "thread_id": thread_id })).await?;
            let mut view = View { output, ..View::default() };
            view.replay(snap);
            return view.follow(&mut hub, None).await;
        }
        Command::Approve { approval, deny, session } => {
            let id = find(&mut hub, "approval", &approval).await?;
            let decision = match (deny, session) {
                (true, _) => Decision::Decline,
                (_, true) => Decision::AcceptForSession,
                _ => Decision::Accept,
            };
            let _: Value =
                hub.call("approval.answer", json!({ "approval_id": id, "decision": decision })).await?;
        }
        Command::Stop { thread } => {
            let id = find(&mut hub, "thread", &thread).await?;
            let _: Value = hub.call("thread.stop", json!({ "thread_id": id })).await?;
        }
        Command::RemoveWorktree { thread, ignored } => {
            let id = find(&mut hub, "thread", &thread).await?;
            let request = json!({ "thread_id": id, "ignored": ignored });
            let w: Worktree = hub.call("thread.remove_worktree", request).await?;
            println!("removed {}; branch {} is still there", clean(&w.path), clean(&w.branch));
        }
        Command::Archive { thread, undo } => {
            let id = find(&mut hub, "thread", &thread).await?;
            let _: Value = hub.call("thread.archive", json!({ "thread_id": id, "archived": !undo })).await?;
        }
        Command::Sessions { text, provider, folder, scripted } => {
            let query =
                SessionQuery { provider, folder: folder.as_deref().map(full).transpose()?, text, scripted };
            let found: Sessions = hub.call("session.list", json!(query)).await?;
            for s in found.sessions {
                let here = s.thread.map(|t| format!("  (thread {})", &t[..8])).unwrap_or_default();
                let title: String = s.title.chars().take(60).collect();
                println!("{}  {}  {}{here}", s.id, clean(&s.cwd), clean(&title));
            }
            if found.more > 0 {
                eprintln!("{} more; add words or --folder to find them", found.more);
            }
        }
        Command::Import { session, provider, folder, read_only, model } => {
            let access = if read_only { Access::ReadOnly } else { Access::Workspace };
            let import = Import { provider, session, cwd: full(&folder)?, access, model };
            let done: Imported = hub.call("session.import", json!(import)).await?;
            println!("{}", done.thread.id);
            eprintln!("{} turns added", done.turns);
        }
        Command::Map { thread } => {
            let id = find(&mut hub, "thread", &thread).await?;
            let graph: Graph = hub.call("thread.graph", json!({ "thread_id": id })).await?;
            let mut depth = std::collections::HashMap::new();
            for n in graph.nodes {
                let d = n.parent.as_ref().map_or(0, |p| depth.get(p).map_or(0, |d| d + 1));
                let took = n.started_at.zip(n.ended_at).map(|(a, b)| format!(", {} s", b - a));
                let who = match n.kind {
                    NodeKind::Thread => format!("{} {}", n.provider.as_str(), &n.id[..8]),
                    kind => kind.as_str().to_owned(),
                };
                let (indent, title, took) = ("  ".repeat(d), clean(&n.title), took.unwrap_or_default());
                println!("{indent}[{who}] {title} ({}{took})", n.status.as_str());
                depth.insert(n.id, d);
            }
        }
        Command::Usage => {
            let all: Vec<Usage> = hub.call("usage.get", json!({ "fresh": true })).await?;
            for u in all {
                println!("{}{}", u.provider.as_str(), u.plan.map(|p| format!(" ({p})")).unwrap_or_default());
                for l in u.limits {
                    let window = match l.minutes {
                        m if m % 1440 == 0 => format!("{} days", m / 1440),
                        m => format!("{} hours", m / 60),
                    };
                    let resets = l.resets_at.map(|at| (at - now()).max(0) / 60);
                    let resets = resets.map(|m| format!(", resets in {} h {} min", m / 60, m % 60));
                    let name = l.name.map(|n| format!("  {}", clean(&n))).unwrap_or_default();
                    println!("  {window:>8}  {:>3.0}%{}{name}", l.used, resets.unwrap_or_default());
                }
                if let Some(e) = u.error {
                    println!("  {}", clean(&e));
                }
            }
        }
        Command::List { archived } => {
            let threads: Vec<ThreadSummary> =
                hub.call("thread.list", json!({ "archived": archived })).await?;
            for t in threads {
                let status = match t.status {
                    _ if !t.approvals.is_empty() => "needs approval",
                    Some(status) => status.as_str(),
                    None => "new",
                };
                let title: String = t.title.chars().take(50).collect();
                let by = t.parent.map(|p| format!("  (for {})", &p[..8])).unwrap_or_default();
                let (id, agent) = (&t.thread.id[..8], t.thread.provider.as_str());
                println!("{id}  {agent:6}  {status:14}  {}  {}{by}", clean(&t.thread.cwd), clean(&title));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn full(folder: &Path) -> Result<String> {
    let folder =
        std::fs::canonicalize(folder).with_context(|| format!("cannot find {}", folder.display()))?;
    Ok(folder.to_str().context("the folder's name is not valid text")?.to_owned())
}

async fn find(hub: &mut Client, kind: &str, prefix: &str) -> Result<String> {
    hub.call("id.find", json!({ "kind": kind, "prefix": prefix })).await
}

async fn daemon(config: Config) -> Result<()> {
    let filter =
        tracing_subscriber::EnvFilter::try_from_env("AGENT_HUB_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .init();
    let home = config.home.clone();
    let mut term = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let hub = Hub::open(config).await?;
    let (listener, address) = api::listen(&home).await?;
    tracing::info!("listening on 127.0.0.1:{}", address.port);
    let result = tokio::select! {
        r = api::serve(listener, hub.clone(), address.token) => r,
        r = tokio::signal::ctrl_c() => r.map_err(Into::into),
        _ = term.recv() => Ok(()),
        _ = hangup.recv() => Ok(()),
        _ = hub.asked_to_end() => Ok(()),
    };
    tracing::info!("stopping agents");
    let _ = std::fs::remove_file(home.join(api::ADDRESS_FILE));
    hub.shutdown().await;
    result
}

/// Agents and commands can print terminal control codes, which must not reach the terminal.
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// Prints a thread as it changes.
#[derive(Default)]
struct View {
    /// The thread being shown. Others are ones it delegated to.
    thread: String,
    output: bool,
    /// Turns that were there before, which `send` does not show.
    skipped: HashSet<String>,
    /// What `send` added to a turn that ran, until the agent takes it up.
    added: Option<String>,
    kinds: HashMap<String, ItemKind>,
    /// Items whose text was already printed as it streamed.
    streamed: HashSet<String>,
    /// The item being streamed on the current line.
    open: Option<String>,
}

impl View {
    fn skip(&mut self, snap: &Snapshot) {
        self.thread = snap.thread.id.clone();
        // Of a turn that runs, only what is new.
        self.kinds = snap.items.iter().map(|i| (i.id.clone(), i.kind)).collect();
        self.streamed = snap.items.iter().filter(|i| !i.text.is_empty()).map(|i| i.id.clone()).collect();
        self.skipped = snap.turns.iter().map(|t| t.id.clone()).collect();
    }

    fn replay(&mut self, snap: Snapshot) {
        self.thread = snap.thread.id.clone();
        for turn in &snap.turns {
            println!("> {}", clean(&turn.prompt));
            for item in snap.items.iter().filter(|i| i.turn_id == turn.id) {
                self.item(item);
                if item.status == ItemStatus::InProgress && !item.text.is_empty() {
                    self.text(&item.id, &item.text);
                }
            }
            for approval in snap.approvals.iter().filter(|a| a.turn_id == turn.id) {
                self.approval(approval);
            }
            if turn.status.is_over() {
                self.end(turn);
            }
        }
        for (thread, approvals) in &snap.delegated {
            self.line();
            println!("[{} {} is working for this thread]", thread.provider.as_str(), &thread.id[..8]);
            for approval in approvals {
                self.approval(approval);
            }
        }
    }

    fn started(&mut self, thread: &Thread, task: &str) {
        self.line();
        let first = clean(task.lines().next().unwrap_or_default());
        println!("[delegated to {} {}] {first}", thread.provider.as_str(), &thread.id[..8]);
    }

    /// Of a thread that this one delegated to, only what the user may need to act on.
    fn delegated(&mut self, e: &Envelope) {
        let id = &e.thread_id[..8];
        match &e.event {
            Event::Approval { approval } => {
                self.line();
                println!("{id}:");
                self.approval(approval);
            }
            Event::Turn { turn } => {
                self.line();
                println!("[{id} {}]", turn.status.as_str());
            }
            _ => {}
        }
    }

    /// Follows the thread, or only until `until` ends.
    async fn follow(&mut self, hub: &mut Client, until: Option<&str>) -> Result<ExitCode> {
        let mut until = until.map(str::to_owned);
        loop {
            let envelope = hub.event().await?;
            if envelope.thread_id != self.thread && !matches!(envelope.event, Event::Lagged) {
                self.delegated(&envelope);
                continue;
            }
            match envelope.event {
                Event::Delegated { thread, task } => self.started(&thread, &task),
                Event::Turn { turn } if self.skipped.contains(&turn.id) => {}
                Event::Turn { turn } => {
                    if turn.status == TurnStatus::Queued && until.is_none() {
                        self.line();
                        println!("> {}", clean(&turn.prompt));
                    }
                    if turn.status.is_over() {
                        self.end(&turn);
                        if until.as_ref() == Some(&turn.id) {
                            // Too late for that turn, so it runs as the next one.
                            if let Some(added) = self.added.take()
                                && turn.status != TurnStatus::Interrupted
                            {
                                until = Some(added);
                                continue;
                            }
                            let ok = turn.status == TurnStatus::Completed;
                            return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE });
                        }
                    }
                }
                Event::Item { item } if self.skipped.contains(&item.turn_id) => {}
                Event::Item { item } => self.item(&item),
                Event::Text { item_id, text } => self.text(&item_id, &text),
                Event::Output { item_id, text } if self.output && self.kinds.contains_key(&item_id) => {
                    self.text(&item_id, &text);
                }
                Event::Output { .. } => {}
                Event::Approval { approval } => self.approval(&approval),
                Event::Thread { .. } => {}
                Event::Lagged => {
                    self.line();
                    bail!("fell behind the daemon; run `hub watch` to catch up");
                }
            }
        }
    }

    /// Ends a half-written line.
    fn line(&mut self) {
        if self.open.take().is_some() {
            println!();
        }
    }

    fn text(&mut self, id: &str, text: &str) {
        let Some(kind) = self.kinds.get(id) else { return };
        if *kind == ItemKind::Reasoning {
            return;
        }
        if self.open.as_deref() != Some(id) {
            self.line();
            self.open = Some(id.to_owned());
        }
        self.streamed.insert(id.to_owned());
        print!("{}", clean(text));
        let _ = std::io::stdout().flush();
    }

    fn item(&mut self, item: &Item) {
        let first = self.kinds.insert(item.id.clone(), item.kind).is_none();
        let over = item.status != ItemStatus::InProgress;
        match item.kind {
            ItemKind::Reasoning => {}
            ItemKind::Prompt => {
                if first {
                    self.line();
                    println!("> {}", clean(&item.text));
                }
                if item.status == ItemStatus::Completed && self.added.as_ref() == Some(&item.id) {
                    self.added = None;
                }
            }
            ItemKind::Message => {
                if over && !self.streamed.contains(&item.id) && !item.text.is_empty() {
                    self.line();
                    println!("{}", clean(&item.text));
                } else if over && self.open.as_deref() == Some(&item.id) {
                    self.line();
                }
            }
            kind => {
                if first {
                    self.line();
                    println!("[{}] {}", kind.as_str(), clean(&item.title));
                    if kind == ItemKind::FileChange {
                        println!("{}", clean(&item.text));
                    }
                }
                let bad = matches!(item.exit_code, Some(1..) | Some(..=-1));
                if over && (item.status != ItemStatus::Completed || bad) {
                    self.line();
                    let code = item.exit_code.map(|c| format!(", exit code {c}")).unwrap_or_default();
                    println!("[{}] {}{code}", kind.as_str(), item.status.as_str());
                }
            }
        }
    }

    fn approval(&mut self, a: &Approval) {
        self.line();
        if a.status == ApprovalStatus::Open {
            println!("[approval needed] {}", clean(&a.detail));
            if let Some(reason) = &a.reason {
                println!("  {}", clean(reason));
            }
            println!("  hub approve {}   (or add --deny)", &a.id[..8]);
        } else {
            println!("[approval {}]", a.decision.map_or(a.status.as_str(), Decision::as_str));
        }
    }

    fn end(&mut self, turn: &Turn) {
        self.line();
        if turn.status != TurnStatus::Completed {
            println!("[turn {}]", turn.status.as_str());
            if turn.status == TurnStatus::NeedsReview {
                println!("  check the folder, then: hub retry {}", &turn.thread_id[..8]);
            }
        }
        if let Some(e) = &turn.error {
            println!("  {}", clean(e));
        }
    }
}
