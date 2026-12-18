//! WalletConnect wallet simulator with a browser, a small window, a console and an MCP interface.

mod cli;
mod crypto;
mod decode;
mod engine;
mod hub;
mod mcp;
mod pairing;
mod policy;
mod relay;
mod wallet;
mod web;
mod window;

use std::{env, net::Ipv4Addr, path::PathBuf, process::exit, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use tokio::net::TcpListener;

use crate::hub::Hub;

const USAGE: &str = "\
masquerader         interface in a browser tab
masquerader app     small separate window, a quarter of the screen
masquerader cli [wc: link or QR picture]
                    console only, no browser and no server
    --wallet ADDR   select a wallet at once, may be repeated
    --mode MODE     ask, reject or fake
masquerader mcp     tools for an AI agent over stdin and stdout

Common options:
    --data DIR      where to keep wallets and logs
    --port PORT     interface port, 8787 by default
    --no-open       do not open a browser tab";

#[derive(PartialEq)]
enum Face {
    Tab,
    App,
    Console,
    Agent,
}

struct Options {
    face: Face,
    port: u16,
    data: PathBuf,
    open_browser: bool,
    console: cli::Start,
}

/// Where programs keep their data on this system.
fn data_folder() -> Result<PathBuf> {
    let home = env::home_dir().context("home directory not found")?;
    let parent = if cfg!(windows) {
        "AppData/Local"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support"
    } else {
        ".local/share"
    };
    Ok(home.join(parent).join("masquerader"))
}

fn parse_options() -> Result<Options> {
    let mut options = Options {
        face: Face::Tab,
        port: 8787,
        data: data_folder()?,
        open_browser: true,
        console: cli::Start::default(),
    };
    let mut args = env::args().skip(1).peekable();
    let face = args.peek().and_then(|arg| match arg.as_str() {
        "app" => Some(Face::App),
        "cli" => Some(Face::Console),
        "mcp" => Some(Face::Agent),
        _ => None,
    });
    if let Some(face) = face {
        options.face = face;
        args.next();
    }
    let console = options.face == Face::Console;
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--data" => options.data = value()?.into(),
            "--port" if !console => options.port = value()?.parse().context("invalid port")?,
            "--no-open" if !console => options.open_browser = false,
            "--wallet" if console => options.console.wallets.push(value()?),
            "--mode" if console => options.console.mode = Some(cli::parse_mode(&value()?)?),
            "-h" | "--help" => {
                println!("{USAGE}");
                exit(0);
            }
            _ if console && !arg.starts_with('-') && options.console.target.is_none() => {
                options.console.target = Some(arg);
            }
            _ => bail!("unknown option {arg}\n{USAGE}"),
        }
    }
    Ok(options)
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = parse_options()?;
    if options.face == Face::Console {
        let hub = Arc::new(Hub::open(options.data)?);
        let result = tokio::select! {
            result = cli::run(hub.clone(), options.console) => result,
            _ = tokio::signal::ctrl_c() => Ok(()),
        };
        close_sessions(&hub).await;
        return result;
    }
    let address = format!("http://127.0.0.1:{}", options.port);
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, options.port)).await {
        Ok(listener) => listener,
        Err(_) if is_running(&address).await => {
            if options.face == Face::Agent {
                return mcp::run(address).await;
            }
            println!("Already running: {address}");
            show(&options, &address).await;
            return Ok(());
        }
        Err(error) => bail!(
            "port {} is not available ({error}), choose another one with --port",
            options.port
        ),
    };
    let hub = Arc::new(Hub::open(options.data.clone())?);
    // The agent talks over stdout, so messages for people go to stderr.
    eprintln!(
        "Interface: {address}\nLogs:      {}",
        options.data.join("sessions").display()
    );
    let server = axum::serve(listener, web::router(hub.clone(), options.port));
    tokio::select! {
        result = server.into_future() => result?,
        () = show(&options, &address), if options.face == Face::App => {}
        () = async { show(&options, &address).await; std::future::pending().await },
            if options.face == Face::Tab => {}
        result = mcp::run(address.clone()), if options.face == Face::Agent => result?,
        _ = tokio::signal::ctrl_c() => {}
    }
    // The server is gone by now, but open sessions still have to say goodbye to their sites.
    close_sessions(&hub).await;
    // A pending read of stdin would keep the runtime alive.
    exit(0)
}

/// Opens the interface. For the small window it returns when the window is closed.
async fn show(options: &Options, address: &str) {
    if options.face == Face::App {
        match window::open_app(address, &options.data.join("window")).await {
            Some(mut window) => drop(window.wait().await),
            None => {
                println!("Chrome or Chromium not found, opening a tab instead. Quit: Ctrl+C");
                window::open_tab(address);
                std::future::pending().await
            }
        }
    } else if options.open_browser {
        window::open_tab(address);
    }
}

/// Checks that the busy port belongs to another copy of this program.
async fn is_running(address: &str) -> bool {
    let request = reqwest::Client::new().get(format!("{address}/api/state"));
    let Ok(response) = request.timeout(Duration::from_secs(3)).send().await else {
        return false;
    };
    response
        .json::<serde_json::Value>()
        .await
        .is_ok_and(|state| state["wallet_names"].is_array())
}

/// Tells the dapps about the disconnect and lets the journals end properly.
async fn close_sessions(hub: &Hub) {
    hub.stop_all();
    for _ in 0..30 {
        if !hub.has_live_sessions() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
