//! `DashboardCommand` + `validate_and_apply`: the one and only path any
//! dashboard-originated change can take. The axum `/command` handler calls
//! this; tests call this directly; nothing else in this crate mutates
//! `AccountRegistry`, `TradingStatus`, or `StrategyThresholds`. Every
//! call - accepted or rejected - is meant to be logged by the caller with
//! actor, timestamp, and command version (see `server.rs`), so this
//! function itself stays focused on validation and atomic application.

use crate::state::{BridgeState, StrategyThresholds, TradingStatus};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use spreadforge_accounts::{
    allocate_to_accounts, Account, AccountAllocationInput, AccountContext, AccountError,
    AccountMode, AllocationMode,
};
use spreadforge_events::{AccountId, Event};
use spreadforge_risk::{reset_global_emit, trip_emit, KillSwitchTrigger, RiskLimits};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DashboardCommand {
    Start,
    Pause,
    StopNew,
    Cancel {
        trade_id: Option<uuid::Uuid>,
    },
    EmergencyHedge {
        trade_id: uuid::Uuid,
    },
    EmergencyUnwind {
        trade_id: uuid::Uuid,
    },
    GlobalKillSwitch {
        reason: String,
    },
    GlobalKillSwitchReset {
        reason: String,
    },

    AccountCreate {
        label: String,
        mode: AccountMode,
        capital_allocation: Decimal,
    },
    AccountEnable {
        account_id: AccountId,
    },
    AccountDisable {
        account_id: AccountId,
    },
    AccountSetMode {
        account_id: AccountId,
        mode: AccountMode,
    },
    AccountSetLimits {
        account_id: AccountId,
        limits: RiskLimits,
    },
    AccountKillSwitchReset {
        account_id: AccountId,
        reason: String,
    },

    AllocateCapitalManual {
        total_capital: Decimal,
        allocations: HashMap<AccountId, Decimal>,
    },
    AllocateCapitalAutomatic {
        total_capital: Decimal,
    },

    StrategySetThresholds(StrategyThresholds),
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandOutcome {
    pub accepted: bool,
    pub reason: Option<String>,
    /// Command-specific return data, e.g. the newly created account's id
    /// for `AccountCreate` - so a caller has something to reference the
    /// result by without a second round trip.
    pub account_id: Option<AccountId>,
}

impl CommandOutcome {
    fn ok() -> Self {
        Self {
            accepted: true,
            reason: None,
            account_id: None,
        }
    }
    fn ok_with_account(account_id: AccountId) -> Self {
        Self {
            accepted: true,
            reason: None,
            account_id: Some(account_id),
        }
    }
    fn rejected(reason: impl Into<String>) -> Self {
        Self {
            accepted: false,
            reason: Some(reason.into()),
            account_id: None,
        }
    }
}

const OPERATOR_ATTRIBUTION_TRIGGER_CONTEXT: &str = "dashboard-issued";

/// Validates `command` against schema (already enforced by `serde`
/// deserialization before this is ever called) and against
/// `state.ceilings`, then applies it atomically if it passes. Never
/// partially applies a multi-account command: `AllocateCapital*` computes
/// the full allocation map before writing anything, so a rejection never
/// leaves some accounts updated and others not.
pub fn validate_and_apply(
    command: &DashboardCommand,
    state: &BridgeState,
    actor: &str,
) -> CommandOutcome {
    let bus = &state.bus;
    match command {
        DashboardCommand::Start => {
            *state.trading_status.lock().unwrap() = TradingStatus::Running;
            CommandOutcome::ok()
        }
        DashboardCommand::Pause => {
            *state.trading_status.lock().unwrap() = TradingStatus::Paused;
            CommandOutcome::ok()
        }
        DashboardCommand::StopNew => {
            *state.trading_status.lock().unwrap() = TradingStatus::StoppedNew;
            CommandOutcome::ok()
        }
        // Cancel/EmergencyHedge/EmergencyUnwind target a specific in-flight
        // trade. There is no running orchestration loop yet to hold live
        // trade state (bin/hotpath's pipeline wiring is out of scope per
        // the base project's Phase 10 notes) - accepted and published as a
        // signal any future orchestrator can act on, not silently faked as
        // "executed."
        DashboardCommand::Cancel { trade_id } => {
            bus.publish(Event::KillSwitchTriggered {
                account_id: None,
                token_id: None,
                trigger: format!("cancel_requested:{trade_id:?}"),
                scope: "signal".into(),
                at: now(),
            });
            CommandOutcome::ok()
        }
        DashboardCommand::EmergencyHedge { trade_id } => {
            bus.publish(Event::KillSwitchTriggered {
                account_id: None,
                token_id: None,
                trigger: format!("emergency_hedge_requested:{trade_id}"),
                scope: "signal".into(),
                at: now(),
            });
            CommandOutcome::ok()
        }
        DashboardCommand::EmergencyUnwind { trade_id } => {
            bus.publish(Event::KillSwitchTriggered {
                account_id: None,
                token_id: None,
                trigger: format!("emergency_unwind_requested:{trade_id}"),
                scope: "signal".into(),
                at: now(),
            });
            CommandOutcome::ok()
        }
        DashboardCommand::GlobalKillSwitch { reason } => {
            trip_every_account(state, reason, actor);
            CommandOutcome::ok()
        }
        DashboardCommand::GlobalKillSwitchReset { reason } => {
            reset_every_account(state, reason, actor);
            CommandOutcome::ok()
        }

        DashboardCommand::AccountCreate {
            label,
            mode,
            capital_allocation,
        } => create_account(state, label, *mode, *capital_allocation, actor),
        DashboardCommand::AccountEnable { account_id } => set_enabled(state, *account_id, true),
        DashboardCommand::AccountDisable { account_id } => set_enabled(state, *account_id, false),
        DashboardCommand::AccountSetMode { account_id, mode } => {
            set_mode(state, *account_id, *mode)
        }
        DashboardCommand::AccountSetLimits { account_id, limits } => {
            set_limits(state, *account_id, limits)
        }
        DashboardCommand::AccountKillSwitchReset { account_id, reason } => {
            reset_one_account(state, *account_id, reason, actor)
        }

        DashboardCommand::AllocateCapitalManual {
            total_capital,
            allocations,
        } => apply_allocation(
            state,
            *total_capital,
            AllocationMode::Manual(allocations.clone()),
        ),
        DashboardCommand::AllocateCapitalAutomatic { total_capital } => {
            apply_allocation(state, *total_capital, AllocationMode::Automatic)
        }

        DashboardCommand::StrategySetThresholds(thresholds) => {
            set_strategy_thresholds(state, thresholds)
        }
    }
}

fn now() -> chrono::DateTime<chrono::Utc> {
    spreadforge_common::FeedTimestamp::now().inner()
}

fn create_account(
    state: &BridgeState,
    label: &str,
    mode: AccountMode,
    capital_allocation: Decimal,
    _actor: &str,
) -> CommandOutcome {
    if capital_allocation < Decimal::ZERO {
        return CommandOutcome::rejected("capital_allocation must be >= 0");
    }
    let new_id = AccountId::new_v4();
    let account = Account {
        id: new_id,
        label: label.to_string(),
        mode,
        enabled: true,
        capital_allocation,
        created_at: now(),
    };
    let ctx = AccountContext::new(account, state.ceilings.account_limits.clone(), now());
    let mut registry = state.registry.lock().unwrap();
    match registry.add(ctx) {
        Ok(()) => CommandOutcome::ok_with_account(new_id),
        Err(AccountError::AlreadyExists(id)) => {
            CommandOutcome::rejected(format!("account {id} already exists"))
        }
        Err(e) => CommandOutcome::rejected(e.to_string()),
    }
}

fn set_enabled(state: &BridgeState, account_id: AccountId, enabled: bool) -> CommandOutcome {
    let mut registry = state.registry.lock().unwrap();
    match registry.get_mut(&account_id) {
        Some(ctx) => {
            ctx.account.enabled = enabled;
            CommandOutcome::ok()
        }
        None => CommandOutcome::rejected(format!("account {account_id} not found")),
    }
}

fn set_mode(state: &BridgeState, account_id: AccountId, mode: AccountMode) -> CommandOutcome {
    if mode == AccountMode::Live && !state.live_mode_unlocked {
        // Reuses the same gate Phase 10 built for process-level LIVE
        // startup (--confirm-live + a signed risk-limits file) rather than
        // inventing a second notion of "is LIVE allowed" - this bridge
        // process itself must have been started with that gate satisfied
        // before any account can be switched to LIVE.
        return CommandOutcome::rejected(
            "LIVE mode is locked: this bridge was not started with --confirm-live and a signed risk-limits file",
        );
    }
    let mut registry = state.registry.lock().unwrap();
    match registry.get_mut(&account_id) {
        Some(ctx) => {
            ctx.account.mode = mode;
            CommandOutcome::ok()
        }
        None => CommandOutcome::rejected(format!("account {account_id} not found")),
    }
}

/// The concrete "exceeds a hard risk limit" rejection path: every field of
/// the requested `limits` must be <= the platform ceiling's corresponding
/// field. Reused, not reimplemented - this compares against
/// `spreadforge_risk::RiskLimits` values, the same type/semantics
/// `risk::pre_trade_check` itself enforces.
fn set_limits(
    state: &BridgeState,
    account_id: AccountId,
    requested: &RiskLimits,
) -> CommandOutcome {
    let ceiling = &state.ceilings.account_limits;
    if requested.max_order_size > ceiling.max_order_size {
        return CommandOutcome::rejected(format!(
            "max_order_size {} exceeds platform ceiling {}",
            requested.max_order_size, ceiling.max_order_size
        ));
    }
    if requested.max_per_market_exposure > ceiling.max_per_market_exposure {
        return CommandOutcome::rejected(format!(
            "max_per_market_exposure {} exceeds platform ceiling {}",
            requested.max_per_market_exposure, ceiling.max_per_market_exposure
        ));
    }
    if requested.max_per_event_exposure > ceiling.max_per_event_exposure {
        return CommandOutcome::rejected(format!(
            "max_per_event_exposure {} exceeds platform ceiling {}",
            requested.max_per_event_exposure, ceiling.max_per_event_exposure
        ));
    }
    if requested.max_unhedged_notional > ceiling.max_unhedged_notional {
        return CommandOutcome::rejected(format!(
            "max_unhedged_notional {} exceeds platform ceiling {}",
            requested.max_unhedged_notional, ceiling.max_unhedged_notional
        ));
    }
    if requested.max_concurrent_arb_trades > ceiling.max_concurrent_arb_trades {
        return CommandOutcome::rejected(format!(
            "max_concurrent_arb_trades {} exceeds platform ceiling {}",
            requested.max_concurrent_arb_trades, ceiling.max_concurrent_arb_trades
        ));
    }
    if requested.max_open_orders > ceiling.max_open_orders {
        return CommandOutcome::rejected(format!(
            "max_open_orders {} exceeds platform ceiling {}",
            requested.max_open_orders, ceiling.max_open_orders
        ));
    }
    if requested.daily_loss_limit > ceiling.daily_loss_limit {
        return CommandOutcome::rejected(format!(
            "daily_loss_limit {} exceeds platform ceiling {}",
            requested.daily_loss_limit, ceiling.daily_loss_limit
        ));
    }

    let mut registry = state.registry.lock().unwrap();
    match registry.get_mut(&account_id) {
        Some(ctx) => {
            ctx.risk_limits = requested.clone();
            CommandOutcome::ok()
        }
        None => CommandOutcome::rejected(format!("account {account_id} not found")),
    }
}

fn reset_one_account(
    state: &BridgeState,
    account_id: AccountId,
    reason: &str,
    actor: &str,
) -> CommandOutcome {
    let mut registry = state.registry.lock().unwrap();
    match registry.get_mut(&account_id) {
        Some(ctx) => {
            reset_global_emit(
                &mut ctx.kill_switch,
                actor,
                reason,
                Some(account_id),
                &state.bus,
            );
            CommandOutcome::ok()
        }
        None => CommandOutcome::rejected(format!("account {account_id} not found")),
    }
}

fn trip_every_account(state: &BridgeState, reason: &str, actor: &str) {
    let mut registry = state.registry.lock().unwrap();
    // AccountRegistry doesn't expose values_mut() directly (its public API
    // is deliberately narrow - get/get_mut/add/remove/all), so a global
    // sweep goes one lookup at a time by id, each borrow ending before the
    // next iteration starts.
    let ids: Vec<AccountId> = registry.all().map(|c| c.account.id).collect();
    for id in ids {
        if let Some(ctx) = registry.get_mut(&id) {
            trip_emit(
                &mut ctx.kill_switch,
                KillSwitchTrigger::ApiFailure {
                    context: format!("{OPERATOR_ATTRIBUTION_TRIGGER_CONTEXT} by {actor}: {reason}"),
                },
                spreadforge_common::FeedTimestamp::now(),
                Some(id),
                &state.bus,
            );
        }
    }
}

fn reset_every_account(state: &BridgeState, reason: &str, actor: &str) {
    let mut registry = state.registry.lock().unwrap();
    let ids: Vec<AccountId> = registry.all().map(|c| c.account.id).collect();
    for id in ids {
        if let Some(ctx) = registry.get_mut(&id) {
            reset_global_emit(&mut ctx.kill_switch, actor, reason, Some(id), &state.bus);
        }
    }
}

fn apply_allocation(
    state: &BridgeState,
    total_capital: Decimal,
    mode: AllocationMode,
) -> CommandOutcome {
    let registry = state.registry.lock().unwrap();
    let inputs: Vec<AccountAllocationInput> = registry
        .all()
        .map(|ctx| AccountAllocationInput {
            account_id: ctx.account.id,
            enabled: ctx.account.enabled,
            current_balance: ctx.balances.cash_balance,
            risk_limits: ctx.risk_limits.clone(),
        })
        .collect();
    drop(registry);

    match allocate_to_accounts(total_capital, &inputs, &mode) {
        Ok(allocations) => {
            let mut registry = state.registry.lock().unwrap();
            for (account_id, amount) in &allocations {
                if let Some(ctx) = registry.get_mut(account_id) {
                    ctx.account.capital_allocation = *amount;
                }
            }
            CommandOutcome::ok()
        }
        Err(e) => CommandOutcome::rejected(e.to_string()),
    }
}

fn set_strategy_thresholds(state: &BridgeState, requested: &StrategyThresholds) -> CommandOutcome {
    if requested.max_slippage_bps > state.ceilings.max_slippage_bps {
        return CommandOutcome::rejected(format!(
            "max_slippage_bps {} exceeds platform ceiling {}",
            requested.max_slippage_bps, state.ceilings.max_slippage_bps
        ));
    }
    if requested.max_participation_pct > state.ceilings.max_participation_pct {
        return CommandOutcome::rejected(format!(
            "max_participation_pct {} exceeds platform ceiling {}",
            requested.max_participation_pct, state.ceilings.max_participation_pct
        ));
    }
    if requested.min_net_edge < Decimal::ZERO
        || requested.min_ev < Decimal::ZERO
        || requested.min_fill_probability < Decimal::ZERO
        || requested.min_fill_probability > Decimal::ONE
    {
        return CommandOutcome::rejected(
            "min_net_edge/min_ev must be >= 0 and min_fill_probability must be in [0, 1]",
        );
    }
    *state.strategy_thresholds.lock().unwrap() = requested.clone();
    CommandOutcome::ok()
}
