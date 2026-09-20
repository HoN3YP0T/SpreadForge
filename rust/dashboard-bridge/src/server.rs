//! axum HTTP+WS server: `POST /command` (the one validated/atomic command
//! path) and `GET /ws/events` (the bus relay). Both are thin - all real
//! logic lives in `command.rs` and `spreadforge_events`.

use crate::audit::spawn_audit_write;
use crate::command::{validate_and_apply, CommandOutcome, DashboardCommand};
use crate::credentials::apply_account_set_credentials;
use crate::snapshot::{build_snapshot, StateSnapshot};
use crate::state::BridgeState;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub fn build_router(state: Arc<BridgeState>) -> Router {
    Router::new()
        .route("/command", post(command_handler))
        .route("/state", get(state_handler))
        .route("/ws/events", get(ws_handler))
        .route("/health", get(health_handler))
        .with_state(state)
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
    // AccountSetCredentials is the one command that needs an `.await`
    // (a real Postgres write, not just an in-memory mutation) to be
    // meaningfully "applied" at all - see command.rs's stub arm and
    // credentials.rs's module doc comment for why this can't go through
    // validate_and_apply like everything else.
    let outcome = if let DashboardCommand::AccountSetCredentials {
        account_id,
        api_key,
        api_secret,
        api_passphrase,
    } = &request.command
    {
        apply_account_set_credentials(&state, *account_id, api_key, api_secret, api_passphrase)
            .await
    } else {
        validate_and_apply(&request.command, &state, &request.actor)
    };
    let command_version = state.next_command_version();

    tracing::info!(
        actor = %request.actor,
        command_version,
        accepted = outcome.accepted,
        reason = ?outcome.reason,
        "dashboard command"
    );

    // Spawned, never awaited: a slow or unreachable Postgres can never add
    // latency to, or fail, the command response below. `redact_for_audit`
    // (not `.clone()`) so a plaintext credential submitted here never
    // reaches `dashboard_commands.payload`.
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

/// A dashboard client calls this once on connect for its first paint, then
/// relies on `GET /ws/events` for live deltas - no polling loop against
/// this route.
async fn state_handler(State(state): State<Arc<BridgeState>>) -> Json<StateSnapshot> {
    Json(build_snapshot(&state))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<BridgeState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| relay_events(socket, state))
}

async fn relay_events(mut socket: WebSocket, state: Arc<BridgeState>) {
    let mut rx = state.bus.subscribe();
    loop {
        match rx.recv().await {
            Ok(event) => {
                let Ok(json) = serde_json::to_string(&event) else {
                    continue;
                };
                if socket.send(WsMessage::Text(json)).await.is_err() {
                    return; // client disconnected
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(skipped, "ws relay client lagged behind the event bus");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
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
