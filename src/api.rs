//! The WebSocket API. Clients send `{"id", "method", "params"}` and get `{"id", "result"}` or
//! `{"id", "error"}`. After `hub.watch` or `thread.watch` they also get `{"event"}` messages, until
//! they disconnect. So a client that shows one thread after another opens a connection for each.

use crate::agent::Choice;
use crate::delegation::{MAX_WAIT, Task};
use crate::hub::Hub;
use crate::model::*;
use crate::store;
use anyhow::{Context, Result, bail};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;

const MAX_REQUEST: usize = 4 * 1024 * 1024;

/// How clients find the daemon. Only the owner can read the file.
#[derive(Serialize, Deserialize)]
pub struct Address {
    pub port: u16,
    pub token: String,
}

pub const ADDRESS_FILE: &str = "daemon.json";

#[derive(Clone)]
struct App {
    hub: Arc<Hub>,
    token: Arc<str>,
}

/// Listens on a free port and writes the address file.
pub async fn listen(home: &Path) -> Result<(TcpListener, Address)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let address = Address { port: listener.local_addr()?.port(), token };
    // Written aside and renamed, so a client never reads half a file.
    let temp = home.join("daemon.json.tmp");
    let _ = std::fs::remove_file(&temp);
    let mut file = std::fs::File::options().write(true).create_new(true).mode(0o600).open(&temp)?;
    file.write_all(&serde_json::to_vec(&address)?)?;
    std::fs::rename(&temp, home.join(ADDRESS_FILE))?;
    Ok((listener, address))
}

pub async fn serve(listener: TcpListener, hub: Arc<Hub>, token: String) -> Result<()> {
    let app = Router::new().route("/", get(connect)).with_state(App { hub, token: token.into() });
    Ok(axum::serve(listener, app).await?)
}

async fn connect(State(app): State<App>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    // Browsers always send an origin, and no web page should reach the agents.
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let given = headers.get(header::AUTHORIZATION).map(|v| v.as_bytes()).unwrap_or_default();
    if !same(given, format!("Bearer {}", app.token).as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.max_message_size(MAX_REQUEST).on_upgrade(move |socket| client(app.hub, socket))
}

/// Compares without revealing, through timing, how much of the token was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[derive(Deserialize)]
struct Call {
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

async fn client(hub: Arc<Hub>, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (out, mut outbox) = mpsc::channel::<String>(256);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        while let Some(text) = outbox.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(message)) = stream.next().await {
        let Message::Text(text) = message else { continue };
        // Each runs by itself, so a slow stop does not hold up an approval.
        tasks.spawn(handle(hub.clone(), out.clone(), text.to_string()));
        while tasks.try_join_next().is_some() {}
    }
    // Dropping the set ends this client's watches. Requests already with an actor still finish.
}

async fn handle(hub: Arc<Hub>, out: mpsc::Sender<String>, text: String) {
    let call: Call = match serde_json::from_str(&text) {
        Ok(call) => call,
        Err(e) => {
            let _ = out.send(json!({ "id": null, "error": format!("bad request: {e}") }).to_string()).await;
            return;
        }
    };
    match call.method.as_str() {
        "hub.watch" => return watch_all(hub, out, call).await,
        "thread.watch" => return watch(hub, out, call).await,
        _ => {}
    }
    let reply = match dispatch(&hub, &call.method, call.params).await {
        Ok(result) => json!({ "id": call.id, "result": result }),
        Err(e) => json!({ "id": call.id, "error": format!("{e:#}") }),
    };
    let _ = out.send(reply.to_string()).await;
}

fn params<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).context("bad parameters")
}

