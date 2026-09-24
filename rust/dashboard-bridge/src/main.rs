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

    /// Path to a relationships config file (written by
    /// `python -m spreadforge.discovery`, see docs/complete-guide.md
    /// Section 2.1). Providing this starts the embedded PAPER-mode
    /// orchestrator loop (`spreadforge_orchestrator::run_embedded`) as a
    /// background task sharing this bridge's real `EventBus` and
    /// `AccountRegistry`; without it, the bridge behaves exactly as it
    /// did before this flag existed (control plane only).
    #[arg(long)]
    relationships_file: Option<PathBuf>,

    /// Size (in shares) to probe each relationship at when checking for
    /// an opportunity, and the size actually traded if one's found.
    #[arg(long, default_value = "10")]
    probe_size: Decimal,

    /// Initial minimum net edge (USDC) required before an opportunity is
    /// acted on. Seeds the dashboard's `min_net_edge` threshold - the value
    /// shown there is always the one the running loop uses, and can be
    /// changed live via StrategySetThresholds.
    #[arg(long, default_value = "0.01")]
    min_net_edge: Decimal,

    /// Taker fee rate (bps) assumed for markets whose own rate isn't in the
    /// relationships file (discovery records each market's real rate). The
    /// default is the highest documented Polymarket category rate (7%), so
    /// an unknown fee can never make an edge look bigger than it is.
    #[arg(long, default_value_t = spreadforge_orchestrator::CONSERVATIVE_DEFAULT_FEE_RATE_BPS)]
    fee_rate_bps: u32,

    /// Polymarket CLOB WebSocket URL. Same variable name documented (but
    /// previously unused here) in .env.example.
    #[arg(long, env = "POLYMARKET_CLOB_WS_URL")]
    ws_url: Option<String>,

    /// Polymarket CLOB REST URL, for snapshot bootstrap/resync. Same
    /// variable name documented (but previously unused here) in
    /// .env.example.
    #[arg(long, env = "POLYMARKET_CLOB_API_URL")]
    rest_url: Option<String>,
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

/// Why a secrets master key is unacceptable, if it is.
fn master_key_problem(key: &str) -> Option<&'static str> {
    let key = key.trim();
    if key.is_empty() {
        return Some("empty");
    }
    if key.contains("changeme") || key.contains("change_me") || key.contains("do_not_commit") {
        return Some("still the .env.example placeholder");
    }
    if key.len() < 32 {
        return Some("shorter than 32 characters");
    }
    None
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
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

    if cli.min_net_edge < Decimal::ZERO {
        anyhow::bail!("--min-net-edge must be >= 0");
    }
    let probe_size =
        Size::new(cli.probe_size).map_err(|e| anyhow::anyhow!("invalid --probe-size: {e}"))?;
    if probe_size.is_zero() {
        anyhow::bail!("--probe-size must be > 0");
    }
    let strategy = spreadforge_orchestrator::StrategySettings {
        min_net_edge: cli.min_net_edge,
        max_order_size: Decimal::min(
            spreadforge_orchestrator::StrategySettings::default().max_order_size,
            ceilings.account_limits.max_order_size.raw(),
        ),
        ..Default::default()
    };

    let mut state =
        BridgeState::with_strategy(EventBus::default(), ceilings, live_mode_unlocked, strategy);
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

    match std::env::var("SPREADFORGE_SECRETS_MASTER_KEY") {
        Ok(key_material) => match master_key_problem(&key_material) {
            None => {
                tracing::info!(
                    "SPREADFORGE_SECRETS_MASTER_KEY configured - AccountSetCredentials is available"
                );
                state = state.with_secrets_manager(
                    spreadforge_accounts::SecretsManager::from_key_material(&key_material),
                );
            }
            Some(problem) => {
                // Encrypting real credentials under a guessable key would be
                // worse than not storing them: refuse, loudly.
                tracing::error!(
                    "SPREADFORGE_SECRETS_MASTER_KEY rejected ({problem}) - AccountSetCredentials \
                     will refuse every request. Generate one with e.g. `openssl rand -base64 32`."
                );
            }
        },
        Err(_) => {
            tracing::warn!(
                "no SPREADFORGE_SECRETS_MASTER_KEY configured - AccountSetCredentials will reject every request"
            );
        }
    }

    if let Some(pool) = &state.audit_pool {
        match spreadforge_dashboard_bridge::load_accounts_from_db(
            pool,
            &state.ceilings.account_limits,
        )
        .await
        {
            Ok(registry) => {
                let count = registry.len();
                *state.registry.lock().unwrap() = registry;
                tracing::info!(count, "reloaded accounts from Postgres");
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "failed to reload accounts from Postgres - starting with an empty registry"
                );
            }
        }
    }

    let state = Arc::new(state);

    if let Some(path) = &cli.relationships_file {
        // Load and validate up front: a missing, malformed, or empty
        // relationships file is a startup error, not a background task that
        // quietly dies while the dashboard reports "running".
        let loaded = spreadforge_orchestrator::load_relationships(path)?;
        let prepared =
            spreadforge_orchestrator::prepare_relationships(loaded, probe_size, cli.fee_rate_bps)?;
        let _ = state.relationships.set(prepared.catalog.clone());
        state
            .orchestrator_configured
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let mut handles = spreadforge_orchestrator::EmbeddedHandles {
            registry: state.registry.clone(),
            bus: state.bus.clone(),
            execute_enabled: state.execute_enabled.clone(),
            stats: state.orchestrator_stats.clone(),
            strategy: state.strategy.clone(),
            store: state.book_store.clone(),
            feed_status: state.feed_status.clone(),
            persist: None,
        };
        if let Some(pool) = &state.audit_pool {
            handles.persist = Some(spreadforge_dashboard_bridge::spawn_trade_writer(
                state.clone(),
                pool.clone(),
            ));
            tracing::info!("paper trade history will persist to Postgres");
        }
        let ws_url = cli
            .ws_url
            .clone()
            .unwrap_or_else(|| spreadforge_orchestrator::DEFAULT_CLOB_WS_URL.to_string());
        let rest_url = cli
            .rest_url
            .clone()
            .unwrap_or_else(|| spreadforge_orchestrator::DEFAULT_CLOB_REST_URL.to_string());
        let stats = state.orchestrator_stats.clone();
        let task = tokio::spawn(spreadforge_orchestrator::run_prepared(
            prepared, probe_size, ws_url, rest_url, handles,
        ));
        // Supervisor: whatever way the loop ends - error, or a panic - the
        // dashboard must show it stopped, with the reason, rather than keep
        // reporting "running".
        tokio::spawn(async move {
            let reason = match task.await {
                Ok(Ok(())) => "orchestrator loop exited".to_string(),
                Ok(Err(e)) => format!("orchestrator loop failed: {e}"),
                Err(e) if e.is_panic() => "orchestrator loop panicked".to_string(),
                Err(e) => format!("orchestrator loop aborted: {e}"),
            };
            tracing::error!(reason, "embedded orchestrator stopped");
            stats
                .running
                .store(false, std::sync::atomic::Ordering::SeqCst);
            stats.set_error(reason);
        });
        tracing::info!("embedded PAPER-mode orchestrator loop starting");
    }

    server::spawn_status_heartbeat(state.clone(), server::STATUS_HEARTBEAT_INTERVAL);

    let app = server::build_router(state);

    tracing::info!(%addr, live_mode_unlocked, "dashboard-bridge listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
