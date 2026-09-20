//! `GET /state`: a full, secrets-free snapshot of current bridge state for
//! a dashboard client's first paint. Live state push has two halves - this
//! is the "fetch once" half; `GET /ws/events` (server.rs) is the "then
//! subscribe to deltas, never poll" half. Builds only from the public
//! accessors `spreadforge_accounts`/`spreadforge_risk` already expose, so
//! there is no second read of restricted internals and nothing here can
//! desync from what those crates consider the truth.

use crate::state::{BridgeState, StrategyThresholds, TradingStatus};
use chrono::Utc;
use rust_decimal::Decimal;
use serde::Serialize;
use spreadforge_accounts::Account;
use spreadforge_risk::RiskLimits;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub struct AccountSnapshot {
    pub account: Account,
    pub cash_balance: Decimal,
    pub equity: Decimal,
    pub realized_pnl_today: Decimal,
    pub unrealized_pnl: Decimal,
    pub positions: HashMap<String, Decimal>,
    pub concurrent_trades: u32,
    pub open_orders: u32,
    pub total_unhedged_notional: Decimal,
    pub daily_net_pnl: Decimal,
    pub kill_switch_global_tripped: bool,
    /// This account's own risk limits (not the platform ceiling) - included
    /// so a dashboard client can compute "N% of limit" alerts itself
    /// without a second source of truth for what the limit is.
    pub risk_limits: RiskLimits,
    /// `Some` once `AccountSetCredentials` has succeeded for this account -
    /// only ever the masked identifier (see `spreadforge_accounts::secrets
    /// ::mask_secret`), never ciphertext, never plaintext.
    pub credentials_masked: Option<spreadforge_accounts::AccountCredentialsMasked>,
}

/// Live counters from the embedded orchestrator loop (see
/// `spreadforge_orchestrator::OrchestratorStats`) - stays at its all-zero,
/// `running: false` default when `dashboard-bridge` was started without
/// `--relationships-file`, so a dashboard client can tell "no orchestrator
/// configured" apart from "configured but currently idle."
#[derive(Debug, Serialize)]
pub struct OrchestratorSnapshot {
    pub running: bool,
    pub execute_enabled: bool,
    pub feed_events_processed: u64,
    pub opportunities_found: u64,
    pub trades_complete: u64,
    pub trades_unwound: u64,
    pub trades_unwind_failed: u64,
    pub total_realized_pnl: Decimal,
}

#[derive(Debug, Serialize)]
pub struct StateSnapshot {
    pub trading_status: TradingStatus,
    pub strategy_thresholds: StrategyThresholds,
    pub live_mode_unlocked: bool,
    pub command_version: u64,
    pub accounts: Vec<AccountSnapshot>,
    pub orchestrator: OrchestratorSnapshot,
}

pub fn build_snapshot(state: &Arc<BridgeState>) -> StateSnapshot {
    let now = Utc::now();
    let registry = state.registry.lock().unwrap();
    let accounts = registry
        .all()
        .map(|ctx| AccountSnapshot {
            account: ctx.account.clone(),
            cash_balance: ctx.balances.cash_balance,
            equity: ctx.balances.equity(),
            realized_pnl_today: ctx.balances.realized_pnl_today,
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
            risk_limits: ctx.risk_limits.clone(),
            credentials_masked: ctx.credentials_masked.clone(),
        })
        .collect();
    drop(registry);

    let stats = &state.orchestrator_stats;
    let orchestrator = OrchestratorSnapshot {
        running: stats.running.load(Ordering::SeqCst),
        execute_enabled: state.execute_enabled.load(Ordering::SeqCst),
        feed_events_processed: stats.feed_events_processed.load(Ordering::Relaxed),
        opportunities_found: stats.opportunities_found.load(Ordering::Relaxed),
        trades_complete: stats.trades_complete.load(Ordering::Relaxed),
        trades_unwound: stats.trades_unwound.load(Ordering::Relaxed),
        trades_unwind_failed: stats.trades_unwind_failed.load(Ordering::Relaxed),
        total_realized_pnl: stats.total_realized_pnl(),
    };

    StateSnapshot {
        trading_status: *state.trading_status.lock().unwrap(),
        strategy_thresholds: state.strategy_thresholds.lock().unwrap().clone(),
        live_mode_unlocked: state.live_mode_unlocked,
        command_version: state.current_command_version(),
        accounts,
        orchestrator,
    }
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
