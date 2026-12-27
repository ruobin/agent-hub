//! A client for the daemon's API. The command line uses it, and so can other programs.

use crate::api::{ADDRESS_FILE, Address};
use crate::model::Envelope;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::Path;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Message, http::header};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    events: VecDeque<Envelope>,
}

impl Client {
    pub async fn connect(home: &Path) -> Result<Self> {
        let hint = "agent-hub is not running; start it with `hub daemon`";
        let address: Address =
            serde_json::from_slice(&std::fs::read(home.join(ADDRESS_FILE)).context(hint)?)?;
        let mut request = format!("ws://127.0.0.1:{}/", address.port).into_client_request()?;
        request.headers_mut().insert(header::AUTHORIZATION, format!("Bearer {}", address.token).parse()?);
        // One long turn can be larger than the usual limits, and the daemon is trusted.
        let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        let (socket, _) =
            tokio_tungstenite::connect_async_with_config(request, Some(config), true).await.context(hint)?;
        Ok(Self { socket, next_id: 0, events: VecDeque::new() })
    }

    async fn receive(&mut self) -> Result<Value> {
        while let Some(message) = self.socket.next().await {
            match message.context("lost the connection to the daemon")? {
                Message::Text(text) => return Ok(serde_json::from_str(&text)?),
                Message::Close(_) => break,
                _ => {}
            }
        }
        Err(anyhow!("the daemon closed the connection"))
    }

    pub async fn call<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> Result<T> {
        self.next_id += 1;
        let request = json!({ "id": self.next_id, "method": method, "params": params });
        self.socket.send(Message::Text(request.to_string().into())).await?;
        loop {
            let mut reply = self.receive().await?;
            if let Some(event) = reply.get_mut("event") {
                self.events.push_back(serde_json::from_value(event.take())?);
            } else if reply["id"] == self.next_id {
                if let Some(e) = reply["error"].as_str() {
                    bail!("{e}");
                }
                return Ok(serde_json::from_value(reply["result"].take())?);
            }
        }
    }

    pub async fn event(&mut self) -> Result<Envelope> {
        if let Some(event) = self.events.pop_front() {
            return Ok(event);
        }
        loop {
            if let Some(event) = self.receive().await?.get_mut("event") {
                return Ok(serde_json::from_value(event.take())?);
            }
        }
    }
}
