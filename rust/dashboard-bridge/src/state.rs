//! Shared bridge state: the account registry, the event bus, platform-wide
//! ceilings a dashboard command can never exceed, trading-status/strategy
//! state, and handles onto the embedded orchestrator's live status (feed
//! health, counters, order books) so every status the dashboard shows is
//! read from the component that owns it.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use spreadforge_accounts::{AccountRegistry, SecretsManager};
use spreadforge_book::BookStore;
use spreadforge_events::EventBus;
use spreadforge_orchestrator::{
    shared_strategy, OrchestratorStats, RelationshipCatalog, SharedFeedStatus, SharedStrategy,
    StrategySettings,
};
use spreadforge_risk::RiskLimits;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
// SCREAMING_SNAKE_CASE (not UPPERCASE): `StoppedNew` must serialize as
// `STOPPED_NEW`, the value the dashboard expects - UPPERCASE produced
// `STOPPEDNEW`, which matched nothing on the frontend.
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradingStatus {
    Running,
    Paused,
    /// No new LEG1 entries. Every trade resolves synchronously, so this is
    /// operationally identical to `Paused` today.
    StoppedNew,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct StrategyThresholds {
    /// Enforced: minimum net edge (USDC) to act on.
    pub min_net_edge: Decimal,
    /// Not enforced: no expected-value model exists yet.
    pub min_ev: Decimal,
    /// Not enforced: no fill-probability model exists yet.
    pub min_fill_probability: Decimal,
    /// Enforced: slippage buffer (bps of notional) deducted from the edge.
    pub max_slippage_bps: u32,
    /// Enforced: max age of a book not confirmed current by the live feed.
    pub max_book_age_ms: i64,
    /// Not enforced: trades resolve synchronously, so nothing is ever left
    /// unhedged across loop iterations (per-account `max_unhedged_seconds`
    /// is likewise not a live constraint).
    pub max_unhedged_time_s: i64,
    /// Enforced: caps the probe/trade size per leg.
    pub max_order_size: Decimal,
    /// Enforced: max share of the visible depth a leg may take.
    pub max_participation_pct: Decimal,
}

/// Which `StrategyThresholds` fields the running loop actually reads - sent
/// with every snapshot so the dashboard can label the others honestly.
pub const ENFORCED_THRESHOLDS: &[&str] = &[
    "min_net_edge",
    "max_slippage_bps",
    "max_book_age_ms",
    "max_order_size",
    "max_participation_pct",
];

impl Default for StrategyThresholds {
    fn default() -> Self {
        Self::from_settings(&StrategySettings::default())
    }
}

impl StrategyThresholds {
    pub fn from_settings(s: &StrategySettings) -> Self {
        Self {
            min_net_edge: s.min_net_edge,
            min_ev: Decimal::ZERO,
            min_fill_probability: Decimal::ZERO,
            max_slippage_bps: s.slippage_bps,
            max_book_age_ms: s.max_book_age_ms,
            max_unhedged_time_s: 30,
            max_order_size: s.max_order_size,
            max_participation_pct: s.max_participation_pct,
        }
    }

    pub fn to_settings(&self) -> StrategySettings {
        StrategySettings {
            min_net_edge: self.min_net_edge,
            slippage_bps: self.max_slippage_bps,
            max_book_age_ms: self.max_book_age_ms,
            max_order_size: self.max_order_size,
            max_participation_pct: self.max_participation_pct,
        }
    }
}

/// Hard ceilings no dashboard command may ever push a value past -
/// sourced the same way the LIVE gate sources its signed limits.
pub struct PlatformCeilings {
    pub account_limits: RiskLimits,
    pub max_slippage_bps: u32,
    pub max_participation_pct: Decimal,
}

/// The bridge-wide kill-switch latch. While set, `Start` is refused and new
/// accounts are created already tripped, so a global halt can't be bypassed
/// by creating a fresh account or pressing Start - only
/// `GlobalKillSwitchReset` clears it.
#[derive(Debug, Clone, Serialize)]
pub struct GlobalKillSwitchState {
    pub reason: String,
    pub actor: String,
    pub tripped_at: DateTime<Utc>,
}

/// Health of the best-effort Postgres writers (audit + trade history).
#[derive(Default)]
pub struct PersistenceStatus {
    pub rows_written: AtomicU64,
    pub write_failures: AtomicU64,
    pub last_success_ms: AtomicI64,
    last_error: Mutex<Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersistenceStatusSnapshot {
    pub enabled: bool,
    pub rows_written: u64,
    pub write_failures: u64,
    pub last_success_ms: Option<i64>,
    pub last_error: Option<String>,
}

impl PersistenceStatus {
    pub fn record_ok(&self, rows: u64) {
        self.rows_written.fetch_add(rows, Ordering::Relaxed);
        self.last_success_ms
            .store(Utc::now().timestamp_millis(), Ordering::Relaxed);
    }

    pub fn record_failure(&self, error: impl Into<String>) {
        self.write_failures.fetch_add(1, Ordering::Relaxed);
        *self.last_error.lock().unwrap() = Some(error.into());
    }

    pub fn snapshot(&self, enabled: bool) -> PersistenceStatusSnapshot {
        let last = self.last_success_ms.load(Ordering::Relaxed);
        PersistenceStatusSnapshot {
            enabled,
            rows_written: self.rows_written.load(Ordering::Relaxed),
            write_failures: self.write_failures.load(Ordering::Relaxed),
            last_success_ms: (last > 0).then_some(last),
            last_error: self.last_error.lock().unwrap().clone(),
        }
    }
}

pub struct BridgeState {
    /// `Arc`-wrapped so the embedded orchestrator task can share it without
    /// `spreadforge-orchestrator` depending on this crate.
    pub registry: Arc<Mutex<AccountRegistry>>,
    pub bus: EventBus,
    pub ceilings: PlatformCeilings,
    pub trading_status: Mutex<TradingStatus>,
    /// What the dashboard shows and edits; every accepted change is also
    /// written through to `strategy`, which the running loop reads live.
    pub strategy_thresholds: Mutex<StrategyThresholds>,
    pub strategy: SharedStrategy,
    pub live_mode_unlocked: bool,
    command_version: AtomicU64,
    /// Best-effort Postgres sink for audit rows, account mirrors, and trade
    /// history. `None` means "no DATABASE_URL configured" - the bridge is
    /// fully functional either way.
    pub audit_pool: Option<sqlx::PgPool>,
    pub persistence: PersistenceStatus,
    /// Mirrors `trading_status == Running`; the one signal the embedded
    /// orchestrator reads to decide whether to act on an opportunity.
    pub execute_enabled: Arc<AtomicBool>,
    pub global_kill: Mutex<Option<GlobalKillSwitchState>>,
    /// Live counters from the embedded orchestrator loop.
    pub orchestrator_stats: Arc<OrchestratorStats>,
    /// Whether this bridge was started with an orchestrator at all
    /// (`--relationships-file`) - distinguishes "not configured" from
    /// "configured but stopped/failed".
    pub orchestrator_configured: AtomicBool,
    /// Health of the market-data feed the orchestrator trades on.
    pub feed_status: Arc<SharedFeedStatus>,
    /// The orchestrator's order books, for `GET /books`.
    pub book_store: Arc<RwLock<BookStore>>,
    /// What the orchestrator is watching, for `GET /relationships`.
    pub relationships: OnceLock<RelationshipCatalog>,
    /// AES-256-GCM encryption for account API credentials at rest. `None`
    /// means no (acceptable) master key was configured.
    pub secrets: Option<SecretsManager>,
    pub started_at: DateTime<Utc>,
}

impl BridgeState {
    pub fn new(bus: EventBus, ceilings: PlatformCeilings, live_mode_unlocked: bool) -> Self {
        Self::with_strategy(
            bus,
            ceilings,
            live_mode_unlocked,
            StrategySettings::default(),
        )
    }

    pub fn with_strategy(
        bus: EventBus,
        ceilings: PlatformCeilings,
        live_mode_unlocked: bool,
        strategy: StrategySettings,
    ) -> Self {
        Self {
            registry: Arc::new(Mutex::new(AccountRegistry::new())),
            bus,
            ceilings,
            trading_status: Mutex::new(TradingStatus::Paused),
            strategy_thresholds: Mutex::new(StrategyThresholds::from_settings(&strategy)),
            strategy: shared_strategy(strategy),
            live_mode_unlocked,
            command_version: AtomicU64::new(0),
            audit_pool: None,
            persistence: PersistenceStatus::default(),
            execute_enabled: Arc::new(AtomicBool::new(false)),
            global_kill: Mutex::new(None),
            orchestrator_stats: Arc::new(OrchestratorStats::default()),
            orchestrator_configured: AtomicBool::new(false),
            feed_status: Arc::new(SharedFeedStatus::new()),
            book_store: Arc::new(RwLock::new(BookStore::new())),
            relationships: OnceLock::new(),
            secrets: None,
            started_at: Utc::now(),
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

    /// Read-only peek at the current version, for snapshot responses.
    pub fn current_command_version(&self) -> u64 {
        self.command_version.load(Ordering::SeqCst)
    }

    pub fn global_kill_active(&self) -> bool {
        self.global_kill.lock().unwrap().is_some()
    }
}
