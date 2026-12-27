//! A daemon in a temporary folder with invented threads, to look at the window without any agent.
//! `cargo run --example demo_daemon -- <folder> [items in the long thread]`, then start the app with
//! `AGENT_HUB_HOME=<folder>`.

use agent_hub::hub::{Config, Hub};
use agent_hub::model::*;
use agent_hub::store::Tx;
use agent_hub::{api, store::Store};
use std::time::Duration;

struct Demo {
    store: Store,
    at: i64,
}

impl Demo {
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Tx) -> anyhow::Result<T> + Send + 'static,
    ) -> T {
        self.store.write(f).await.unwrap()
    }

    async fn thread(
        &self,
        provider: Provider,
        dir: &str,
        access: Access,
        branch: Option<&str>,
        parent: Option<&Turn>,
    ) -> Thread {
        let thread = Thread {
            id: new_id(),
            provider,
            cwd: format!("/Users/someone/code/{dir}"),
            model: Some(
                match provider {
                    Provider::Codex => "gpt-6-luna",
                    Provider::Claude => "claude-sonnet-5-6",
                    Provider::Antigravity => "gemini-4-neon-medium",
                }
                .into(),
            ),
            effort: None,
            access,
            native_id: None,
            worktree: branch.map(|b| Worktree { repo: String::new(), path: String::new(), branch: b.into() }),
            delegate: false,
            parent_turn: parent.map(|t| t.id.clone()),
            forked_from: None,
            title: None,
        };
        let saved = thread.clone();
        self.write(move |tx| tx.add_thread(&saved)).await;
        thread
    }

    async fn turn(&mut self, thread: &Thread, prompt: &str, status: TurnStatus, error: Option<&str>) -> Turn {
        self.at += 60;
        let turn = Turn {
            id: new_id(),
            thread_id: thread.id.clone(),
            prompt: prompt.into(),
            status,
            native_id: None,
            error: error.map(Into::into),
            created_at: self.at,
            ended_at: status.is_over().then_some(self.at + 30),
        };
        let saved = turn.clone();
        self.write(move |tx| tx.save_turn(&saved)).await;
        turn
    }

    async fn item(&self, turn: &Turn, kind: ItemKind, title: &str, text: &str, code: Option<i64>) -> Item {
        let item = Item {
            id: new_id(),
            turn_id: turn.id.clone(),
            native_id: new_id(),
            kind,
            status: ItemStatus::Completed,
            title: title.into(),
            text: text.into(),
            exit_code: code,
            output_file: None,
            parent: None,
            started_at: None,
            ended_at: None,
        };
        let (thread, saved) = (turn.thread_id.clone(), item.clone());
        self.write(move |tx| tx.save_item(&thread, &saved)).await;
        item
    }

    async fn ask(&self, turn: &Turn, detail: &str, reason: &str) {
        let approval = Approval {
            id: new_id(),
            turn_id: turn.id.clone(),
            kind: ItemKind::Command,
            detail: detail.into(),
            reason: Some(reason.into()),
            status: ApprovalStatus::Open,
            decision: None,
        };
        let thread = turn.thread_id.clone();
        self.write(move |tx| tx.save_approval(&thread, &approval)).await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args = std::env::args().skip(1);
    let home = args.next().expect("a folder for its data");
    let long: usize = args.next().map_or(0, |n| n.parse().expect("a number"));
    let mut config = Config::from_env().unwrap();
    config.home = home.clone().into();
    let hub = Hub::open(config).await.unwrap();
    let mut d = Demo { store: hub.store.clone(), at: now() - 3600 };
    use Access::*;
    use ItemKind::*;
    use TurnStatus::*;

    let t = d.thread(Provider::Antigravity, "storefront", Workspace, None, None).await;
    let turn = d.turn(&t, "Update the setup steps in the README.", Completed, None).await;
    d.item(&turn, Message, "", "The setup steps now match `package.json`.", None).await;

    let t = d.thread(Provider::Claude, "notes-app", ReadOnly, None, None).await;
    let turn = d.turn(&t, "Explain how sync resolves conflicts", Completed, None).await;
    let answer = "The newest edit wins **for each field**, not for the whole note.\n\n\
        1. Two people can change the title and the body at the same time.\n\
        2. If both changed the same field, the later one wins.\n\n\
        ```rust\nfn newest(a: Edit, b: Edit) -> Edit {\n    if a.at > b.at { a } else { b }\n}\n```\n\n\
        | Field | Rule |\n|---|---|\n| title | newest |\n| tags | joined |\n\n\
        See [the docs](https://example.com). ![a picture](https://example.com/a.png)";
    d.item(&turn, Message, "", answer, None).await;
    let shell =
        "for f in notes/*.md; do\n  echo \"$f\" # each note\n  wc -l \"$f\" | sort -n > /tmp/out.txt\ndone";
    d.item(&turn, Command, shell, "", Some(0)).await;
    let notes = "-# Sync\n+# How sync works\n \n-The newest edit wins.\n+The newest edit wins **for each field**. See `newest` in [merge.rs](src/merge.rs).\n+\n+- title\n+- tags";
    d.item(&turn, FileChange, "/Users/someone/code/notes-app/docs/sync.md", notes, None).await;
    let try_it = "To try it:\n\n```bash\ncargo test --lib merge -- --nocapture # only these\nSYNC_URL=\"http://localhost:8080\" npm run dev && open \"$SYNC_URL\"\n```";
    d.item(&turn, Message, "", try_it, None).await;
    let turn = d.turn(&t, "And what about deleted notes?", Failed, Some("You've hit your usage limit")).await;
    d.item(&turn, Reasoning, "", "The user asks about deletions.", None).await;

    let t = d.thread(Provider::Codex, "notes-app", Workspace, None, None).await;
    let why = "agent-hub stopped during this turn, and the agent did some work but has no record of it";
    let turn = d.turn(&t, "Move settings to the new schema", NeedsReview, Some(why)).await;
    d.item(&turn, Message, "", "I wrote the migration and am running it on a copy of the data.", None).await;

    if long > 0 {
        let t = d.thread(Provider::Codex, "big", Workspace, None, None).await;
        for n in 0..long / 100 {
            let turn = d.turn(&t, &format!("Part {n}"), Completed, None).await;
            for i in 0..50 {
                let text = format!(
                    "Step {i} of part {n}: **looked** at `file_{i}.rs`.\n\n- one\n- two\n\n{}",
                    "Some more words. ".repeat(i)
                );
                d.item(&turn, Message, "", &text, None).await;
                d.item(&turn, FileChange, &format!("/x/file_{i}.rs"), "-old\n+new\n+newer\n", None).await;
            }
        }
    }

    let t = d.thread(Provider::Codex, "notes-app", Workspace, Some("hub/c07d"), None).await;
    let busy = d.turn(&t, "Make the test suite faster", Running, None).await;
    let streamed = d.item(&busy, Message, "", "", None).await;
    let mut streamed = Item { status: ItemStatus::InProgress, ..streamed };
    streamed.id = new_id();
    streamed.native_id = new_id();
    let (thread, saved) = (t.id.clone(), streamed.clone());
    d.write(move |tx| tx.save_item(&thread, &saved)).await;

    let t = d.thread(Provider::Codex, "storefront", Workspace, Some("hub/3f2a"), None).await;
    let prompt = "Stop double charges when a payment is retried\n\nCustomers are sometimes charged twice when a payment times out and we retry. Find out why and fix it.";
    let turn = d.turn(&t, prompt, Running, None).await;
    d.item(&turn, Message, "", "The retry sends a new request with no idempotency key, so the payment provider treats it as a second charge. I will reuse one key per order.", None).await;
    let mut command = d.item(&turn, Command, "rg -n \"createCharge\" src", "", Some(0)).await;
    let name = format!("{}.log", command.id);
    std::fs::write(
        std::path::Path::new(&home).join("output").join(&name),
        "\u{1b}[35msrc/checkout/charge.ts\u{1b}[0m:14:export async function createCharge(order: Order) {\nsrc/checkout/retry.ts:22:  return createCharge(order);\n",
    )
    .unwrap();
    command.output_file = Some(name);
    let (thread, saved) = (t.id.clone(), command);
    d.write(move |tx| tx.save_item(&thread, &saved)).await;
    let diff = "@@ -14,5 +14,6 @@\n export async function createCharge(order: Order) {\n-  return provider.charge({ amount: order.total });\n+  const key = `order-${order.id}`;\n+  return provider.charge({ amount: order.total, key });\n }";
    d.item(&turn, FileChange, "/Users/someone/code/storefront/src/checkout/charge.ts", diff, None).await;
    d.item(&turn, Command, "npm test -- checkout", "", Some(1)).await;
    let child = d.thread(Provider::Claude, "storefront", ReadOnly, None, Some(&turn)).await;
    let asked = d.turn(&child, "Review the retry change", Running, None).await;
    d.ask(&asked, "git diff main -- src/checkout", "Read-only threads ask before every command.").await;
    d.item(
        &turn,
        Message,
        "",
        "The code change is in place. Next I want to run the payment tests, which need the test database.",
        None,
    )
    .await;
    d.ask(&turn, "docker compose up -d test-db", "The payment tests need the test database.").await;

    let (listener, address) = api::listen(std::path::Path::new(&home)).await.unwrap();
    tokio::spawn(api::serve(listener, hub.clone(), address.token));
    println!("ready");
    // One thread goes on writing.
    for n in (0..6).cycle() {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let word =
            ["Most ", "of the time ", "goes to ", "`sync.test.ts`, ", "which waits ", "for real timers.\n\n"]
                [n];
        let (thread, id) = (busy.thread_id.clone(), streamed.id.clone());
        hub.store
            .stream(move |s| {
                s.text(&thread, id, word.into());
                Ok(())
            })
            .await
            .unwrap();
    }
}
