//! axum HTTP+WS server: `POST /command` (the one validated/atomic command
//! path), `GET /state` + `GET /ws/events` (snapshot + live deltas), and
//! read-only `GET /status`, `GET /books`, `GET /relationships`. All real
//! logic lives in `command.rs`, `snapshot.rs` and `spreadforge_events`.
//!
//! Every request passes `request_guard`: the bridge only ever serves
//! loopback clients (`main.rs` refuses to bind anything else), but a
//! browser on the same machine can still be made to talk to it - by a
//! malicious page opening a WebSocket (browsers don't apply CORS to
//! WebSockets) or via DNS rebinding. So a request whose `Host` isn't a
//! loopback name, or that carries a non-loopback `Origin`, is refused.
//! Extra names can be allowed via `DASHBOARD_ALLOWED_HOSTS` /
//! `DASHBOARD_ALLOWED_ORIGINS` (comma-separated).

use crate::audit::spawn_audit_write;
use crate::command::{validate_and_apply, validate_text, CommandOutcome, DashboardCommand};
use crate::credentials::apply_account_set_credentials;
use crate::snapshot::{
    build_books, build_snapshot, build_system_status, BookTop, StateSnapshot, SystemStatus,
};
use crate::state::BridgeState;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use spreadforge_events::Event;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const MAX_ACTOR_LEN: usize = 128;
/// Cadence of the `SystemStatus` heartbeat on the event stream.
pub const STATUS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);

pub fn build_router(state: Arc<BridgeState>) -> Router {
    Router::new()
        .route("/command", post(command_handler))
        .route("/state", get(state_handler))
        .route("/status", get(status_handler))
        .route("/books", get(books_handler))
        .route("/relationships", get(relationships_handler))
        .route("/ws/events", get(ws_handler))
        .route("/health", get(health_handler))
        .layer(axum::middleware::from_fn(request_guard))
        .with_state(state)
}

fn env_list(var: &str) -> Vec<String> {
    std::env::var(var)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn allowed_hosts() -> &'static Vec<String> {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| env_list("DASHBOARD_ALLOWED_HOSTS"))
}

fn allowed_origins() -> &'static Vec<String> {
    static ORIGINS: OnceLock<Vec<String>> = OnceLock::new();
    ORIGINS.get_or_init(|| env_list("DASHBOARD_ALLOWED_ORIGINS"))
}

fn is_loopback_name(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// `host[:port]` -> `host` (IPv6 literals keep their brackets stripped).
fn strip_port(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => authority,
    }
}

pub fn host_allowed(host_header: &str) -> bool {
    let host = strip_port(host_header.trim()).to_ascii_lowercase();
    is_loopback_name(&host) || allowed_hosts().contains(&host)
}

pub fn origin_allowed(origin: &str) -> bool {
    let origin = origin.trim().to_ascii_lowercase();
    if allowed_origins().contains(&origin) {
        return true;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false; // includes the literal "null" origin
    };
    matches!(scheme, "http" | "https") && is_loopback_name(strip_port(rest.trim_end_matches('/')))
}

