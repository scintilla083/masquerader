//! Local web interface and its JSON API.

use std::{convert::Infallible, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        Html, IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::{delete, get, post, put},
};
use futures_util::{Stream, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    decode::format_units,
    engine::{self, Command, WALLET_NAMES},
    hub::{Hub, Settings},
    pairing,
    policy::{Mode, Responder},
    wallet::{self, Family, Wallet},
};

const MAX_UPLOAD: usize = 20 * 1024 * 1024;

type Shared = State<Arc<Hub>>;
type ApiResult = Result<Json<Value>, ApiError>;

/// Error text that the interface shows as is.
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    }
}

fn bad_request(error: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, format!("{error:#}"))
}

fn not_found() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "not found, or the session is already over".into(),
    )
}

pub fn router(hub: Arc<Hub>, port: u16) -> Router {
    Router::new()
        .route("/", get(|| page("")))
        .route("/mini", get(|| page("mini")))
        .route("/api/state", get(state))
        .route("/api/settings", put(save_settings))
        .route("/api/wallets", post(add_wallets))
        .route("/api/wallets/{address}", delete(remove_wallet))
        .route("/api/wallets/{address}/balance", get(balance))
        .route("/api/qr", post(read_qr))
        .route("/api/sessions", post(connect))
        .route("/api/sessions/{id}", get(session_events))
        .route("/api/sessions/{id}/wallets", post(set_session_wallets))
        .route("/api/sessions/{id}/mode", post(set_mode))
        .route("/api/sessions/{id}/answer", post(answer))
        .route("/api/sessions/{id}/stop", post(stop))
        .route("/api/sessions/{id}/log", get(download))
        .route("/api/events", get(live))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
        .layer(middleware::from_fn_with_state(port, only_local))
        .with_state(hub)
}

