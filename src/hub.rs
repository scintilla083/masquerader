//! Shared state: settings, wallet list, session journals. Journals are append-only JSONL files.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::{
    decode,
    engine::Command,
    policy::{self, Mode},
    wallet::Wallet,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub project_id: String,
    /// Name of the wallet shown to the dapp, see `engine::wallet_metadata`.
    pub wallet_name: String,
    /// Initial answer mode of new sessions.
    pub mode: Mode,
    /// Own RPC nodes by chain id, `tron` for TRON.
    pub rpc: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub t: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Connecting,
    WaitingProposal,
    NeedsWallet,
    Connected,
    Ended,
}

/// State of a session, always derived from its events.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub id: String,
    pub started: String,
    pub status: Status,
    pub reason: String,
    pub dapp_name: String,
    pub dapp_url: String,
    pub wallets: Vec<String>,
    pub reads: usize,
    pub signs: usize,
    pub mode: Mode,
}

impl Summary {
    fn apply(&mut self, event: &Event) {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let data = &event.data;
        match event.kind.as_str() {
            "start" => self.started = event.t.clone(),
            "mode" => self.mode = serde_json::from_value(data.clone()).unwrap_or_default(),
            // The proposal may overtake the confirmation of the subscription.
            "paired" if self.status == Status::Connecting => self.status = Status::WaitingProposal,
            "proposal" => {
                let dapp = &data["proposer"]["metadata"];
                (self.dapp_name, self.dapp_url) = (text(&dapp["name"]), text(&dapp["url"]));
            }
            "needs_wallet" => {
                self.status = Status::NeedsWallet;
                self.reason = text(&data["message"]);
            }
            "approved" => {
                self.wallets = data["wallets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect();
                self.reason.clear();
            }
            "settled" => self.status = Status::Connected,
            "request" if policy::is_read(&text(&data["params"]["request"]["method"])) => {
                self.reads += 1;
            }
            "request" => self.signs += 1,
            "end" => {
                self.status = Status::Ended;
                self.reason = text(&data["reason"]);
            }
            _ => {}
        }
    }
}

struct Session {
    summary: Summary,
    events: Vec<Event>,
    file: Option<File>,
    commands: Option<mpsc::UnboundedSender<Command>>,
}

pub struct Hub {
    dir: PathBuf,
    settings: Mutex<Settings>,
    wallets: Mutex<Vec<Wallet>>,
    sessions: Mutex<BTreeMap<String, Session>>,
    updates: broadcast::Sender<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_json<T: Default + for<'a> Deserialize<'a>>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

/// Replaces the file in one step, so a crash cannot leave half of it.
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, serde_json::to_string_pretty(value)?)?;
    fs::rename(&temporary, path).with_context(|| format!("writing {}", path.display()))
}