async fn dispatch(hub: &Arc<Hub>, method: &str, p: Value) -> Result<Value> {
    #[derive(Deserialize)]
    struct Send {
        thread_id: String,
        turn_id: String,
        prompt: String,
        #[serde(default)]
        now: bool,
    }
    #[derive(Deserialize)]
    struct ThreadId {
        thread_id: String,
    }
    #[derive(Deserialize)]
    struct InWorktree {
        thread: Thread,
        branch: Option<String>,
    }
    #[derive(Deserialize)]
    struct RemoveWorktree {
        thread_id: String,
        ignored: bool,
    }
    #[derive(Deserialize)]
    struct Delegate {
        parent: String,
        task: Task,
    }
    #[derive(Deserialize)]
    struct Wait {
        parent: String,
        threads: Option<Vec<String>>,
        seconds: Option<u64>,
    }
    #[derive(Deserialize)]
    struct ReadChild {
        parent: String,
        thread: String,
    }
    #[derive(Deserialize)]
    struct Answer {
        approval_id: String,
        decision: Decision,
    }
    #[derive(Deserialize)]
    struct List {
        #[serde(default)]
        archived: bool,
    }
    #[derive(Deserialize)]
    struct History {
        thread_id: String,
        before: String,
    }
    #[derive(Deserialize)]
    struct Archive {
        thread_id: String,
        archived: bool,
    }
    #[derive(Deserialize)]
    struct Output {
        item_id: String,
        bytes: u64,
    }
    #[derive(Deserialize)]
    struct Find {
        kind: String,
        prefix: String,
    }
    Ok(match method {
        "thread.new" => json!(hub.new_thread(params(p)?).await?),
        "thread.new_in_worktree" => {
            let p: InWorktree = params(p)?;
            json!(hub.new_thread_in_worktree(p.thread, p.branch).await?)
        }
        "thread.fork" => {
            #[derive(Deserialize)]
            struct ForkOf {
                from: String,
                #[serde(flatten)]
                new: crate::hub::Fork,
            }
            let p: ForkOf = params(p)?;
            json!(hub.fork(p.from, p.new).await?)
        }
        "thread.remove_worktree" => {
            let p: RemoveWorktree = params(p)?;
            json!(hub.remove_worktree(&p.thread_id, p.ignored).await?)
        }
        "thread.list" => {
            let List { archived } = params(p)?;
            json!(hub.store.read(move |db, _| store::list(db, archived)).await?)
        }
        "thread.history" => {
            let p: History = params(p)?;
            json!(hub.history(p.thread_id, p.before).await?)
        }
        "thread.archive" => {
            let p: Archive = params(p)?;
            json!(hub.archive(p.thread_id, p.archived).await?)
        }
        "item.output" => {
            let p: Output = params(p)?;
            json!(hub.output(p.item_id, p.bytes).await?)
        }
        "thread.graph" => {
            let id = params::<ThreadId>(p)?.thread_id;
            json!(hub.store.read(move |db, _| store::graph(db, &id)).await?)
        }
        "thread.set_model" => {
            #[derive(Deserialize)]
            struct Set {
                thread_id: String,
                model: Option<String>,
                effort: Option<String>,
            }
            let p: Set = params(p)?;
            json!(hub.choose_model(&p.thread_id, Choice { model: p.model, effort: p.effort }).await?)
        }
        "model.list" => {
            #[derive(Deserialize)]
            struct Of {
                provider: Provider,
            }
            json!(hub.models(params::<Of>(p)?.provider).await?)
        }
        "usage.get" => {
            #[derive(Deserialize)]
            struct Look {
                #[serde(default)]
                fresh: bool,
            }
            json!(hub.usage(params::<Look>(p)?.fresh).await)
        }
        "session.list" => json!(hub.sessions(params(p)?).await?),
        "session.import" => json!(hub.import(params(p)?).await?),
        "hub.stop" => {
            hub.ask_to_end();
            json!(null)
        }
        "thread.stop" => json!(hub.stop(&params::<ThreadId>(p)?.thread_id).await?),
        "turn.send" => {
            let p: Send = params(p)?;
            json!(hub.send(&p.thread_id, p.turn_id, p.prompt, p.now).await?)
        }
        "delegate.start" => {
            let p: Delegate = params(p)?;
            hub.delegate(p.parent, p.task).await?
        }
        "delegate.wait" => {
            let p: Wait = params(p)?;
            hub.wait_for_children(&p.parent, p.threads, p.seconds.unwrap_or(MAX_WAIT)).await?
        }
        "delegate.read" => {
            let p: ReadChild = params(p)?;
            hub.read_child(&p.parent, p.thread).await?
        }
        "approval.answer" => {
            let p: Answer = params(p)?;
            json!(hub.answer(p.approval_id, p.decision).await?)
        }
        "id.find" => {
            let p: Find = params(p)?;
            let table = match p.kind.as_str() {
                "thread" => "thread",
                "approval" => "approval",
                other => bail!("cannot look up {other}"),
            };
            json!(hub.store.read(move |db, _| store::find_id(db, table, &p.prefix)).await?)
        }
        other => bail!("unknown method {other}"),
    })
}

/// Sends the list of threads as it is now, then each thread whose summary changes, new ones included.
async fn watch_all(hub: Arc<Hub>, out: mpsc::Sender<String>, call: Call) {
    let mut events = hub.store.subscribe();
    let read = |db: &_, seq| Ok(HubSnapshot { seq, threads: store::list(db, false)? });
    let (seen, reply) = match hub.store.read(read).await {
        Ok(s) => (s.seq, json!({ "id": call.id, "result": s })),
        Err(e) => (u64::MAX, json!({ "id": call.id, "error": format!("{e:#}") })),
    };
    if out.send(reply.to_string()).await.is_err() || seen == u64::MAX {
        return;
    }
    loop {
        let event = match events.recv().await {
            Ok(e) if e.seq > seen && matches!(e.event, Event::Thread { .. }) => e,
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let lagged = Envelope { seq: 0, thread_id: String::new(), event: Event::Lagged };
                let _ = out.send(json!({ "event": lagged }).to_string()).await;
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if out.send(json!({ "event": event }).to_string()).await.is_err() {
            return;
        }
    }
}

/// Sends the thread as it is now, then every later change.
async fn watch(hub: Arc<Hub>, out: mpsc::Sender<String>, call: Call) {
    let thread_id = call.params["thread_id"].as_str().unwrap_or_default().to_owned();
    // Subscribe first, so nothing falls between the snapshot and the first event.
    let mut events = hub.store.subscribe();
    let snapshot = match hub.snapshot(thread_id.clone()).await {
        Ok(s) => s,
        Err(e) => {
            let _ = out.send(json!({ "id": call.id, "error": format!("{e:#}") }).to_string()).await;
            return;
        }
    };
    let seen = snapshot.seq;
    let mut children: HashSet<String> = snapshot.delegated.iter().map(|(t, _)| t.id.clone()).collect();
    if out.send(json!({ "id": call.id, "result": snapshot }).to_string()).await.is_err() {
        return;
    }
    loop {
        let event = match events.recv().await {
            Ok(e) if e.seq <= seen || matches!(e.event, Event::Thread { .. }) => continue,
            Ok(e) if e.thread_id == thread_id => {
                if let Event::Delegated { thread, .. } = &e.event {
                    children.insert(thread.id.clone());
                }
                e
            }
            Ok(e) if children.contains(&e.thread_id) => match &e.event {
                Event::Approval { .. } => e,
                Event::Turn { turn } if turn.status.is_over() => e,
                _ => continue,
            },
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let lagged = Envelope { seq: 0, thread_id, event: Event::Lagged };
                let _ = out.send(json!({ "event": lagged }).to_string()).await;
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if out.send(json!({ "event": event }).to_string()).await.is_err() {
            return;
        }
    }
}
