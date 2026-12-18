//! Wallet side of one WalletConnect pairing: approve, answer reads, reject or fake signatures, log all.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};

use crate::{
    crypto::{self, Key},
    hub::{Hub, Settings},
    pairing::{self, Pairing},
    policy::{self, Mode, Responder},
    relay::{Relay, RelayEvent},
    wallet::Wallet,
};

const MINUTE: u32 = 60;
const DAY: u32 = 24 * 60 * MINUTE;
const SESSION_TTL_SECS: i64 = 7 * DAY as i64;
const PROPOSAL_WAIT_SECS: i64 = 300;

/// `(ttl, tag)` of published messages, values of the official SDK.
const PROPOSE_RESPONSE: (u32, u32) = (5 * MINUTE, 1101);
const SETTLE: (u32, u32) = (5 * MINUTE, 1102);
const REQUEST_RESPONSE: (u32, u32) = (15 * MINUTE, 1109);
const DELETE: (u32, u32) = (DAY, 1112);

pub enum Command {
    Stop,
    SetWallets(Vec<Wallet>),
    SetMode(Mode),
    /// Answers held requests by their JSON-RPC ids.
    Answer {
        ids: Vec<Value>,
        fake: bool,
    },
}

struct Start {
    pairing: Pairing,
    wallets: Vec<Wallet>,
    settings: Settings,
}

struct Proposal {
    id: Value,
    params: Value,
    topic: String,
}

struct Engine {
    id: String,
    hub: Arc<Hub>,
    relay: Relay,
    responder: Responder,
    wallet_name: String,
    wallets: Vec<Wallet>,
    keys: HashMap<String, Key>,
    sessions: HashSet<String>,
    /// Proposal that waits until the user picks a suitable wallet.
    waiting: Option<Proposal>,
    seen: HashSet<Key>,
    mode: Mode,
    /// Signing requests that wait for the user.
    held: Vec<Pending>,
}

/// Starts a session in the background and returns its id.
pub fn connect(hub: &Arc<Hub>, link: &str, wallets: Vec<Wallet>, mode: Mode) -> Result<String> {
    let pairing = pairing::parse(link)?;
    let now = chrono::Utc::now().timestamp();
    ensure!(
        pairing.expires_at.is_none_or(|at| at > now),
        "the wc: link has expired, open a new QR code on the site"
    );
    let settings = Settings {
        mode,
        ..hub.settings()
    };
    ensure!(
        !settings.project_id.is_empty(),
        "set the Project ID in the settings first"
    );
    let (commands, receiver) = mpsc::unbounded_channel();
    let id = hub.create_session(commands)?;
    let started = json!({"uri": link.trim(), "selected_wallets": wallets,
                         "wallet_name": settings.wallet_name});
    hub.log(&id, "start", started);
    hub.log(&id, "mode", json!(mode));
    tokio::spawn(run(
        hub.clone(),
        id.clone(),
        Start {
            pairing,
            wallets,
            settings,
        },
        receiver,
    ));
    Ok(id)
}

/// Runs the pairing until it is stopped, deleted by the dapp or expired.
async fn run(
    hub: Arc<Hub>,
    id: String,
    start: Start,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    let (relay, mut events) = Relay::start(&start.settings.project_id);
    let pairing = start.pairing;
    let mut engine = Engine {
        hub: hub.clone(),
        id: id.clone(),
        relay,
        responder: Responder::new(start.settings.rpc),
        wallet_name: start.settings.wallet_name,
        wallets: start.wallets,
        keys: HashMap::from([(pairing.topic.clone(), pairing.key)]),
        sessions: HashSet::new(),
        waiting: None,
        seen: HashSet::new(),
        mode: start.settings.mode,
        held: Vec::new(),
    };
    engine.subscribe_pairing(pairing.topic);

    let now = chrono::Utc::now().timestamp();
    let wait = pairing
        .expires_at
        .map_or(PROPOSAL_WAIT_SECS, |at| (at - now).max(0));
    let deadline = Instant::now() + Duration::from_secs(wait.min(PROPOSAL_WAIT_SECS) as u64);
    let reason = loop {
        let idle = engine.sessions.is_empty();
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::SetWallets(wallets)) => engine.set_wallets(wallets).await,
                Some(Command::SetMode(mode)) => engine.set_mode(mode),
                Some(Command::Answer { ids, fake }) => engine.answer_held(&ids, fake),
                Some(Command::Stop) | None => {
                    engine.disconnect().await;
                    break "stopped by you".to_owned();
                }
            },
            event = events.recv() => match event {
                Some(RelayEvent::Connected) => engine.log("relay", json!({"connected": true})),
                Some(RelayEvent::Disconnected(reason)) => {
                    engine.log("relay", json!({"connected": false, "reason": reason}));
                }
                Some(RelayEvent::Failed(reason)) => break reason,
                Some(RelayEvent::Message { topic, message }) => {
                    if engine.on_message(&topic, &message).await {
                        break "the site closed the session".to_owned();
                    }
                }
                None => break "the relay connection is closed".to_owned(),
            },
            () = sleep_until(deadline), if idle => {
                break "the wc: link expired before the site connected".to_owned();
            }
        }
    };
    hub.log(&id, "end", json!({"reason": reason}));
}