impl Hub {
    pub fn open(dir: PathBuf) -> Result<Self> {
        let sessions_dir = dir.join("sessions");
        fs::create_dir_all(&sessions_dir)
            .with_context(|| format!("creating {}", sessions_dir.display()))?;
        let mut sessions = BTreeMap::new();
        for entry in fs::read_dir(&sessions_dir)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
                && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            {
                sessions.insert(id.to_owned(), load_session(id, &path)?);
            }
        }
        Ok(Self {
            settings: Mutex::new(read_json(&dir.join("settings.json"))?),
            wallets: Mutex::new(read_json(&dir.join("wallets.json"))?),
            sessions: Mutex::new(sessions),
            updates: broadcast::channel(1024).0,
            dir,
        })
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        let id = &settings.project_id;
        let valid = id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        ensure!(valid, "a Project ID has 32 hex characters");
        write_json(&self.dir.join("settings.json"), &settings)?;
        *lock(&self.settings) = settings;
        Ok(())
    }

    pub fn wallets(&self) -> Vec<Wallet> {
        lock(&self.wallets).clone()
    }

    /// Adds new wallets; a repeated address only updates its label.
    pub fn add_wallets(&self, added: Vec<Wallet>) -> Result<()> {
        self.edit_wallets(|wallets| {
            for wallet in added {
                match wallets
                    .iter_mut()
                    .find(|known| known.address == wallet.address)
                {
                    Some(known) if !wallet.label.is_empty() => known.label = wallet.label,
                    Some(_) => {}
                    None => wallets.push(wallet),
                }
            }
        })
    }

    pub fn remove_wallet(&self, address: &str) -> Result<()> {
        self.edit_wallets(|wallets| wallets.retain(|wallet| wallet.address != address))
    }

    fn edit_wallets(&self, edit: impl FnOnce(&mut Vec<Wallet>)) -> Result<()> {
        let mut wallets = lock(&self.wallets);
        // The console and the window may run at the same time and share this file.
        let mut edited: Vec<Wallet> = read_json(&self.dir.join("wallets.json"))?;
        edit(&mut edited);
        write_json(&self.dir.join("wallets.json"), &edited)?;
        *wallets = edited;
        Ok(())
    }

    pub fn journal_path(&self, id: &str) -> PathBuf {
        self.dir.join("sessions").join(format!("{id}.jsonl"))
    }

    pub fn create_session(&self, commands: mpsc::UnboundedSender<Command>) -> Result<String> {
        let mut sessions = lock(&self.sessions);
        let mut now = chrono::Local::now();
        // The name is a time in milliseconds; a session started in the same one takes the next.
        let (id, file) = loop {
            let id = now.format("%Y%m%d-%H%M%S-%3f").to_string();
            let path = self.journal_path(&id);
            match OpenOptions::new().create_new(true).append(true).open(&path) {
                Ok(file) => break (id, file),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    now += chrono::Duration::milliseconds(1);
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("creating {}", path.display()));
                }
            }
        };
        let summary = Summary {
            id: id.clone(),
            ..Summary::default()
        };
        let session = Session {
            summary,
            events: Vec::new(),
            file: Some(file),
            commands: Some(commands),
        };
        sessions.insert(id.clone(), session);
        Ok(id)
    }

    /// Writes an event to the journal and shows it in the interface.
    pub fn log(&self, id: &str, kind: &str, data: Value) {
        let t = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let event = Event {
            t,
            kind: kind.to_owned(),
            data,
        };
        let mut sessions = lock(&self.sessions);
        let Some(session) = sessions.get_mut(id) else {
            return;
        };
        if let Some(file) = &mut session.file {
            let line = serde_json::to_string(&event).expect("JSON values always serialize") + "\n";
            if let Err(error) = file.write_all(line.as_bytes()) {
                eprintln!("ERROR: log {id} was not written: {error}");
                session.summary.reason = format!("the log was not written to disk: {error}");
            }
        }
        session.summary.apply(&event);
        if event.kind == "end" {
            (session.file, session.commands) = (None, None);
        }
        let update = json!({
            "session": session.summary, "event": view(&event), "index": session.events.len(),
        });
        session.events.push(event);
        // Sending fails only when no browser tab is open.
        let _ = self.updates.send(update.to_string());
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.updates.subscribe()
    }

    pub fn summaries(&self) -> Vec<Summary> {
        lock(&self.sessions)
            .values()
            .rev()
            .map(|session| session.summary.clone())
            .collect()
    }

    pub fn events(&self, id: &str) -> Option<Vec<Value>> {
        lock(&self.sessions)
            .get(id)
            .map(|session| session.events.iter().map(view).collect())
    }

    /// Returns false when the session does not exist or is already over.
    pub fn command(&self, id: &str, command: Command) -> bool {
        let sessions = lock(&self.sessions);
        let commands = sessions
            .get(id)
            .and_then(|session| session.commands.as_ref());
        commands.is_some_and(|commands| commands.send(command).is_ok())
    }

    pub fn stop_all(&self) {
        for session in lock(&self.sessions).values() {
            if let Some(commands) = &session.commands {
                let _ = commands.send(Command::Stop);
            }
        }
    }

    pub fn has_live_sessions(&self) -> bool {
        lock(&self.sessions)
            .values()
            .any(|session| session.commands.is_some())
    }
}

fn load_session(id: &str, path: &Path) -> Result<Session> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    // The last line may be cut if the program was killed while writing.
    let events: Vec<Event> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let mut summary = Summary {
        id: id.to_owned(),
        ..Summary::default()
    };
    events.iter().for_each(|event| summary.apply(event));
    if summary.status != Status::Ended {
        (summary.status, summary.reason) = (Status::Ended, "the program was closed".into());
    }
    Ok(Session {
        summary,
        events,
        file: None,
        commands: None,
    })
}

/// An event as the interface sees it: requests get a decoded explanation.
fn view(event: &Event) -> Value {
    let mut view = json!(event);
    if event.kind == "request" {
        let params = &event.data["params"];
        let request = &params["request"];
        let chain = params["chainId"].as_str().unwrap_or_default();
        let method = request["method"].as_str().unwrap_or_default();
        view["decoded"] = json!(decode::request(chain, method, &request["params"]));
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_confirmation_keeps_newer_status() {
        let mut summary = Summary::default();
        for (kind, status) in [
            ("needs_wallet", Status::NeedsWallet),
            ("paired", Status::NeedsWallet),
            ("settled", Status::Connected),
            ("paired", Status::Connected),
        ] {
            summary.apply(&Event {
                t: String::new(),
                kind: kind.into(),
                data: Value::Null,
            });
            assert_eq!(summary.status, status);
        }
    }

    #[test]
    fn simultaneous_sessions_get_own_journals() {
        let dir = std::env::temp_dir().join(format!("masquerader-test-{}", std::process::id()));
        let hub = Hub::open(dir.clone()).unwrap();
        for _ in 0..50 {
            hub.create_session(mpsc::unbounded_channel().0).unwrap();
        }
        let reopened = Hub::open(dir.clone()).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            (hub.summaries().len(), reopened.summaries().len()),
            (50, 50)
        );
    }
}
