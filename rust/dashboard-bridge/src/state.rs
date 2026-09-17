//! Shared bridge state: the account registry, the event bus, platform-wide
//! ceilings a dashboard command can never exceed, and simple global
//! trading-status/strategy-threshold state. Everything mutable lives
//! behind one mutex guarding the whole registry - commands are applied one
//! at a time, atomically, never interleaved.

use rust_decimal::Decimal;
use spreadforge_accounts::AccountRegistry;
use spreadforge_events::EventBus;
use spreadforge_risk::RiskLimits;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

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
    pub registry: Mutex<AccountRegistry>,
    pub bus: EventBus,
    pub ceilings: PlatformCeilings,
    pub trading_status: Mutex<TradingStatus>,
    pub strategy_thresholds: Mutex<StrategyThresholds>,
    pub live_mode_unlocked: bool,
    command_version: AtomicU64,
}

impl BridgeState {
    pub fn new(bus: EventBus, ceilings: PlatformCeilings, live_mode_unlocked: bool) -> Self {
        Self {
            registry: Mutex::new(AccountRegistry::new()),
            bus,
            ceilings,
            trading_status: Mutex::new(TradingStatus::Paused),
            strategy_thresholds: Mutex::new(StrategyThresholds::default()),
            live_mode_unlocked,
            command_version: AtomicU64::new(0),
        }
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