impl Engine {
    fn log(&self, kind: &str, data: Value) {
        self.hub.log(&self.id, kind, data);
    }

    fn subscribe_pairing(&self, topic: String) {
        let (relay, hub, id) = (self.relay.clone(), self.hub.clone(), self.id.clone());
        tokio::spawn(async move {
            match relay.subscribe(&topic).await {
                Ok(()) => hub.log(&id, "paired", json!({"topic": topic})),
                Err(error) => hub.log(&id, "pair_err", json!(error.to_string())),
            }
        });
    }

    async fn set_wallets(&mut self, wallets: Vec<Wallet>) {
        // A live session keeps the accounts it was approved with.
        if let Some(proposal) = self.waiting.take() {
            self.wallets = wallets;
            self.approve(proposal).await;
        }
    }

    async fn disconnect(&self) {
        let params = json!({"code": 6000, "message": "User disconnected."});
        for topic in &self.sessions {
            let request = rpc_request("wc_sessionDelete", params.clone());
            if let Err(error) = self.send(topic, &request, DELETE).await {
                self.log("send_err", json!(error.to_string()));
            }
        }
    }

    async fn send(&self, topic: &str, payload: &Value, options: (u32, u32)) -> Result<()> {
        publish(&self.relay, topic, &self.keys[topic], payload, options).await
    }

    /// Acknowledges a protocol request with `result: true`.
    async fn acknowledge(&self, topic: &str, id: &Value, options: (u32, u32)) {
        if let Err(error) = self
            .send(topic, &rpc_result(id, json!(true)), options)
            .await
        {
            self.log("send_err", json!(error.to_string()));
        }
    }

    /// Returns true when the dapp has closed the last session.
    async fn on_message(&mut self, topic: &str, envelope: &str) -> bool {
        let Some(key) = self.keys.get(topic) else {
            return false;
        };
        // The relay may deliver a message again after a reconnect.
        if !self.seen.insert(crypto::sha256(envelope.as_bytes())) {
            return false;
        }
        let opened = crypto::open(key, envelope);
        let payload = match opened.and_then(|text| Ok(serde_json::from_str::<Value>(&text)?)) {
            Ok(payload) => payload,
            Err(error) => {
                let error = error.to_string();
                self.log(
                    "bad_message",
                    json!({"topic": topic, "error": error, "raw": envelope}),
                );
                return false;
            }
        };
        let (id, params) = (&payload["id"], &payload["params"]);
        match payload["method"].as_str() {
            Some("wc_sessionPropose") => {
                self.log("proposal", params.clone());
                let (id, params, topic) = (id.clone(), params.clone(), topic.to_owned());
                self.approve(Proposal { id, params, topic }).await;
            }
            Some("wc_sessionRequest") => self.on_request(topic, id, params),
            Some("wc_sessionDelete") => {
                self.log("session_delete", json!({"topic": topic, "params": params}));
                self.acknowledge(topic, id, (DAY, 1113)).await;
                self.sessions.remove(topic);
                return self.sessions.is_empty();
            }
            Some(method) => {
                self.log("wc_message", json!({"topic": topic, "payload": payload}));
                let options = match method {
                    "wc_sessionPing" => (DAY, 1115),
                    "wc_sessionExtend" => (DAY, 1107),
                    "wc_sessionUpdate" => (DAY, 1105),
                    "wc_sessionEvent" => (5 * MINUTE, 1111),
                    "wc_pairingPing" => (30, 1003),
                    "wc_pairingDelete" => (DAY, 1001),
                    // wc_sessionAuthenticate needs a signature; the dapp falls back to the proposal.
                    _ => return false,
                };
                self.acknowledge(topic, id, options).await;
            }
            None if self.sessions.contains(topic) && payload["result"] == true => {
                self.log("settled", json!({"topic": topic}));
            }
            None => self.log("wc_message", json!({"topic": topic, "payload": payload})),
        }
        false
    }

