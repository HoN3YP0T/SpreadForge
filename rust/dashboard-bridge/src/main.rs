//! dashboard-bridge binary: binds a localhost-only HTTP+WS server. Refuses
//! to start if the configured bind address isn't a loopback address - this
//! project's constraint against exposing the Dashboard API beyond
//! localhost/internal is enforced in code, not just by convention.

use clap::Parser;
use rust_decimal::Decimal;
use spreadforge_common::Size;
use spreadforge_dashboard_bridge::{server, BridgeState, PlatformCeilings};
use spreadforge_events::EventBus;
use spreadforge_risk::{verify_signed_risk_limits, RiskLimits, SignedRiskLimits};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Parser)]
#[command(
    name = "dashboard-bridge",
    about = "SpreadForge dashboard bridge (localhost-only)"
)]
struct Cli {
    #[arg(
        long,
        env = "DASHBOARD_BRIDGE_BIND_ADDR",
        default_value = "127.0.0.1:8100"
    )]
    bind_addr: String,

    /// Same signed risk-limits file Phase 10's LIVE gate uses - also this
    /// bridge's source of platform-wide account risk-limit ceilings.
    #[arg(long, env = "SPREADFORGE_RISK_LIMITS_FILE")]
    risk_limits_file: Option<PathBuf>,

    #[arg(long, default_value_t = false)]
    confirm_live: bool,

    /// Optional: enables best-effort `dashboard_commands` audit
    /// persistence (audit.rs). The bridge is fully functional without
    /// this - every command still applies atomically and is still
    /// `tracing`-logged either way.
    #[arg(long, env = "DATABASE_URL")]
    database_url: Option<String>,
}

fn default_ceilings() -> RiskLimits {
    RiskLimits {
        max_order_size: Size::new(Decimal::from(1000)).unwrap(),
        max_per_market_exposure: Decimal::from(5000),
        max_per_event_exposure: Decimal::from(15000),
        max_unhedged_notional: Decimal::from(10000),
        max_unhedged_seconds: 30,
        max_concurrent_arb_trades: 5,
        max_open_orders: 20,
        daily_loss_limit: Decimal::from(2000),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();

    let addr: SocketAddr = cli
        .bind_addr
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid --bind-addr {}: {e}", cli.bind_addr))?;
    if !addr.ip().is_loopback() {
        anyhow::bail!(
            "refusing to start: bind address {} is not a loopback address. \
             The dashboard bridge may only listen on localhost/internal interfaces \
             per this project's network-exposure constraint.",
            addr
        );
    }

    let signed_limits: Option<SignedRiskLimits> = match &cli.risk_limits_file {
        Some(path) => {
            let contents = std::fs::read_to_string(path).map_err(|e| {
                anyhow::anyhow!("failed to read risk-limits file {}: {e}", path.display())
            })?;
            Some(serde_json::from_str(&contents).map_err(|e| {
                anyhow::anyhow!("failed to parse risk-limits file {}: {e}", path.display())
            })?)
        }
        None => None,
    };
    let signing_key = std::env::var("SPREADFORGE_RISK_SIGNING_KEY").unwrap_or_default();

    let (account_ceiling, live_mode_unlocked) = match &signed_limits {
        Some(signed)
            if cli.confirm_live && verify_signed_risk_limits(signed, signing_key.as_bytes()) =>
        {
            (signed.limits.clone(), true)
        }
        Some(signed) => {
            tracing::warn!("risk-limits file present but not validly signed/confirmed - LIVE mode stays locked");
            (signed.limits.clone(), false)
        }
        None => {
            tracing::warn!("no risk-limits file provided - using conservative built-in ceilings, LIVE mode locked");
            (default_ceilings(), false)
        }
    };

    let ceilings = PlatformCeilings {
        account_limits: account_ceiling,
        max_slippage_bps: 500,
        max_participation_pct: Decimal::from(75),
    };

    let mut state = BridgeState::new(EventBus::default(), ceilings, live_mode_unlocked);
    match &cli.database_url {
        Some(url) => {
            // connect_lazy never blocks startup or fails here on a
            // momentarily-down Postgres - the first audit write after it
            // recovers just succeeds normally; every write until then is
            // logged and swallowed by audit.rs, never surfaced to a
            // dashboard command's caller.
            match sqlx::postgres::PgPoolOptions::new().connect_lazy(url) {
                Ok(pool) => {
                    tracing::info!("dashboard command audit will persist to Postgres");
                    state = state.with_audit_pool(pool);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "invalid DATABASE_URL - dashboard command audit will only reach tracing logs");
                }
            }
        }
        None => {
            tracing::warn!(
                "no DATABASE_URL configured - dashboard command audit will only reach tracing logs"
            );
        }
    }
    let state = Arc::new(state);
    let app = server::build_router(state);

    tracing::info!(%addr, live_mode_unlocked, "dashboard-bridge listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
