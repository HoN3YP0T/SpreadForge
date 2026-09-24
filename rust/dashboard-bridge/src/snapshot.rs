//! `GET /state`: a full, secrets-free snapshot of current bridge state for
//! a dashboard client's first paint. Live state push has two halves - this
//! is the "fetch once" half; `GET /ws/events` (server.rs) is the "then
//! subscribe to deltas, never poll" half. Builds only from the public
//! accessors `spreadforge_accounts`/`spreadforge_risk` already expose, so
//! there is no second read of restricted internals and nothing here can
//! desync from what those crates consider the truth.

use crate::state::{
    BridgeState, GlobalKillSwitchState, PersistenceStatusSnapshot, StrategyThresholds,
    TradingStatus, ENFORCED_THRESHOLDS,
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use spreadforge_accounts::{Account, BalanceSource};
use spreadforge_orchestrator::{FeedStatusSnapshot, OrchestratorStatsSnapshot};
use spreadforge_risk::RiskLimits;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub struct KillSwitchInfo {
    pub trigger: String,
    pub tripped_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct AccountSnapshot {
    pub account: Account,
    /// Where the balance figures below come from. `UNAVAILABLE` (LIVE
    /// accounts - no exchange balance sync exists) means they are not real
    /// balances and must not be presented as such.
    pub balance_source: BalanceSource,
    pub cash_balance: Decimal,
    /// `cash_balance + position_value + unrealized_pnl`.
    pub equity: Decimal,
    /// Booked value of held positions: locked settlement value of completed
    /// sets; residual one-sided exposure is booked at zero.
    pub position_value: Decimal,
    /// Realized P&L for the current UTC day (zero once the day rolls).
    pub realized_pnl_today: Decimal,
    pub realized_pnl_total: Decimal,
    pub fees_paid: Decimal,
    /// Always zero: positions are not marked to live prices.
    pub unrealized_pnl: Decimal,
    pub positions: HashMap<String, Decimal>,
    pub concurrent_trades: u32,
    pub open_orders: u32,
    pub total_unhedged_notional: Decimal,
    /// The risk module's own daily P&L (what the daily loss limit checks).
    pub daily_net_pnl: Decimal,
    pub kill_switch_global_tripped: bool,
    pub kill_switch: Option<KillSwitchInfo>,
    /// This account's own risk limits (not the platform ceiling).
    pub risk_limits: RiskLimits,
    /// `Some` once `AccountSetCredentials` has succeeded - only ever the
    /// masked identifier, never ciphertext, never plaintext.
    pub credentials_masked: Option<spreadforge_accounts::AccountCredentialsMasked>,
}

/// Live counters from the embedded orchestrator loop.
#[derive(Debug, Clone, Serialize)]
pub struct OrchestratorSnapshot {
    /// Started with `--relationships-file`. When false every counter below
    /// is zero because nothing is running - not because nothing happened.
    pub configured: bool,
    pub execute_enabled: bool,
    #[serde(flatten)]
    pub stats: OrchestratorStatsSnapshot,
}

/// Everything about system health a dashboard needs to decide whether the
/// numbers it shows can be trusted. Also pushed periodically on the event
/// stream as `Event::SystemStatus`.
#[derive(Debug, Clone, Serialize)]
pub struct SystemStatus {
    pub server_time: DateTime<Utc>,
    pub bridge_started_at: DateTime<Utc>,
    pub trading_status: TradingStatus,
    pub execute_enabled: bool,
    pub live_mode_unlocked: bool,
    pub global_kill_switch: Option<GlobalKillSwitchState>,
    pub orchestrator: OrchestratorSnapshot,
    /// `None` when no orchestrator (and so no market-data feed) is running.
    pub feed: Option<FeedStatusSnapshot>,
    pub persistence: PersistenceStatusSnapshot,
    pub credential_storage_available: bool,
    pub event_subscribers: usize,
    pub command_version: u64,
}

#[derive(Debug, Serialize)]
pub struct StateSnapshot {
    pub trading_status: TradingStatus,
    pub strategy_thresholds: StrategyThresholds,
    /// Which `strategy_thresholds` fields the running loop enforces.
    pub enforced_thresholds: Vec<&'static str>,
    pub live_mode_unlocked: bool,
    pub command_version: u64,
    pub accounts: Vec<AccountSnapshot>,
    pub orchestrator: OrchestratorSnapshot,
    pub system: SystemStatus,
}

pub fn build_system_status(state: &BridgeState) -> SystemStatus {
    let configured = state.orchestrator_configured.load(Ordering::SeqCst);
    let execute_enabled = state.execute_enabled.load(Ordering::SeqCst);
    let orchestrator = OrchestratorSnapshot {
        configured,
        execute_enabled,
        stats: state.orchestrator_stats.snapshot(),
    };
    SystemStatus {
        server_time: Utc::now(),
        bridge_started_at: state.started_at,
        trading_status: *state.trading_status.lock().unwrap(),
        execute_enabled,
        live_mode_unlocked: state.live_mode_unlocked,
        global_kill_switch: state.global_kill.lock().unwrap().clone(),
        orchestrator,
        feed: configured.then(|| state.feed_status.snapshot()),
        persistence: state.persistence.snapshot(state.audit_pool.is_some()),
        credential_storage_available: state.secrets.is_some() && state.audit_pool.is_some(),
        event_subscribers: state.bus.subscriber_count(),
        command_version: state.current_command_version(),
    }
}

pub fn build_snapshot(state: &Arc<BridgeState>) -> StateSnapshot {
    let now = Utc::now();
    let registry = state.registry.lock().unwrap();
    let mut accounts: Vec<AccountSnapshot> = registry
        .all()
        .map(|ctx| AccountSnapshot {
            account: ctx.account.clone(),
            balance_source: ctx.balance_source(),
            cash_balance: ctx.balances.cash_balance,
            equity: ctx.balances.equity(),
            position_value: ctx.balances.position_value,
            realized_pnl_today: ctx.balances.realized_pnl_today_at(now),
            realized_pnl_total: ctx.balances.realized_pnl_total,
            fees_paid: ctx.balances.fees_paid,
            unrealized_pnl: ctx.balances.unrealized_pnl,
            positions: ctx
                .balances
                .positions
                .iter()
                .map(|(token_id, size)| (token_id.to_string(), *size))
                .collect(),
            concurrent_trades: ctx.risk_state.concurrent_trades(),
            open_orders: ctx.risk_state.open_orders(),
            total_unhedged_notional: ctx.risk_state.total_unhedged_notional(),
            daily_net_pnl: ctx.risk_state.daily_net_pnl(now),
            kill_switch_global_tripped: ctx.kill_switch.is_globally_tripped(),
            kill_switch: ctx
                .kill_switch
                .global_trip()
                .map(|(trigger, at)| KillSwitchInfo {
                    trigger: format!("{trigger:?}"),
                    tripped_at: at.inner(),
                }),
            risk_limits: ctx.risk_limits.clone(),
            credentials_masked: ctx.credentials_masked.clone(),
        })
        .collect();
    drop(registry);
    // Stable order (HashMap iteration isn't) so clients don't see accounts
    // shuffle between snapshots.
    accounts.sort_by(|a, b| {
        a.account
            .created_at
            .cmp(&b.account.created_at)
            .then(a.account.id.cmp(&b.account.id))
    });

    let system = build_system_status(state);
    StateSnapshot {
        trading_status: system.trading_status,
        strategy_thresholds: state.strategy_thresholds.lock().unwrap().clone(),
        enforced_thresholds: ENFORCED_THRESHOLDS.to_vec(),
        live_mode_unlocked: state.live_mode_unlocked,
        command_version: system.command_version,
        accounts,
        orchestrator: system.orchestrator.clone(),
        system,
    }
}

/// One token's top of book, for `GET /books`.
#[derive(Debug, Serialize)]
pub struct BookTop {
    pub token_id: String,
    pub best_bid: Option<String>,
    pub best_bid_size: Option<String>,
    pub best_ask: Option<String>,
    pub best_ask_size: Option<String>,
    pub bid_levels: usize,
    pub ask_levels: usize,
    pub tick_size: String,
    pub min_order_size: String,
    /// Best bid >= best ask: the book is internally inconsistent.
    pub crossed: bool,
    pub last_update: DateTime<Utc>,
    pub age_ms: i64,
}

pub async fn build_books(state: &BridgeState) -> Vec<BookTop> {
    let now = Utc::now();
    let store = state.book_store.read().await;
    let mut out: Vec<BookTop> = store
        .tokens()
        .filter_map(|t| store.get(t))
        .map(|book| {
            let bid = book.best_bid();
            let ask = book.best_ask();
            BookTop {
                token_id: book.token_id.to_string(),
                best_bid: bid.map(|(p, _)| p.to_string()),
                best_bid_size: bid.map(|(_, s)| s.to_string()),
                best_ask: ask.map(|(p, _)| p.to_string()),
                best_ask_size: ask.map(|(_, s)| s.to_string()),
                bid_levels: book.bids.len(),
                ask_levels: book.asks.len(),
                tick_size: book.tick_size.to_string(),
                min_order_size: book.min_order_size.to_string(),
                crossed: matches!((bid, ask), (Some((b, _)), Some((a, _))) if b >= a),
                last_update: book.last_update.inner(),
                age_ms: (now - book.last_update.inner()).num_milliseconds(),
            }
        })
        .collect();
    out.sort_by(|a, b| a.token_id.cmp(&b.token_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlatformCeilings;
    use rust_decimal_macros::dec;
    use spreadforge_accounts::{AccountContext, AccountMode};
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

    #[test]
    fn snapshot_contains_no_credential_fields_and_reflects_account_state() {
        let state = Arc::new(BridgeState::new(EventBus::default(), ceilings(), false));
        let account = Account {
            id: spreadforge_events::AccountId::new_v4(),
            label: "desk-1".into(),
            mode: AccountMode::Paper,
            enabled: true,
            capital_allocation: dec!(10000),
            created_at: Utc::now(),
        };
        let id = account.id;
        state
            .registry
            .lock()
            .unwrap()
            .add(AccountContext::new(
                account,
                ceilings().account_limits,
                Utc::now(),
            ))
            .unwrap();
        state
            .registry
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .balances
            .cash_balance = dec!(500);

        let snapshot = build_snapshot(&state);
        assert_eq!(snapshot.accounts.len(), 1);
        assert_eq!(snapshot.accounts[0].cash_balance, dec!(500));
        assert!(!snapshot.accounts[0].kill_switch_global_tripped);

        let json = serde_json::to_string(&snapshot).unwrap();
        for forbidden in [
            "api_key",
            "api_secret",
            "api_passphrase",
            "ciphertext",
            "nonce",
        ] {
            assert!(
                !json.contains(forbidden),
                "snapshot JSON must never contain {forbidden}"
            );
        }
    }

    #[test]
    fn snapshot_carries_each_accounts_own_risk_limits() {
        let state = Arc::new(BridgeState::new(EventBus::default(), ceilings(), false));
        let account = Account {
            id: spreadforge_events::AccountId::new_v4(),
            label: "desk-1".into(),
            mode: AccountMode::Paper,
            enabled: true,
            capital_allocation: dec!(10000),
            created_at: Utc::now(),
        };
        state
            .registry
            .lock()
            .unwrap()
            .add(AccountContext::new(
                account,
                ceilings().account_limits,
                Utc::now(),
            ))
            .unwrap();

        let snapshot = build_snapshot(&state);
        assert_eq!(
            snapshot.accounts[0].risk_limits.daily_loss_limit,
            dec!(2000)
        );
    }

    #[test]
    fn command_version_in_snapshot_matches_applied_commands() {
        let state = Arc::new(BridgeState::new(EventBus::default(), ceilings(), false));
        assert_eq!(build_snapshot(&state).command_version, 0);
        state.next_command_version();
        state.next_command_version();
        assert_eq!(build_snapshot(&state).command_version, 2);
    }
}