    async fn approve(&mut self, proposal: Proposal) {
        let namespaces = match build_namespaces(&proposal.params, &self.wallets) {
            Ok(namespaces) => namespaces,
            Err(missing) => {
                let message = format!("the site needs a wallet for: {}", missing.join(", "));
                self.log(
                    "needs_wallet",
                    json!({"message": message, "namespaces": missing}),
                );
                self.waiting = Some(proposal);
                return;
            }
        };
        match self.settle(&proposal, &namespaces).await {
            Ok(topic) => {
                let used = used_wallets(&namespaces);
                self.log(
                    "approved",
                    json!({"topic": topic, "wallets": used, "namespaces": namespaces}),
                );
            }
            Err(error) => self.log("approve_err", json!(error.to_string())),
        }
    }

    async fn settle(&mut self, proposal: &Proposal, namespaces: &Value) -> Result<String> {
        let peer = proposal.params["proposer"]["publicKey"]
            .as_str()
            .unwrap_or_default();
        let session = crypto::agree(crypto::random(), peer)?;
        let topic = session.topic;
        // Subscribe first, otherwise the acknowledgement could be missed.
        self.relay.subscribe(&topic).await?;
        self.keys.insert(topic.clone(), session.sym_key);
        self.sessions.insert(topic.clone());

        let relay = json!({"protocol": "irn"});
        let accepted = json!({"relay": relay, "responderPublicKey": session.public_key});
        let settle = rpc_request(
            "wc_sessionSettle",
            json!({
                "relay": relay,
                "namespaces": namespaces,
                "controller": {
                    "publicKey": session.public_key,
                    "metadata": wallet_metadata(&self.wallet_name),
                },
                "expiry": chrono::Utc::now().timestamp() + SESSION_TTL_SECS,
            }),
        );
        let accepted = rpc_result(&proposal.id, accepted);
        let sent = async {
            self.send(&proposal.topic, &accepted, PROPOSE_RESPONSE)
                .await?;
            self.send(&topic, &settle, SETTLE).await
        };
        if let Err(error) = sent.await {
            self.sessions.remove(&topic);
            return Err(error);
        }
        Ok(topic)
    }

    /// Reads are answered at once; requests that need a key follow the current mode.
    fn on_request(&mut self, topic: &str, id: &Value, params: &Value) {
        self.log(
            "request",
            json!({"id": id, "topic": topic, "params": params}),
        );
        let request = Pending {
            id: id.clone(),
            topic: topic.to_owned(),
            params: params.clone(),
        };
        if policy::is_read(request.method()) {
            self.answer_read(request);
        } else {
            match self.mode {
                Mode::Ask => self.held.push(request),
                Mode::Reject => self.answer_signing(request, false),
                Mode::Fake => self.answer_signing(request, true),
            }
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.log("mode", json!(mode));
        if mode != Mode::Ask {
            for request in std::mem::take(&mut self.held) {
                self.answer_signing(request, mode == Mode::Fake);
            }
        }
    }

    fn answer_held(&mut self, ids: &[Value], fake: bool) {
        let (chosen, held) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|request| ids.contains(&request.id));
        self.held = held;
        let chosen: Vec<Pending> = chosen;
        for request in chosen {
            self.answer_signing(request, fake);
        }
    }

