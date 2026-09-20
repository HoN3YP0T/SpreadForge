//! Shared bridge state: the account registry, the event bus, platform-wide
//! ceilings a dashboard command can never exceed, and simple global
//! trading-status/strategy-threshold state. Everything mutable lives
//! behind one mutex guarding the whole registry - commands are applied one
//! at a time, atomically, never interleaved.

use rust_decimal::Decimal;
use spreadforge_accounts::{AccountRegistry, SecretsManager};
use spreadforge_events::EventBus;
use spreadforge_orchestrator::OrchestratorStats;
use spreadforge_risk::RiskLimits;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TradingStatus {
    Running,
    Paused,
    /// No new LEG1 entries; existing trades may still finish/unwind.
    StoppedNew,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StrategyThresholds {
    pub min_net_edge: Decimal,
    pub min_ev: Decimal,
    pub min_fill_probability: Decimal,
    pub max_slippage_bps: u32,
    pub max_book_age_ms: i64,
    pub max_unhedged_time_s: i64,
    pub max_order_size: Decimal,
    pub max_participation_pct: Decimal,
}

impl Default for StrategyThresholds {
    fn default() -> Self {
        Self {
            min_net_edge: Decimal::new(1, 1), // 0.1
            min_ev: Decimal::ZERO,
            min_fill_probability: Decimal::new(5, 1), // 0.5
            max_slippage_bps: 50,
            max_book_age_ms: 5000,
            max_unhedged_time_s: 30,
            max_order_size: Decimal::from(1000),
            max_participation_pct: Decimal::from(50),
        }
    }
}

/// Hard ceilings no dashboard command may ever push a value past -
/// sourced the same way Phase 10's LIVE gate sources its signed limits, so
/// there is exactly one notion of "the platform's maximum" regardless of
/// entry point.
pub struct PlatformCeilings {
    pub account_limits: RiskLimits,
    pub max_slippage_bps: u32,
    pub max_participation_pct: Decimal,
}

pub struct BridgeState {
    /// `Arc`-wrapped (not just `Mutex`-wrapped) so `main.rs` can clone out
    /// an independent handle to hand to the embedded orchestrator task
    /// (`spreadforge_orchestrator::run_embedded`) without that crate
    /// needing to depend on this one - `spreadforge-orchestrator` cannot
    /// import `BridgeState` (this crate already depends on it), so it
    /// only ever sees the plain `Arc<Mutex<AccountRegistry>>` underneath.
    pub registry: Arc<Mutex<AccountRegistry>>,
    pub bus: EventBus,
    pub ceilings: PlatformCeilings,
    pub trading_status: Mutex<TradingStatus>,
    pub strategy_thresholds: Mutex<StrategyThresholds>,
    pub live_mode_unlocked: bool,
    command_version: AtomicU64,
    /// Best-effort audit sink for `dashboard_commands` (and a minimal
    /// mirror of mutated `accounts` rows, needed for that table's foreign
    /// key). `None` means "no DATABASE_URL configured" - the bridge is
    /// fully functional either way; every command still applies
    /// atomically and is still `tracing`-logged regardless of whether
    /// this is set. See `server.rs::write_audit_row`.
    pub audit_pool: Option<sqlx::PgPool>,
    /// Mirrors `trading_status == Running`, kept in lockstep by every
    /// command that changes `trading_status` (see `command.rs`). The one
    /// signal the embedded orchestrator reads to decide whether to act on
    /// a detected opportunity or only publish it - a plain `AtomicBool`
    /// rather than sharing the `TradingStatus` enum itself, since
    /// `spreadforge-orchestrator` cannot depend on this crate for that
    /// type without creating a dependency cycle.
    pub execute_enabled: Arc<AtomicBool>,
    /// Live counters from the embedded orchestrator loop (if one is
    /// running - see `main.rs`'s `--relationships-file`), surfaced on
    /// `GET /state` by `snapshot.rs`. Stays at its all-zero default when
    /// no orchestrator was started.
    pub orchestrator_stats: Arc<OrchestratorStats>,
    /// AES-256-GCM encryption for account API credentials at rest (see
    /// `spreadforge_accounts::secrets`), keyed from
    /// `SPREADFORGE_SECRETS_MASTER_KEY`. `None` means that env var wasn't
    /// set - the bridge is fully functional either way, but
    /// `AccountSetCredentials` (see `credentials.rs`) refuses to run
    /// without it rather than silently skipping encryption.
    pub secrets: Option<SecretsManager>,
}

impl BridgeState {
    pub fn new(bus: EventBus, ceilings: PlatformCeilings, live_mode_unlocked: bool) -> Self {
        Self {
            registry: Arc::new(Mutex::new(AccountRegistry::new())),
            bus,
            ceilings,
            trading_status: Mutex::new(TradingStatus::Paused),
            strategy_thresholds: Mutex::new(StrategyThresholds::default()),
            live_mode_unlocked,
            command_version: AtomicU64::new(0),
            audit_pool: None,
            execute_enabled: Arc::new(AtomicBool::new(false)),
            orchestrator_stats: Arc::new(OrchestratorStats::default()),
            secrets: None,
        }
    }

    pub fn with_audit_pool(mut self, pool: sqlx::PgPool) -> Self {
        self.audit_pool = Some(pool);
        self
    }

    pub fn with_secrets_manager(mut self, secrets: SecretsManager) -> Self {
        self.secrets = Some(secrets);
        self
    }

    pub fn next_command_version(&self) -> u64 {
        self.command_version.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Read-only peek at the current version, for snapshot responses - never
    /// increments (only `next_command_version`, called once per applied
    /// command, does that).
    pub fn current_command_version(&self) -> u64 {
        self.command_version.load(Ordering::SeqCst)
    }
}