async fn request_guard(req: Request, next: Next) -> Response {
    let headers = req.headers();
    if let Some(host) = headers.get(header::HOST) {
        let ok = host.to_str().map(host_allowed).unwrap_or(false);
        if !ok {
            tracing::warn!(host = ?host, "refused request with a non-loopback Host header");
            return (StatusCode::FORBIDDEN, "Host not allowed").into_response();
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let ok = origin.to_str().map(origin_allowed).unwrap_or(false);
        if !ok {
            tracing::warn!(origin = ?origin, "refused cross-origin request");
            return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
        }
    }
    next.run(req).await
}

#[derive(Debug, Deserialize)]
pub struct CommandRequest {
    pub actor: String,
    pub command: DashboardCommand,
}

#[derive(Debug, Serialize)]
pub struct CommandResponse {
    pub command_version: u64,
    pub outcome: CommandOutcome,
}

async fn command_handler(
    State(state): State<Arc<BridgeState>>,
    Json(request): Json<CommandRequest>,
) -> Json<CommandResponse> {
    let outcome = if let Err(e) = validate_text("actor", &request.actor, MAX_ACTOR_LEN) {
        CommandOutcome::rejected(e)
    } else if let DashboardCommand::AccountSetCredentials {
        account_id,
        api_key,
        api_secret,
        api_passphrase,
    } = &request.command
    {
        // The one command that needs an `.await` (a real Postgres write) to
        // be meaningfully applied - see credentials.rs.
        apply_account_set_credentials(&state, *account_id, api_key, api_secret, api_passphrase)
            .await
    } else {
        validate_and_apply(&request.command, &state, request.actor.trim())
    };
    let command_version = state.next_command_version();

    tracing::info!(
        actor = %request.actor,
        command = request.command.type_name(),
        command_version,
        accepted = outcome.accepted,
        reason = ?outcome.reason,
        "dashboard command"
    );

    // Spawned, never awaited: a slow or unreachable Postgres can never add
    // latency to, or fail, the command response. `redact_for_audit` (not
    // `.clone()`) so a plaintext credential never reaches the audit table.
    spawn_audit_write(
        state.clone(),
        request.command.redact_for_audit(),
        outcome.clone(),
        command_version,
        request.actor.clone(),
    );

    Json(CommandResponse {
        command_version,
        outcome,
    })
}

async fn health_handler() -> &'static str {
    "ok"
}

/// A dashboard client calls this once on connect (and again whenever its
/// event stream reconnects or reports lag), then relies on `/ws/events`.
async fn state_handler(State(state): State<Arc<BridgeState>>) -> Json<StateSnapshot> {
    Json(build_snapshot(&state))
}

async fn status_handler(State(state): State<Arc<BridgeState>>) -> Json<SystemStatus> {
    Json(build_system_status(&state))
}

async fn books_handler(State(state): State<Arc<BridgeState>>) -> Json<Vec<BookTop>> {
    Json(build_books(&state).await)
}

async fn relationships_handler(State(state): State<Arc<BridgeState>>) -> Response {
    match state.relationships.get() {
        Some(catalog) => Json(catalog.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": "no relationships loaded - this bridge was started without --relationships-file"
            })),
        )
            .into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<BridgeState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| relay_events(socket, state))
}

fn system_status_event(state: &BridgeState) -> Event {
    let status = build_system_status(state);
    Event::SystemStatus {
        at: status.server_time,
        status: serde_json::to_value(&status).unwrap_or(serde_json::Value::Null),
    }
}

/// Publishes `Event::SystemStatus` on the bus every `interval` while anyone
/// is subscribed - the live half of every status indicator, and the
/// stream's own liveness signal for clients.
pub fn spawn_status_heartbeat(state: Arc<BridgeState>, interval: Duration) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if state.bus.subscriber_count() > 0 {
                state.bus.publish(system_status_event(&state));
            }
        }
    });
}