    /// Rejects the request or answers with zeros; methods of unknown format are always rejected.
    fn answer_signing(&self, request: Pending, fake: bool) {
        let zeros = || policy::fake_signature(request.method(), request.arguments());
        let answer = fake.then(zeros).flatten().ok_or_else(policy::rejection);
        let reply = self.reply(&request);
        tokio::spawn(async move { reply.send(answer, fake).await });
    }

    /// Answers in the background, so a slow node cannot delay the log.
    fn answer_read(&self, request: Pending) {
        let (responder, wallets) = (self.responder.clone(), self.wallets.clone());
        let reply = self.reply(&request);
        tokio::spawn(async move {
            let chain = request.params["chainId"].as_str().unwrap_or_default();
            let (method, arguments) = (request.method(), request.arguments());
            let answer = responder.answer(chain, method, arguments, &wallets).await;
            reply.send(answer, false).await;
        });
    }

    fn reply(&self, request: &Pending) -> Reply {
        Reply {
            relay: self.relay.clone(),
            hub: self.hub.clone(),
            session: self.id.clone(),
            key: self.keys[&request.topic],
            topic: request.topic.clone(),
            id: request.id.clone(),
            method: request.method().to_owned(),
        }
    }
}

/// A dapp request that has no answer yet.
struct Pending {
    id: Value,
    topic: String,
    params: Value,
}

impl Pending {
    fn method(&self) -> &str {
        self.params["request"]["method"]
            .as_str()
            .unwrap_or_default()
    }

    fn arguments(&self) -> &Value {
        &self.params["request"]["params"]
    }
}

/// Everything needed to answer one request from a background task.
struct Reply {
    relay: Relay,
    hub: Arc<Hub>,
    session: String,
    topic: String,
    key: Key,
    id: Value,
    method: String,
}

impl Reply {
    async fn send(self, answer: Result<Value, Value>, fake: bool) {
        let fake = fake && answer.is_ok();
        let payload = match answer {
            Ok(result) => rpc_result(&self.id, result),
            Err(error) => json!({"id": self.id, "jsonrpc": "2.0", "error": error}),
        };
        let sent = publish(
            &self.relay,
            &self.topic,
            &self.key,
            &payload,
            REQUEST_RESPONSE,
        )
        .await;
        let (kind, data) = match sent {
            Ok(()) => (
                "responded",
                json!({"method": self.method, "fake": fake, "response": payload}),
            ),
            Err(error) => (
                "respond_err",
                json!({"id": self.id, "error": error.to_string()}),
            ),
        };
        self.hub.log(&self.session, kind, data);
    }
}

async fn publish(
    relay: &Relay,
    topic: &str,
    key: &Key,
    payload: &Value,
    (ttl, tag): (u32, u32),
) -> Result<()> {
    let envelope = crypto::seal(key, crypto::random(), &payload.to_string());
    relay.publish(topic, envelope, ttl, tag).await
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({"id": id, "jsonrpc": "2.0", "result": result})
}

fn rpc_request(method: &str, params: Value) -> Value {
    // JavaScript peers need an id below 2^53: milliseconds plus three random digits.
    let noise = u64::from(u16::from_le_bytes(crypto::random()) % 1000);
    let id = chrono::Utc::now().timestamp_millis() as u64 * 1000 + noise;
    json!({"id": id, "jsonrpc": "2.0", "method": method, "params": params})
}

pub const WALLET_NAMES: &[&str] = &["MetaMask", "Trust Wallet", "TokenPocket"];

fn wallet_metadata(name: &str) -> Value {
    let (name, description, url) = match name {
        "Trust Wallet" => (
            "Trust Wallet",
            "Trust Wallet is a secure wallet",
            "https://trustwallet.com",
        ),
        "TokenPocket" => (
            "TokenPocket",
            "Multi-chain wallet",
            "https://tokenpocket.pro",
        ),
        _ => ("MetaMask Wallet", "MetaMask Mobile", "https://metamask.io"),
    };
    json!({"name": name, "description": description, "url": url, "icons": []})
}

#[derive(Default)]
struct Wanted {
    chains: BTreeSet<String>,
    methods: BTreeSet<String>,
    events: BTreeSet<String>,
}