/// Hostile sites open in the same browser must not reach this API,
/// neither directly (Origin) nor through DNS rebinding (Host).
async fn only_local(State(port): State<u16>, request: Request, next: Next) -> Response {
    if is_local(request.headers(), port) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

fn is_local(headers: &HeaderMap, port: u16) -> bool {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let host_ok = header(header::HOST).is_some_and(|host| hosts.iter().any(|known| known == host));
    let origin_ok = header(header::ORIGIN).is_none_or(|origin| {
        origin
            .strip_prefix("http://")
            .is_some_and(|host| hosts.iter().any(|known| known == host))
    });
    host_ok && origin_ok
}

/// The same page serves the browser tab and the small window, which only differ in layout.
async fn page(layout: &str) -> impl IntoResponse {
    let html =
        include_str!("../ui/index.html").replace("<body>", &format!("<body class=\"{layout}\">"));
    let policy = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
                  connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; \
                  frame-ancestors 'none'";
    ([(header::CONTENT_SECURITY_POLICY, policy)], Html(html))
}

async fn state(State(hub): Shared) -> Json<Value> {
    Json(json!({
        "settings": hub.settings(),
        "wallet_names": WALLET_NAMES,
        "wallets": hub.wallets(),
        "sessions": hub.summaries(),
    }))
}

async fn save_settings(State(hub): Shared, Json(mut settings): Json<Settings>) -> ApiResult {
    settings.project_id = settings.project_id.trim().to_owned();
    hub.set_settings(settings).map_err(bad_request)?;
    Ok(Json(json!({})))
}

async fn add_wallets(State(hub): Shared, text: String) -> ApiResult {
    let parsed = wallet::parse_list(&text);
    if parsed.wallets.is_empty() {
        return Err(bad_request("no EVM, TRON or Solana addresses found"));
    }
    let added: Vec<_> = parsed
        .wallets
        .iter()
        .map(|wallet| wallet.address.clone())
        .collect();
    hub.add_wallets(parsed.wallets)?;
    Ok(Json(
        json!({"added": added, "skipped": parsed.skipped, "wallets": hub.wallets()}),
    ))
}

async fn remove_wallet(State(hub): Shared, Path(address): Path<String>) -> ApiResult {
    hub.remove_wallet(&address)?;
    Ok(Json(json!({})))
}

async fn balance(State(hub): Shared, Path(address): Path<String>) -> ApiResult {
    let wallet = pick_wallets(&hub, &[address])?.remove(0);
    let (native, usdt) = Responder::new(hub.settings().rpc).balances(&wallet).await?;
    let (symbol, decimals) = if wallet.family == Family::Tron {
        ("TRX", 6)
    } else {
        ("ETH", 18)
    };
    Ok(Json(json!({
        "native": format_units(&native, decimals), "symbol": symbol, "usdt": format_units(&usdt, 6),
    })))
}

async fn read_qr(picture: Bytes) -> ApiResult {
    let found = tokio::task::spawn_blocking(move || pairing::from_image(&picture)).await;
    let link = found
        .map_err(|_| bad_request("the picture cannot be read"))?
        .map_err(bad_request)?;
    Ok(Json(json!({"uri": link})))
}

fn pick_wallets(hub: &Hub, addresses: &[String]) -> Result<Vec<Wallet>, ApiError> {
    let known = hub.wallets();
    let find = |address: &String| {
        known
            .iter()
            .find(|wallet| wallet.address == *address)
            .cloned()
    };
    addresses
        .iter()
        .map(|address| find(address).ok_or_else(not_found))
        .collect()
}

#[derive(Deserialize)]
struct Connect {
    uri: String,
    wallets: Vec<String>,
    /// The saved setting by default.
    mode: Option<Mode>,
}

async fn connect(State(hub): Shared, Json(request): Json<Connect>) -> ApiResult {
    let wallets = pick_wallets(&hub, &request.wallets)?;
    let mode = request.mode.unwrap_or(hub.settings().mode);
    let id = engine::connect(&hub, &request.uri, wallets, mode).map_err(bad_request)?;
    Ok(Json(json!({"id": id})))
}

async fn session_events(State(hub): Shared, Path(id): Path<String>) -> ApiResult {
    hub.events(&id)
        .map(|events| Json(json!(events)))
        .ok_or_else(not_found)
}

fn command(hub: &Hub, id: &str, command: Command) -> ApiResult {
    if hub.command(id, command) {
        Ok(Json(json!({})))
    } else {
        Err(not_found())
    }
}

async fn set_mode(State(hub): Shared, Path(id): Path<String>, Json(mode): Json<Mode>) -> ApiResult {
    command(&hub, &id, Command::SetMode(mode))
}

#[derive(Deserialize)]
struct Answer {
    /// JSON-RPC ids of held requests.
    ids: Vec<Value>,
    fake: bool,
}

async fn answer(State(hub): Shared, Path(id): Path<String>, Json(body): Json<Answer>) -> ApiResult {
    command(
        &hub,
        &id,
        Command::Answer {
            ids: body.ids,
            fake: body.fake,
        },
    )
}

async fn set_session_wallets(
    State(hub): Shared,
    Path(id): Path<String>,
    Json(addresses): Json<Vec<String>>,
) -> ApiResult {
    let wallets = pick_wallets(&hub, &addresses)?;
    command(&hub, &id, Command::SetWallets(wallets))
}

async fn stop(State(hub): Shared, Path(id): Path<String>) -> ApiResult {
    command(&hub, &id, Command::Stop)
}

async fn download(State(hub): Shared, Path(id): Path<String>) -> Result<Response, ApiError> {
    // Only known identifiers become a path.
    hub.events(&id).ok_or_else(not_found)?;
    let journal = std::fs::read(hub.journal_path(&id)).map_err(anyhow::Error::from)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        "application/x-ndjson".parse().expect("static value"),
    );
    let disposition = format!("attachment; filename=\"wc-{id}.jsonl\"");
    headers.insert(
        header::CONTENT_DISPOSITION,
        disposition.parse().map_err(bad_request)?,
    );
    Ok((headers, journal).into_response())
}

async fn live(State(hub): Shared) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let updates = stream::unfold(hub.subscribe(), |mut updates| async move {
        let event = match updates.recv().await {
            Ok(update) => SseEvent::default().data(update),
            // The tab was too slow; it has to load everything again.
            Err(RecvError::Lagged(_)) => SseEvent::default().event("resync").data(""),
            Err(RecvError::Closed) => return None,
        };
        Some((Ok(event), updates))
    });
    Sse::new(updates).keep_alive(KeepAlive::default())
}
