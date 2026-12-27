//! The connection to the daemon. It runs on a thread of its own, because GPUI and the client use
//! different async runtimes. One connection follows the list, and one the open thread.

use agent_hub::client::Client;
use agent_hub::model::*;
use anyhow::{Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;

const RETRY: Duration = Duration::from_secs(1);
/// How much of a command's output to show at first.
const OUTPUT_BYTES: u64 = 64 * 1024;

/// Something the user asked for, to match the answer with it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A new thread, by its ID.
    New(String),
    /// The prompt written for this thread.
    Send(String),
    /// A copy of this thread.
    Fork(String),
    /// The prompt of this turn, once more.
    Again(String),
    /// The model of this thread.
    Model(String),
    /// This thread.
    Stop(String),
    /// This approval.
    Answer(String),
    /// The daemon itself.
    StartDaemon,
    StopDaemon,
}

#[derive(Debug)]
pub enum Ask {
    /// Start the daemon. The answer is about `Key::StartDaemon`.
    Start,
    /// Change something. Nothing here is ever sent twice by itself.
    Do {
        key: Key,
        method: &'static str,
        params: Value,
    },
    /// Look for sessions. Only the answer to the latest `n` counts.
    Sessions {
        n: u64,
        query: SessionQuery,
    },
    /// One after the other.
    Import(Vec<Import>),
    /// How much of each plan is used. `true` if the user asks to look again.
    Usage(bool),
    /// What this agent offers.
    Models(Provider),
    /// Who started whom, around this thread.
    Graph(String),
    /// Follow this thread, instead of the one before.
    Open(String),
    Older {
        thread_id: String,
        before: String,
    },
    Output {
        item_id: String,
    },
}

#[derive(Debug)]
pub enum News {
    Models {
        provider: Provider,
        result: Result<Vec<ModelInfo>, String>,
    },
    Usage(Result<Vec<Usage>, String>),
    Graph {
        thread: String,
        result: Result<Graph, String>,
    },
    Sessions {
        n: u64,
        result: Result<Sessions, String>,
    },
    Imported {
        session: String,
        result: Result<Imported, String>,
    },
    /// If the connection was lost, an error does not mean that nothing happened.
    Done {
        key: Key,
        result: Result<(), String>,
    },
    Threads(HubSnapshot),
    Thread(ThreadSummary),
    Offline(String),
    Opened(Snapshot),
    Event(Envelope),
    Older {
        before: String,
        page: Page,
    },
    NoOlder,
    Output {
        item_id: String,
        end: OutputEnd,
    },
    NoOutput {
        item_id: String,
        why: String,
    },
}

pub struct Link {
    pub news: mpsc::Receiver<News>,
    /// Dropping it ends the connection.
    pub asks: mpsc::UnboundedSender<Ask>,
}

/// Connects to the daemon that uses `home`, and again whenever the connection is lost.
pub fn start(home: PathBuf) -> Link {
    // If the window falls behind, reading stops, and the daemon says so instead of using memory.
    let (tx, news) = mpsc::channel(1024);
    let (asks, rx) = mpsc::unbounded_channel();
    let run = move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
        runtime.expect("the system can start a runtime").block_on(run(home, tx, rx));
    };
    std::thread::Builder::new().name("daemon".into()).spawn(run).expect("the system can start a thread");
    Link { news, asks }
}