impl Wanted {
    fn add(&mut self, key: &str, namespace: &Value) {
        let list = |name: &str| {
            let items = namespace[name].as_array().into_iter().flatten();
            items
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        self.chains.extend(list("chains"));
        if key.contains(':') {
            self.chains.insert(key.to_owned());
        }
        self.methods.extend(list("methods"));
        self.events.extend(list("events"));
    }
}

/// Grants everything the dapp asks for on the chains covered by `wallets`.
/// Fails with the missing namespaces when a required one, or all of them, have no wallet.
fn build_namespaces(params: &Value, wallets: &[Wallet]) -> Result<Value, Vec<String>> {
    let mut wanted: BTreeMap<String, Wanted> = BTreeMap::new();
    let mut required = BTreeSet::new();
    for field in ["requiredNamespaces", "optionalNamespaces"] {
        for (key, namespace) in params[field].as_object().into_iter().flatten() {
            let family = key.split(':').next().unwrap_or(key).to_owned();
            if field == "requiredNamespaces" {
                required.insert(family.clone());
            }
            wanted.entry(family).or_default().add(key, namespace);
        }
    }
    let covered = |family: &str| {
        wallets
            .iter()
            .any(|wallet| wallet.family.namespace() == family)
    };
    let missing: Vec<_> = required
        .into_iter()
        .filter(|family| !covered(family))
        .collect();
    if !missing.is_empty() {
        return Err(missing);
    }
    let mut granted = Map::new();
    for (family, wanted) in &wanted {
        let accounts: Vec<_> = wanted
            .chains
            .iter()
            .flat_map(|chain| {
                let owned = wallets
                    .iter()
                    .filter(|wallet| wallet.family.namespace() == family);
                owned.map(move |wallet| format!("{chain}:{}", wallet.address))
            })
            .collect();
        if !accounts.is_empty() {
            let namespace = json!({
                "chains": wanted.chains, "methods": wanted.methods,
                "events": wanted.events, "accounts": accounts,
            });
            granted.insert(family.clone(), namespace);
        }
    }
    if granted.is_empty() {
        Err(wanted.into_keys().collect())
    } else {
        Ok(granted.into())
    }
}

/// Addresses that the dapp has actually seen.
fn used_wallets(namespaces: &Value) -> BTreeSet<&str> {
    let namespaces = namespaces.as_object().into_iter().flatten();
    let accounts =
        namespaces.flat_map(|(_, value)| value["accounts"].as_array().into_iter().flatten());
    accounts
        .filter_map(|account| account.as_str()?.rsplit(':').next())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wallet::Family;

    fn wallet(family: Family, address: &str) -> Wallet {
        Wallet {
            address: address.into(),
            family,
            label: String::new(),
        }
    }

    #[test]
    fn merges_required_and_optional() {
        let params = json!({
            "requiredNamespaces": {"eip155:1": {"methods": ["personal_sign"], "events": []}},
            "optionalNamespaces": {
                "eip155": {"chains": ["eip155:1", "eip155:56"], "methods": ["eth_sendTransaction"], "events": ["chainChanged"]},
                "solana": {"chains": ["solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp"], "methods": ["x"], "events": []},
            },
        });
        let wallets = [wallet(Family::Evm, "0xA"), wallet(Family::Tron, "T")];
        let granted = build_namespaces(&params, &wallets).unwrap();
        assert_eq!(
            granted["eip155"]["accounts"],
            json!(["eip155:1:0xA", "eip155:56:0xA"])
        );
        assert_eq!(
            granted["eip155"]["methods"],
            json!(["eth_sendTransaction", "personal_sign"])
        );
        assert!(granted.get("solana").is_none());
        assert_eq!(used_wallets(&granted), BTreeSet::from(["0xA"]));
    }

    #[test]
    fn reports_missing_wallets() {
        let chains = json!({"tron": {"chains": ["tron:0x2b6653dc"], "methods": [], "events": []}});
        let evm = [wallet(Family::Evm, "0xA")];
        for field in ["requiredNamespaces", "optionalNamespaces"] {
            let params = json!({field: chains});
            assert_eq!(build_namespaces(&params, &evm).unwrap_err(), ["tron"]);
            assert!(build_namespaces(&params, &[wallet(Family::Tron, "T")]).is_ok());
        }
    }
}
