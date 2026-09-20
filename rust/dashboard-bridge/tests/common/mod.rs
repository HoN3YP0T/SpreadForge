#![allow(dead_code)] // each test binary in this directory only uses a subset of these helpers

//! Shared helper for the black-box integration tests in this directory:
//! spins up the real axum server (`server::build_router`) bound to an
//! ephemeral loopback port, exactly as `main.rs` does, so these tests
//! exercise actual HTTP/WebSocket traffic rather than calling handler
//! functions in-process.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use spreadforge_common::Size;
use spreadforge_dashboard_bridge::{server, BridgeState, PlatformCeilings};
use spreadforge_events::EventBus;
use spreadforge_risk::RiskLimits;
use std::net::SocketAddr;
use std::sync::Arc;

pub fn test_ceilings() -> PlatformCeilings {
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
        max_participation_pct: Decimal::from(50),
    }
}

/// Binds the real router to `127.0.0.1:0`, serves it on a background task,
/// and returns the address it actually bound to plus the shared state (so
/// a test can e.g. publish directly onto `state.bus` to prove a live event
/// reaches a real WebSocket client).
pub async fn spawn_server() -> (SocketAddr, Arc<BridgeState>) {
    spawn_server_with(false).await
}

pub async fn spawn_server_with(live_mode_unlocked: bool) -> (SocketAddr, Arc<BridgeState>) {
    let state = BridgeState::new(EventBus::default(), test_ceilings(), live_mode_unlocked);
    spawn(state).await
}

/// Same as `spawn_server`, but with `state.audit_pool` set - for the
/// dashboard_commands persistence tests, which are the only ones that need
/// a real Postgres.
pub async fn spawn_server_with_audit_pool(pool: sqlx::PgPool) -> (SocketAddr, Arc<BridgeState>) {
    let state = BridgeState::new(EventBus::default(), test_ceilings(), false).with_audit_pool(pool);
    spawn(state).await
}

/// Same as `spawn_server_with_audit_pool`, but also with `state.secrets`
/// set - for `AccountSetCredentials` tests, which need both a database and
/// an encryption key configured to ever accept anything.
pub async fn spawn_server_with_audit_pool_and_secrets(
    pool: sqlx::PgPool,
) -> (SocketAddr, Arc<BridgeState>) {
    let state = BridgeState::new(EventBus::default(), test_ceilings(), false)
        .with_audit_pool(pool)
        .with_secrets_manager(spreadforge_accounts::SecretsManager::from_key_material(
            "integration-test-master-key",
        ));
    spawn(state).await
}

async fn spawn(state: BridgeState) -> (SocketAddr, Arc<BridgeState>) {
    let state = Arc::new(state);
    let app = server::build_router(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (addr, state)
}
