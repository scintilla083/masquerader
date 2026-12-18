//! Console interface: no server and no browser, everything is typed and printed in the terminal.

use std::{collections::HashMap, io::IsTerminal, path::Path, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::sync::{broadcast::error::RecvError, mpsc};

use crate::{
    engine::{self, Command},
    hub::{Hub, Settings},
    pairing,
    policy::Mode,
    wallet::{self, Wallet},
};

const HELP: &str = "\
Paste and press Enter:
  wc:…              connect to a site
  picture path      connect from a QR code screenshot
  address           add an EVM, TRON or Solana wallet and select it
Commands:
  w                 list wallets           w 2     select or unselect wallet 2
  f [number]        send a fake signature (zeros)
  r [number]        reject the request
  m ask|reject|fake ask me, always reject, always send zeros
  j [number]        raw JSON of the request
  s                 disconnect from the site
  id <Project ID>   save the Project ID
  h                 this help              q       quit
Without a number, f and r take the first waiting request and j takes the last one.";

#[derive(Default)]
pub struct Start {
    /// `wc:` link or a QR picture to connect to at once.
    pub target: Option<String>,
    pub wallets: Vec<String>,
    pub mode: Option<Mode>,
}

/// Equal requests are one numbered entry: drainers repeat them every second.
struct Request {
    key: String,
    title: String,
    json: String,
    count: usize,
    waiting: Vec<Value>,
}

struct Console {
    hub: Arc<Hub>,
    selected: Vec<Wallet>,
    mode: Mode,
    session: Option<String>,
    needs_wallet: bool,
    requests: Vec<Request>,
    /// JSON-RPC id -> index in `requests`.
    numbers: HashMap<String, usize>,
    color: bool,
}

pub async fn run(hub: Arc<Hub>, start: Start) -> Result<()> {
    let mut updates = hub.subscribe();
    let mut lines = read_lines();
    let mut console = Console {
        mode: start.mode.unwrap_or(hub.settings().mode),
        hub: hub.clone(),
        selected: Vec::new(),
        session: None,
        needs_wallet: false,
        requests: Vec::new(),
        numbers: HashMap::new(),
        color: std::io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none()
            && enable_colors(),
    };
    for address in &start.wallets {
        console.add_wallets(address)?;
    }
    println!("Masquerader. Help: h, quit: q");
    if let Some(target) = &start.target {
        console.connect_to(target).await?;
    } else {
        console.show_wallets();
    }
    let mut typing = true;
    while typing || console.session.is_some() {
        tokio::select! {
            line = lines.recv(), if typing => match line.as_deref().map(str::trim) {
                Some("q") => break,
                Some(line) => {
                    if let Err(error) = console.input(line).await {
                        console.warn(&format!("{error:#}"));
                    }
                }
                // Input from a pipe is over: finish the current session and leave.
                None => typing = false,
            },
            update = updates.recv() => match update {
                Ok(update) => console.show(&serde_json::from_str(&update)?),
                Err(RecvError::Lagged(count)) => {
                    console.warn(&format!("{count} events were not shown here, the log has them"));
                }
                Err(RecvError::Closed) => break,
            },
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn enable_colors() -> bool {
    true
}

/// The classic Windows console prints colour codes as text until it is asked to interpret them.
#[cfg(windows)]
fn enable_colors() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetStdHandle(id: u32) -> isize;
        safe fn GetConsoleMode(console: isize, mode: &mut u32) -> i32;
        safe fn SetConsoleMode(console: isize, mode: u32) -> i32;
    }
    const STDOUT: u32 = -11_i32 as u32;
    const VIRTUAL_TERMINAL: u32 = 4;
    let console = GetStdHandle(STDOUT);
    let mut mode = 0;
    GetConsoleMode(console, &mut mode) != 0 && SetConsoleMode(console, mode | VIRTUAL_TERMINAL) != 0
}

/// Reads in a plain thread, because a blocked stdin must not delay the exit.
fn read_lines() -> mpsc::UnboundedReceiver<String> {
    let (sender, receiver) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    receiver
}

impl Console {
    async fn input(&mut self, line: &str) -> Result<()> {
        let (command, argument) = line.split_once(' ').unwrap_or((line, ""));
        let argument = argument.trim();
        match command {
            "" => {}
            "h" | "help" | "?" => println!("{HELP}"),
            "w" if argument.is_empty() => self.show_wallets(),
            "w" => self.toggle_wallet(argument)?,
            "f" | "r" => self.answer(argument, command == "f")?,
            "m" => self.set_mode(parse_mode(argument)?)?,
            "j" => {
                let last = self.requests.len().checked_sub(1);
                let index = if argument.is_empty() {
                    last
                } else {
                    Some(self.number(argument)?)
                };
                println!(
                    "{}",
                    clean(&self.requests[index.context("no requests yet")?].json)
                );
            }
            "s" => self.command(Command::Stop)?,
            "id" => {
                let project_id = argument.to_owned();
                self.hub.set_settings(Settings {
                    project_id,
                    ..self.hub.settings()
                })?;
                println!("Project ID saved");
            }
            _ if pairing::find_link(line).is_some() || is_file(line) => {
                self.connect_to(line).await?;
            }
            _ => self.add_wallets(line)?,
        }
        Ok(())
    }

    async fn connect_to(&mut self, target: &str) -> Result<()> {
        ensure!(
            self.session.is_none(),
            "already connected, disconnect first with s"
        );
        let link = if is_file(target) {
            let picture = std::fs::read(unquote(target)).context("reading the picture")?;
            tokio::task::spawn_blocking(move || pairing::from_image(&picture)).await??
        } else {
            target.to_owned()
        };
        (self.requests, self.numbers) = (Vec::new(), HashMap::new());
        self.needs_wallet = false;
        let id = engine::connect(&self.hub, &link, self.selected.clone(), self.mode)?;
        println!("Log: {}", self.hub.journal_path(&id).display());
        self.session = Some(id);
        Ok(())
    }

    fn command(&self, command: Command) -> Result<()> {
        let sent = self
            .session
            .as_ref()
            .is_some_and(|id| self.hub.command(id, command));
        ensure!(sent, "no active session");
        Ok(())
    }

    fn set_mode(&mut self, mode: Mode) -> Result<()> {
        self.mode = mode;
        match self.session {
            Some(_) => self.command(Command::SetMode(mode)),
            None => {
                println!("{}", mode_text(mode));
                Ok(())
            }
        }
    }

    fn number(&self, text: &str) -> Result<usize> {
        let number: usize = text.parse().context("expected a request number")?;
        ensure!(
            (1..=self.requests.len()).contains(&number),
            "there is no request #{number}"
        );
        Ok(number - 1)
    }

    fn answer(&mut self, argument: &str, fake: bool) -> Result<()> {
        let index = if argument.is_empty() {
            let waiting = self
                .requests
                .iter()
                .position(|request| !request.waiting.is_empty());
            waiting.context("no requests are waiting for an answer")?
        } else {
            self.number(argument)?
        };
        let ids = std::mem::take(&mut self.requests[index].waiting);
        ensure!(
            !ids.is_empty(),
            "request #{} has already been answered",
            index + 1
        );
        self.command(Command::Answer { ids, fake })
    }

    // ---- wallets ----

    fn add_wallets(&mut self, text: &str) -> Result<()> {
        let found = wallet::parse_list(text).wallets;
        ensure!(!found.is_empty(), "unknown command or address, help: h");
        self.hub.add_wallets(found.clone())?;
        found.into_iter().for_each(|wallet| self.select(wallet));
        self.selection_changed()
    }

    fn toggle_wallet(&mut self, number: &str) -> Result<()> {
        let index = number
            .parse::<usize>()
            .ok()
            .and_then(|number| number.checked_sub(1));
        let wallet = index.and_then(|index| self.hub.wallets().get(index).cloned());
        let wallet = wallet.context("there is no wallet with this number")?;
        if self.selected.contains(&wallet) {
            self.selected.retain(|selected| *selected != wallet);
        } else {
            self.select(wallet);
        }
        self.selection_changed()
    }

    /// One wallet per network family, so a site never sees more addresses than intended.
    fn select(&mut self, wallet: Wallet) {
        self.selected
            .retain(|selected| selected.family != wallet.family);
        self.selected.push(wallet);
    }

    fn selection_changed(&mut self) -> Result<()> {
        self.show_wallets();
        if self.needs_wallet && !self.selected.is_empty() {
            self.needs_wallet = false;
            self.command(Command::SetWallets(self.selected.clone()))?;
        }
        Ok(())
    }

    fn show_wallets(&self) {
        let wallets = self.hub.wallets();
        if wallets.is_empty() {
            println!("No wallets yet: paste a public address");
        }
        for (index, wallet) in wallets.iter().enumerate() {
            let chosen = self
                .selected
                .iter()
                .any(|selected| selected.address == wallet.address);
            let mark = if chosen { '*' } else { ' ' };
            let (number, family) = (index + 1, wallet.family.namespace());
            println!(
                "{mark} {number:>2}  {family:<7} {}  {}",
                wallet.address,
                clean(&wallet.label)
            );
        }
    }

    // ---- output ----

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn warn(&self, text: &str) {
        println!("{}", self.paint("31", &clean(text)));
    }

    fn show(&mut self, update: &Value) {
        if update["session"]["id"].as_str() != self.session.as_deref() {
            return;
        }
        let event = &update["event"];
        let data = &event["data"];
        let text = |value: &Value| clean(value.as_str().unwrap_or_default());
        match event["type"].as_str().unwrap_or_default() {
            "paired" if update["session"]["status"] == "waiting_proposal" => {
                println!("Link accepted, waiting for the site");
            }
            "proposal" => {
                let dapp = &data["proposer"]["metadata"];
                println!(
                    "Site: {} {}",
                    self.paint("1", &text(&dapp["name"])),
                    text(&dapp["url"])
                );
            }
            "needs_wallet" => {
                self.needs_wallet = true;
                self.warn(data["message"].as_str().unwrap_or_default());
                println!("Select a wallet (w number) or paste an address");
            }
            "approved" => {
                let wallets: Vec<_> = data["wallets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect();
                println!("Wallet shown to the site: {}", wallets.join(", "));
            }
            "settled" => println!("{}", self.paint("32", "Connected")),
            "mode" => println!(
                "{}",
                mode_text(serde_json::from_value(data.clone()).unwrap_or_default())
            ),
            "request" => self.show_request(event),
            "responded" => self.show_answer(data),
            "session_delete" => println!("The site closed the session"),
            "end" => {
                println!(
                    "{}",
                    self.paint("1", &format!("Ended: {}", text(&data["reason"])))
                );
                (self.session, self.needs_wallet) = (None, false);
            }
            "relay" if data["connected"] == false => {
                self.warn(&format!("Relay connection lost: {}", text(&data["reason"])));
            }
            "pair_err" | "approve_err" | "send_err" | "respond_err" | "bad_message" => {
                self.warn(&format!("Error: {data}"));
            }
            _ => {}
        }
    }

    fn show_request(&mut self, event: &Value) {
        let (data, decoded) = (&event["data"], &event["decoded"]);
        let request = &data["params"]["request"];
        let chain = clean(data["params"]["chainId"].as_str().unwrap_or_default());
        let method = clean(request["method"].as_str().unwrap_or_default());
        if decoded["risk"] == "read" {
            return println!("{}", self.paint("2", &format!("  reads {method} {chain}")));
        }
        let key = json!([chain, request]).to_string();
        let known = self.requests.iter().position(|request| request.key == key);
        let index = known.unwrap_or_else(|| {
            let title = clean(decoded["title"].as_str().unwrap_or_default());
            let json = json!({"chainId": chain, "method": method, "params": request["params"]});
            let json = serde_json::to_string_pretty(&json).expect("JSON values always serialize");
            self.requests.push(Request {
                key,
                title,
                json,
                count: 0,
                waiting: Vec::new(),
            });
            self.requests.len() - 1
        });
        self.numbers.insert(data["id"].to_string(), index);
        let entry = &mut self.requests[index];
        entry.count += 1;
        let first_waiting = entry.waiting.is_empty();
        if self.mode == Mode::Ask {
            entry.waiting.push(data["id"].clone());
        }
        let (number, count) = (index + 1, entry.count);
        if count > 1 {
            // Repeats come every second, so only notable ones are printed.
            if count % 10 == 0 || (self.mode == Mode::Ask && first_waiting) {
                println!("#{number} repeated, {count} in total");
            }
        } else {
            let code = if decoded["risk"] == "danger" {
                "1;31"
            } else {
                "1;33"
            };
            let title = format!("#{number} {}", self.requests[index].title);
            println!("\n{}  {method} {chain}", self.paint(code, &title));
            self.show_fields(decoded);
        }
        if self.mode == Mode::Ask && first_waiting {
            println!("  waiting: f {number} fake signature, r {number} reject, j {number} JSON");
        }
    }

    fn show_fields(&self, decoded: &Value) {
        let fields = decoded["fields"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let name = |field: &Value| clean(field["name"].as_str().unwrap_or_default());
        let width = fields
            .iter()
            .map(|field| name(field).chars().count())
            .max()
            .unwrap_or(0);
        for field in fields {
            let value = clean(field["value"].as_str().unwrap_or_default());
            // Continuation lines are indented, so a message cannot imitate our own output.
            let value = value.replace('\n', &format!("\n  {:width$}  ", ""));
            let note = field["note"].as_str().map_or_else(String::new, |note| {
                let code = if field["alarm"] == true { "31" } else { "2" };
                format!("  {}", self.paint(code, &format!("({note})")))
            });
            println!("  {:width$}  {value}{note}", name(field));
        }
    }

    fn show_answer(&mut self, data: &Value) {
        let id = data["response"]["id"].to_string();
        let Some(index) = self.numbers.get(&id).copied() else {
            return;
        };
        self.requests[index]
            .waiting
            .retain(|waiting| *waiting != id);
        if self.requests[index].count == 1 || self.mode == Mode::Ask {
            let answer = if data["fake"] == true {
                "fake signature sent"
            } else {
                "rejected"
            };
            println!("#{} {answer}", index + 1);
        }
    }
}

/// Text of a hostile site must not control the terminal or reverse the reading direction.
fn clean(text: &str) -> String {
    let hidden = |c: char| {
        (c.is_control() && c != '\n')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.chars()
        .map(|c| if hidden(c) { '\u{fffd}' } else { c })
        .collect()
}

fn unquote(path: &str) -> &str {
    path.trim().trim_matches(['\'', '"'])
}

fn is_file(path: &str) -> bool {
    Path::new(unquote(path)).is_file()
}

pub fn parse_mode(text: &str) -> Result<Mode> {
    Ok(match text {
        "ask" => Mode::Ask,
        "reject" => Mode::Reject,
        "fake" => Mode::Fake,
        _ => bail!("the mode is ask, reject or fake"),
    })
}

fn mode_text(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => "Mode: ask me about every signature request",
        Mode::Reject => "Mode: reject everything",
        Mode::Fake => "Mode: answer everything with a fake signature (zeros)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_text_cannot_control_terminal() {
        assert_eq!(
            clean("a\x1b[2J\r\u{9b}\u{202e}b\nc"),
            "a\u{fffd}[2J\u{fffd}\u{fffd}\u{fffd}b\nc"
        );
    }
}
