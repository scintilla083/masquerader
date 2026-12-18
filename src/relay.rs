//! Client of the WalletConnect relay: one websocket with reconnects and resubscription.

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::{Instant, interval, sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as WsError, Message},
};
use url::Url;

use crate::crypto::{Key, random, relay_jwt};

const RELAY_URL: &str = "wss://relay.walletconnect.org";
/// Replaces the address of the relay in tests.
const RELAY_OVERRIDE: &str = "MASQUERADER_RELAY";
const USER_AGENT: &str = "wc-2/js-2.23.9/linux/node";
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENCE_LIMIT: Duration = Duration::from_secs(60);
const MAX_FIRST_ATTEMPTS: u32 = 5;
const CLOSE_UNAUTHORIZED: u16 = 3000;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub enum RelayEvent {
    Connected,
    Disconnected(String),
    /// The relay will not be retried any more.
    Failed(String),
    Message {
        topic: String,
        message: String,
    },
}

struct Call {
    method: &'static str,
    params: Value,
    reply: oneshot::Sender<Result<Value>>,
}

#[derive(Clone)]
pub struct Relay(mpsc::UnboundedSender<Call>);

impl Relay {
    /// Starts the connection. It lives until every `Relay` clone is dropped.
    pub fn start(project_id: &str) -> (Self, mpsc::UnboundedReceiver<RelayEvent>) {
        let (calls_tx, calls) = mpsc::unbounded_channel();
        let (events, events_rx) = mpsc::unbounded_channel();
        let worker = Worker {
            project_id: project_id.to_owned(),
            seed: random(),
            calls,
            events,
            pending: BTreeMap::new(),
            topics: Vec::new(),
        };
        tokio::spawn(worker.run());
        (Self(calls_tx), events_rx)
    }

    pub async fn subscribe(&self, topic: &str) -> Result<()> {
        self.call("irn_subscribe", json!({"topic": topic}))
            .await
            .map(drop)
    }

    pub async fn publish(&self, topic: &str, message: String, ttl: u32, tag: u32) -> Result<()> {
        let params = json!({
            "topic": topic, "message": message, "ttl": ttl, "tag": tag, "prompt": false,
        });
        self.call("irn_publish", params).await.map(drop)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        let (reply, answer) = oneshot::channel();
        let closed = || anyhow!("the relay connection is closed");
        self.0
            .send(Call {
                method,
                params,
                reply,
            })
            .map_err(|_| closed())?;
        timeout(CALL_TIMEOUT, answer)
            .await
            .map_err(|_| anyhow!("the relay did not answer {method}"))?
            .map_err(|_| closed())?
    }
}

enum Closed {
    /// Nobody needs the connection any more.
    Finished,
    Lost(String),
    Fatal(String),
}

struct Worker {
    project_id: String,
    seed: Key,
    calls: mpsc::UnboundedReceiver<Call>,
    events: mpsc::UnboundedSender<RelayEvent>,
    /// Calls without an answer; they are sent again after a reconnect.
    pending: BTreeMap<u64, Call>,
    topics: Vec<String>,
}

impl Worker {
    async fn run(mut self) {
        let mut attempt = 0;
        let mut was_connected = false;
        loop {
            let closed = match self.connect().await {
                Ok(socket) => {
                    (attempt, was_connected) = (0, true);
                    self.emit(RelayEvent::Connected);
                    self.serve(socket).await
                }
                Err(closed) => closed,
            };
            attempt += 1;
            match closed {
                Closed::Finished => return,
                Closed::Fatal(reason) => return self.emit(RelayEvent::Failed(reason)),
                Closed::Lost(reason) if !was_connected && attempt >= MAX_FIRST_ATTEMPTS => {
                    return self.emit(RelayEvent::Failed(reason));
                }
                Closed::Lost(reason) => self.emit(RelayEvent::Disconnected(reason)),
            }
            if self.calls.is_closed() {
                return;
            }
            sleep(Duration::from_secs(1 << attempt.min(4))).await;
        }
    }

    fn emit(&self, event: RelayEvent) {
        // The receiver disappears only when the session is over.
        let _ = self.events.send(event);
    }

    async fn connect(&self) -> Result<Socket, Closed> {
        let subject = hex::encode(random::<32>());
        let jwt = relay_jwt(
            &self.seed,
            &subject,
            RELAY_URL,
            chrono::Utc::now().timestamp(),
        );
        let query = [
            ("auth", jwt.as_str()),
            ("projectId", &self.project_id),
            ("ua", USER_AGENT),
            ("useOnCloseEvent", "true"),
        ];
        let address = std::env::var(RELAY_OVERRIDE).unwrap_or_else(|_| RELAY_URL.to_owned());
        let url = Url::parse_with_params(&address, query)
            .map_err(|error| Closed::Fatal(format!("relay address: {error}")))?;
        match timeout(CONNECT_TIMEOUT, connect_async(url.as_str())).await {
            Ok(Ok((socket, _))) => Ok(socket),
            Ok(Err(WsError::Http(response))) if response.status().is_client_error() => {
                let body = response.body().as_deref().unwrap_or_default();
                let body = String::from_utf8_lossy(body);
                Err(Closed::Fatal(format!(
                    "the relay refused the connection: {} {body}",
                    response.status()
                )))
            }
            Ok(Err(error)) => Err(Closed::Lost(error.to_string())),
            Err(_) => Err(Closed::Lost("the relay does not respond".into())),
        }
    }