async fn run(home: PathBuf, news: mpsc::Sender<News>, mut asks: mpsc::UnboundedReceiver<Ask>) {
    let (list_home, list_news) = (home.clone(), news.clone());
    tokio::spawn(async move {
        loop {
            let Err(e) = list(&list_home, &list_news).await;
            if list_news.send(News::Offline(format!("{e:#}"))).await.is_err() {
                return;
            }
            tokio::time::sleep(RETRY).await;
        }
    });
    let mut open: Option<(tokio::task::JoinHandle<()>, mpsc::UnboundedSender<Ask>)> = None;
    while let Some(ask) = asks.recv().await {
        match ask {
            Ask::Start => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    let result = crate::start::daemon(&home).await.map_err(|e| format!("{e:#}"));
                    let _ = news.send(News::Done { key: Key::StartDaemon, result }).await;
                });
            }
            // On a connection of its own, because making a worktree can take a while.
            Ask::Do { key, method, params } => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    let result = once(&home, method, params).await.map(|_| ());
                    let _ = news.send(News::Done { key, result }).await;
                });
            }
            Ask::Sessions { n, query } => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    let result = once(&home, "session.list", serde_json::json!(query)).await.and_then(read);
                    let _ = news.send(News::Sessions { n, result }).await;
                });
            }
            Ask::Usage(fresh) => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    let params = serde_json::json!({ "fresh": fresh });
                    let _ =
                        news.send(News::Usage(once(&home, "usage.get", params).await.and_then(read))).await;
                });
            }
            Ask::Models(provider) => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    let params = serde_json::json!({ "provider": provider });
                    let result = once(&home, "model.list", params).await.and_then(read);
                    let _ = news.send(News::Models { provider, result }).await;
                });
            }
            Ask::Graph(thread) => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    let params = serde_json::json!({ "thread_id": thread });
                    let result = once(&home, "thread.graph", params).await.and_then(read);
                    let _ = news.send(News::Graph { thread, result }).await;
                });
            }
            Ask::Import(all) => {
                let (home, news) = (home.clone(), news.clone());
                tokio::spawn(async move {
                    for import in all {
                        let result =
                            once(&home, "session.import", serde_json::json!(import)).await.and_then(read);
                        let _ = news.send(News::Imported { session: import.session, result }).await;
                    }
                });
            }
            Ask::Open(id) => {
                if let Some((task, _)) = open.take() {
                    task.abort();
                }
                let (tx, mut rx) = mpsc::unbounded_channel();
                let (home, news) = (home.clone(), news.clone());
                let task = tokio::spawn(async move {
                    // The list already says why there is no connection.
                    while thread(&home, &id, &news, &mut rx).await.is_err() && !news.is_closed() {
                        tokio::time::sleep(RETRY).await;
                    }
                });
                open = Some((task, tx));
            }
            ask => {
                if let Some((_, tx)) = &open {
                    let _ = tx.send(ask);
                }
            }
        }
    }
}

fn read<T: serde::de::DeserializeOwned>(answer: Value) -> Result<T, String> {
    serde_json::from_value(answer).map_err(|e| format!("the daemon sent something else: {e}"))
}

/// One request on a connection of its own.
async fn once(home: &Path, method: &str, params: Value) -> Result<Value, String> {
    let done = async { Client::connect(home).await?.call(method, params).await };
    done.await.map_err(|e| format!("{e:#}"))
}

async fn list(home: &Path, news: &mpsc::Sender<News>) -> Result<std::convert::Infallible> {
    let mut client = Client::connect(home).await?;
    news.send(News::Threads(client.call("hub.watch", serde_json::json!({})).await?)).await?;
    loop {
        match client.event().await?.event {
            Event::Thread { summary } => news.send(News::Thread(summary)).await?,
            Event::Lagged => bail!("fell behind the daemon"),
            _ => {}
        }
    }
}

/// Follows one thread. Returns only if another is opened, or with why it cannot go on.
async fn thread(
    home: &Path,
    id: &str,
    news: &mpsc::Sender<News>,
    asks: &mut mpsc::UnboundedReceiver<Ask>,
) -> Result<()> {
    let mut client = Client::connect(home).await?;
    // Meant for the connection before.
    while asks.try_recv().is_ok() {}
    news.send(News::Opened(client.call("thread.watch", serde_json::json!({ "thread_id": id })).await?))
        .await?;
    loop {
        tokio::select! {
                   e = client.event() => {
                       let e = e?;
                       if matches!(e.event, Event::Lagged) {
                           bail!("fell behind the daemon");
                       }
                       news.send(News::Event(e)).await?;
                   }
                   ask = asks.recv() => {
                       let answer = match ask {
                           None => return Ok(()),
                           Some(
                               Ask::Start | Ask::Open(_) | Ask::Do { .. } | Ask::Sessions { .. } | Ask::Import(_)
        | Ask::Usage(_) | Ask::Graph(_) | Ask::Models(_),
                           ) => {
                               unreachable!("handled by the caller")
                           }
                           Some(Ask::Older { thread_id, before }) => {
                               let p = serde_json::json!({ "thread_id": thread_id, "before": before });
                               match client.call("thread.history", p).await {
                                   Ok(page) => News::Older { before, page },
                                   Err(_) => News::NoOlder,
                               }
                           }
                           Some(Ask::Output { item_id }) => {
                               let p = serde_json::json!({ "item_id": item_id, "bytes": OUTPUT_BYTES });
                               match client.call("item.output", p).await {
                                   Ok(end) => News::Output { item_id, end },
                                   Err(e) => News::NoOutput { item_id, why: format!("{e:#}") },
                               }
                           }
                       };
                       news.send(answer).await?;
                   }
               }
    }
}