async fn relay_events(socket: WebSocket, state: Arc<BridgeState>) {
    let mut rx = state.bus.subscribe();
    let (mut sink, mut incoming) = socket.split();

    // Current status immediately, so a client never has to wait for the
    // first heartbeat to know whether anything is running.
    if let Ok(json) = serde_json::to_string(&system_status_event(&state)) {
        if sink.send(WsMessage::Text(json)).await.is_err() {
            return;
        }
    }

    loop {
        tokio::select! {
            received = rx.recv() => {
                let text = match received {
                    Ok(event) => match serde_json::to_string(&event) {
                        Ok(json) => json,
                        Err(_) => continue,
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        // Tell the client instead of silently dropping: it
                        // must re-fetch /state, since events it will never
                        // see may have changed balances or kill switches.
                        tracing::warn!(skipped, "ws relay client lagged behind the event bus");
                        serde_json::json!({
                            "type": "StreamLagged",
                            "skipped": skipped,
                            "at": chrono::Utc::now(),
                        })
                        .to_string()
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                };
                if sink.send(WsMessage::Text(text)).await.is_err() {
                    return; // client disconnected
                }
            }
            msg = incoming.next() => match msg {
                // Close, error, or end of stream: stop relaying (and
                // release the bus subscription) right away, rather than on
                // the next failed send.
                None | Some(Err(_)) | Some(Ok(WsMessage::Close(_))) => return,
                Some(Ok(_)) => {} // clients have nothing to say; pings are auto-answered
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlatformCeilings;
    use rust_decimal_macros::dec;
    use spreadforge_common::Size;
    use spreadforge_events::EventBus;
    use spreadforge_risk::RiskLimits;

    fn ceilings() -> PlatformCeilings {
        PlatformCeilings {
            account_limits: RiskLimits {
                max_order_size: Size::new(dec!(1000)).unwrap(),
                max_per_market_exposure: dec!(5000),
                max_per_event_exposure: dec!(15000),
                max_unhedged_notional: dec!(10000),
                max_unhedged_seconds: 30,
                max_concurrent_arb_trades: 5,
                max_open_orders: 20,
                daily_loss_limit: dec!(2000),
            },
            max_slippage_bps: 100,
            max_participation_pct: dec!(50),
        }
    }

    fn test_state() -> Arc<BridgeState> {
        Arc::new(BridgeState::new(EventBus::default(), ceilings(), false))
    }

    #[test]
    fn host_guard_accepts_only_loopback_names() {
        assert!(host_allowed("127.0.0.1:8100"));
        assert!(host_allowed("localhost"));
        assert!(host_allowed("LOCALHOST:8100"));
        assert!(host_allowed("[::1]:8100"));
        assert!(!host_allowed("evil.example.com"));
        assert!(!host_allowed("evil.example.com:8100"));
        assert!(!host_allowed("192.168.1.10:8100"));
    }

    #[test]
    fn origin_guard_accepts_only_loopback_web_origins() {
        assert!(origin_allowed("http://127.0.0.1:5173"));
        assert!(origin_allowed("http://localhost:5173"));
        assert!(origin_allowed("http://[::1]:5173"));
        assert!(!origin_allowed("https://evil.example.com"));
        assert!(!origin_allowed("http://127.0.0.1.evil.example.com"));
        assert!(!origin_allowed("null"));
        assert!(!origin_allowed("file://"));
    }

    #[tokio::test]
    async fn an_empty_actor_is_rejected() {
        let state = test_state();
        let resp = command_handler(
            State(state),
            Json(CommandRequest {
                actor: "  ".into(),
                command: DashboardCommand::Start,
            }),
        )
        .await;
        assert!(!resp.0.outcome.accepted);
        assert!(resp.0.outcome.reason.unwrap().contains("actor"));
    }

    #[tokio::test]
    async fn health_endpoint_responds_ok() {
        assert_eq!(health_handler().await, "ok");
    }

    #[tokio::test]
    async fn command_handler_applies_start_and_returns_an_incrementing_version() {
        let state = test_state();
        let req1 = CommandRequest {
            actor: "ops@example.com".into(),
            command: DashboardCommand::Start,
        };
        let resp1 = command_handler(State(state.clone()), Json(req1)).await;
        assert!(resp1.0.outcome.accepted);
        assert_eq!(resp1.0.command_version, 1);

        let req2 = CommandRequest {
            actor: "ops@example.com".into(),
            command: DashboardCommand::Pause,
        };
        let resp2 = command_handler(State(state), Json(req2)).await;
        assert_eq!(resp2.0.command_version, 2);
    }

    #[tokio::test]
    async fn state_endpoint_reflects_applied_commands() {
        let state = test_state();
        let req = CommandRequest {
            actor: "ops@example.com".into(),
            command: DashboardCommand::AccountCreate {
                label: "desk-1".into(),
                mode: spreadforge_accounts::AccountMode::Paper,
                capital_allocation: dec!(1000),
            },
        };
        let _ = command_handler(State(state.clone()), Json(req)).await;

        let snapshot = state_handler(State(state)).await;
        assert_eq!(snapshot.0.accounts.len(), 1);
        assert_eq!(snapshot.0.command_version, 1);
    }
}