    async fn serve(&mut self, mut socket: Socket) -> Closed {
        if let Err(error) = self.restore(&mut socket).await {
            return Closed::Lost(error.to_string());
        }
        let mut ping = interval(PING_EVERY);
        let mut last_seen = Instant::now();
        loop {
            let sent = tokio::select! {
                call = self.calls.recv() => match call {
                    Some(call) => self.send_call(&mut socket, call).await,
                    None => {
                        let _ = socket.close(None).await;
                        return Closed::Finished;
                    }
                },
                frame = socket.next() => {
                    last_seen = Instant::now();
                    match frame {
                        Some(Ok(Message::Text(text))) => self.on_text(&mut socket, &text).await,
                        Some(Ok(Message::Close(frame))) => return close_reason(frame),
                        Some(Ok(_)) => Ok(()),
                        Some(Err(error)) => Err(error),
                        None => return Closed::Lost("the relay closed the connection".into()),
                    }
                }
                _ = ping.tick() => {
                    if last_seen.elapsed() > SILENCE_LIMIT {
                        return Closed::Lost("the relay went silent".into());
                    }
                    socket.send(Message::Ping(Default::default())).await
                }
            };
            if let Err(error) = sent {
                return Closed::Lost(error.to_string());
            }
        }
    }

    /// Repeats subscriptions and unanswered calls on a fresh socket.
    async fn restore(&mut self, socket: &mut Socket) -> Result<(), WsError> {
        for topic in &self.topics {
            send(socket, rpc_id(), "irn_subscribe", &json!({"topic": topic})).await?;
        }
        self.pending.retain(|_, call| !call.reply.is_closed());
        for (id, call) in &self.pending {
            send(socket, *id, call.method, &call.params).await?;
        }
        Ok(())
    }

    async fn send_call(&mut self, socket: &mut Socket, call: Call) -> Result<(), WsError> {
        let id = rpc_id();
        let sent = send(socket, id, call.method, &call.params).await;
        self.pending.insert(id, call);
        sent
    }

    async fn on_text(&mut self, socket: &mut Socket, text: &str) -> Result<(), WsError> {
        let Ok(mut payload) = serde_json::from_str::<Value>(text) else {
            return Ok(());
        };
        if payload["method"] == "irn_subscription" {
            let data = &payload["params"]["data"];
            if let (Some(topic), Some(message)) = (data["topic"].as_str(), data["message"].as_str())
            {
                let (topic, message) = (topic.to_owned(), message.to_owned());
                self.emit(RelayEvent::Message { topic, message });
            }
            let ack = json!({"id": payload["id"], "jsonrpc": "2.0", "result": true});
            return socket.send(Message::text(ack.to_string())).await;
        }
        let Some(call) = payload["id"]
            .as_u64()
            .and_then(|id| self.pending.remove(&id))
        else {
            return Ok(());
        };
        let answer = match payload.get("error") {
            Some(error) => Err(anyhow!(
                "relay: {}",
                error["message"].as_str().unwrap_or("unknown error")
            )),
            None => Ok(payload["result"].take()),
        };
        if let (Ok(_), "irn_subscribe", Some(topic)) =
            (&answer, call.method, call.params["topic"].as_str())
        {
            self.topics.push(topic.to_owned());
        }
        let _ = call.reply.send(answer);
        Ok(())
    }
}

async fn send(socket: &mut Socket, id: u64, method: &str, params: &Value) -> Result<(), WsError> {
    let request = json!({"id": id, "jsonrpc": "2.0", "method": method, "params": params});
    socket.send(Message::text(request.to_string())).await
}

fn close_reason(frame: Option<tokio_tungstenite::tungstenite::protocol::CloseFrame>) -> Closed {
    let Some(frame) = frame else {
        return Closed::Lost("the relay closed the connection".into());
    };
    let code = u16::from(frame.code);
    let reason = format!("the relay closed the connection: {code} {}", frame.reason);
    if code == CLOSE_UNAUTHORIZED {
        Closed::Fatal(reason)
    } else {
        Closed::Lost(reason)
    }
}

/// Millisecond time plus six random digits, like the official SDK.
fn rpc_id() -> u64 {
    let noise = u32::from_le_bytes(random()) % 1_000_000;
    chrono::Utc::now().timestamp_millis() as u64 * 1_000_000 + u64::from(noise)
}
