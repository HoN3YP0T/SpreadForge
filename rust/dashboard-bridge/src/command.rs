//! `DashboardCommand` + `validate_and_apply`: the one and only path any
//! dashboard-originated change can take. The axum `/command` handler calls
//! this; tests call this directly; nothing else in this crate mutates
//! `AccountRegistry`, `TradingStatus`, or `StrategyThresholds`. Every
//! call - accepted or rejected - is meant to be logged by the caller with
//! actor, timestamp, and command version (see `server.rs`), so this
//! function itself stays focused on validation and atomic application.

use crate::state::{BridgeState, GlobalKillSwitchState, StrategyThresholds, TradingStatus};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use spreadforge_accounts::{
    allocate_to_accounts, Account, AccountAllocationInput, AccountContext, AccountError,
    AccountMode, AllocationMode,
};
use spreadforge_events::AccountId;
use spreadforge_risk::{reset_global_emit, trip_emit, KillSwitchTrigger, RiskLimits};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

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
    /// The one deliberate plaintext entry point in this whole enum - see
    /// `credentials.rs`. Never handled by `validate_and_apply` (that
    /// mutation needs an async Postgres write, which `validate_and_apply`
    /// deliberately stays free of - see `server.rs::command_handler`'s
    /// special-cased dispatch) and never passed to `spawn_audit_write`
    /// without going through `redact_for_audit()` first.
    AccountSetCredentials {
        account_id: AccountId,
        api_key: String,
        api_secret: String,
        api_passphrase: String,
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

impl DashboardCommand {
    /// Stable name for audit rows (`dashboard_commands.command_type`) -
    /// kept separate from `serde`'s `"type"` tag so a wire-format rename
    /// doesn't silently change what's already been written to Postgres.
    pub fn type_name(&self) -> &'static str {
        match self {
            DashboardCommand::Start => "Start",
            DashboardCommand::Pause => "Pause",
            DashboardCommand::StopNew => "StopNew",
            DashboardCommand::Cancel { .. } => "Cancel",
            DashboardCommand::EmergencyHedge { .. } => "EmergencyHedge",
            DashboardCommand::EmergencyUnwind { .. } => "EmergencyUnwind",
            DashboardCommand::GlobalKillSwitch { .. } => "GlobalKillSwitch",
            DashboardCommand::GlobalKillSwitchReset { .. } => "GlobalKillSwitchReset",
            DashboardCommand::AccountCreate { .. } => "AccountCreate",
            DashboardCommand::AccountEnable { .. } => "AccountEnable",
            DashboardCommand::AccountDisable { .. } => "AccountDisable",
            DashboardCommand::AccountSetMode { .. } => "AccountSetMode",
            DashboardCommand::AccountSetLimits { .. } => "AccountSetLimits",
            DashboardCommand::AccountKillSwitchReset { .. } => "AccountKillSwitchReset",
            DashboardCommand::AccountSetCredentials { .. } => "AccountSetCredentials",
            DashboardCommand::AllocateCapitalManual { .. } => "AllocateCapitalManual",
            DashboardCommand::AllocateCapitalAutomatic { .. } => "AllocateCapitalAutomatic",
            DashboardCommand::StrategySetThresholds(_) => "StrategySetThresholds",
        }
    }

    /// True for commands that can change an `Account`'s `label`/`mode`/
    /// `enabled`/`capital_allocation` - the fields `audit.rs::
    /// mirror_accounts` writes through to Postgres. Deliberately narrower
    /// than "touches the registry at all": `AccountSetLimits` and
    /// `AccountKillSwitchReset` mutate `AccountContext` too, but neither
    /// touches a field the `accounts` table has a column for.
    pub fn mutates_account_registry(&self) -> bool {
        matches!(
            self,
            DashboardCommand::AccountCreate { .. }
                | DashboardCommand::AccountEnable { .. }
                | DashboardCommand::AccountDisable { .. }
                | DashboardCommand::AccountSetMode { .. }
                | DashboardCommand::AllocateCapitalManual { .. }
                | DashboardCommand::AllocateCapitalAutomatic { .. }
        )
    }

    /// True for commands that can change an account's `risk_limits` - the
    /// complement `mutates_account_registry` deliberately excludes
    /// (`AccountSetLimits` isn't an `accounts` table column). `AccountCreate`
    /// is included too since a brand new account's initial limits also need
    /// a row to exist, not just its `accounts` row.
    pub fn mutates_account_risk_limits(&self) -> bool {
        matches!(
            self,
            DashboardCommand::AccountCreate { .. } | DashboardCommand::AccountSetLimits { .. }
        )
    }

    /// The `account_id` this command names, if any - *not* proof that
    /// account exists. The audit writer only trusts this once paired with
    /// an accepted outcome (see `server.rs::audit_account_id`), since a
    /// rejected "account not found" command still names an id here.
    pub fn named_account_id(&self) -> Option<AccountId> {
        match self {
            DashboardCommand::AccountEnable { account_id }
            | DashboardCommand::AccountDisable { account_id }
            | DashboardCommand::AccountSetMode { account_id, .. }
            | DashboardCommand::AccountSetLimits { account_id, .. }
            | DashboardCommand::AccountKillSwitchReset { account_id, .. }
            | DashboardCommand::AccountSetCredentials { account_id, .. } => Some(*account_id),
            _ => None,
        }
    }

    /// The only safe form of this command to ever pass to
    /// `spawn_audit_write` - `dashboard_commands.payload` is a durable,
    /// readable-later JSONB column, not a secret store. Every variant but
    /// `AccountSetCredentials` carries nothing sensitive and clones
    /// through unchanged; that one variant's three plaintext fields are
    /// replaced with a fixed placeholder before it's ever serialized.
    pub fn redact_for_audit(&self) -> DashboardCommand {
        match self {
            DashboardCommand::AccountSetCredentials { account_id, .. } => {
                DashboardCommand::AccountSetCredentials {
                    account_id: *account_id,
                    api_key: "<redacted>".into(),
                    api_secret: "<redacted>".into(),
                    api_passphrase: "<redacted>".into(),
                }
            }
            other => other.clone(),
        }
    }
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
    pub(crate) fn ok() -> Self {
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
    pub(crate) fn rejected(reason: impl Into<String>) -> Self {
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
    match command {
        DashboardCommand::Start => {
            if let Some(kill) = state.global_kill.lock().unwrap().as_ref() {
                return CommandOutcome::rejected(format!(
                    "global kill switch is tripped ({} by {} at {}) - send GlobalKillSwitchReset \
                     before starting",
                    kill.reason,
                    kill.actor,
                    kill.tripped_at.to_rfc3339()
                ));
            }
            *state.trading_status.lock().unwrap() = TradingStatus::Running;
            state.execute_enabled.store(true, Ordering::SeqCst);
            CommandOutcome::ok()
        }
        DashboardCommand::Pause => {
            *state.trading_status.lock().unwrap() = TradingStatus::Paused;
            state.execute_enabled.store(false, Ordering::SeqCst);
            CommandOutcome::ok()
        }
        // Every trade this bridge can run is a single synchronous FOK
        // sequence (see spreadforge_orchestrator's module doc comment) -
        // there is no notion of "existing trades may still finish" that
        // would distinguish StopNew from Pause here, so both simply flip
        // the same execute_enabled flag off.
        DashboardCommand::StopNew => {
            *state.trading_status.lock().unwrap() = TradingStatus::StoppedNew;
            state.execute_enabled.store(false, Ordering::SeqCst);
            CommandOutcome::ok()
        }
        // Cancel/EmergencyHedge/EmergencyUnwind target a specific in-flight
        // trade, but every trade the embedded orchestrator runs resolves
        // (filled, rejected, or unwound) synchronously within one pass -
        // there is never a resting order or open leg to act on. These used
        // to be *accepted* and republished as a "signal" that nothing
        // consumed, which told the operator an action happened when none
        // did. They are now refused with the reason.
        DashboardCommand::Cancel { trade_id } => CommandOutcome::rejected(no_in_flight_trade(
            "Cancel",
            trade_id.map(|t| t.to_string()),
        )),
        DashboardCommand::EmergencyHedge { trade_id } => CommandOutcome::rejected(
            no_in_flight_trade("EmergencyHedge", Some(trade_id.to_string())),
        ),
        DashboardCommand::EmergencyUnwind { trade_id } => CommandOutcome::rejected(
            no_in_flight_trade("EmergencyUnwind", Some(trade_id.to_string())),
        ),
        DashboardCommand::GlobalKillSwitch { reason } => {
            if let Err(e) = validate_text("reason", reason, MAX_REASON_LEN) {
                return CommandOutcome::rejected(e);
            }
            trip_every_account(state, reason.trim(), actor);
            CommandOutcome::ok()
        }
        DashboardCommand::GlobalKillSwitchReset { reason } => {
            if let Err(e) = validate_text("reason", reason, MAX_REASON_LEN) {
                return CommandOutcome::rejected(e);
            }
            reset_every_account(state, reason.trim(), actor);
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
        // Deliberately never handled here: persisting credentials needs an
        // async Postgres write (encryption itself is sync, but this
        // command isn't durable - and thus not meaningfully "set" - unless
        // it actually reaches account_credentials), which this function
        // can't do since every other command applies synchronously.
        // server.rs::command_handler special-cases this variant to call
        // credentials::apply_account_set_credentials instead, before this
        // function is ever reached. This arm exists only so the match
        // stays exhaustive if something else ever calls validate_and_apply
        // directly with this variant.
        DashboardCommand::AccountSetCredentials { .. } => CommandOutcome::rejected(
            "AccountSetCredentials must be submitted through the normal command endpoint, \
             not applied via validate_and_apply directly",
        ),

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

pub const MAX_LABEL_LEN: usize = 64;
pub const MAX_REASON_LEN: usize = 500;
/// `accounts.capital_allocation` is NUMERIC(20,6), so at most 14 integer
/// digits fit; 1e13 keeps a clear margin.
fn max_capital() -> Decimal {
    Decimal::from(10_000_000_000_000i64)
}

fn no_in_flight_trade(command: &str, trade_id: Option<String>) -> String {
    format!(
        "{command} has nothing to act on{}: every PAPER trade resolves (filled, rejected, or \
         unwound) synchronously, so no order or open leg is ever left in flight. Use Pause or \
         the kill switch to stop new trades.",
        trade_id
            .map(|t| format!(" (trade {t})"))
            .unwrap_or_default()
    )
}

/// Non-empty (after trimming) and at most `max` characters.
pub fn validate_text(field: &str, value: &str, max: usize) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if trimmed.chars().count() > max {
        return Err(format!("{field} must be at most {max} characters"));
    }
    Ok(())
}

fn validate_capital(field: &str, value: Decimal) -> Result<(), String> {
    if value < Decimal::ZERO {
        return Err(format!("{field} must be >= 0"));
    }
    if value > max_capital() {
        return Err(format!(
            "{field} {value} exceeds the maximum of {}",
            max_capital()
        ));
    }
    if value.scale() > 6 && value.round_dp(6) != value {
        return Err(format!("{field} {value} has more than 6 decimal places"));
    }
    Ok(())
}

fn create_account(
    state: &BridgeState,
    label: &str,
    mode: AccountMode,
    capital_allocation: Decimal,
    actor: &str,
) -> CommandOutcome {
    if let Err(e) = validate_text("label", label, MAX_LABEL_LEN) {
        return CommandOutcome::rejected(e);
    }
    if let Err(e) = validate_capital("capital_allocation", capital_allocation) {
        return CommandOutcome::rejected(e);
    }
    // Same gate as AccountSetMode: creating an account directly in LIVE mode
    // used to bypass it entirely.
    if mode == AccountMode::Live && !state.live_mode_unlocked {
        return CommandOutcome::rejected(
            "LIVE mode is locked: this bridge was not started with --confirm-live and a signed risk-limits file",
        );
    }
    let label = label.trim();
    let mut registry = state.registry.lock().unwrap();
    if registry
        .all()
        .any(|c| c.account.label.eq_ignore_ascii_case(label))
    {
        return CommandOutcome::rejected(format!("an account labelled {label:?} already exists"));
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
    let mut ctx = AccountContext::new(account, state.ceilings.account_limits.clone(), now());
    // An account created while the global kill switch is latched starts
    // tripped too - otherwise a fresh account would be a way around a halt.
    if let Some(kill) = state.global_kill.lock().unwrap().as_ref() {
        trip_emit(
            &mut ctx.kill_switch,
            KillSwitchTrigger::ApiFailure {
                context: format!(
                    "{OPERATOR_ATTRIBUTION_TRIGGER_CONTEXT} by {}: {} (global kill switch active when {actor} created this account)",
                    kill.actor, kill.reason
                ),
            },
            spreadforge_common::FeedTimestamp::now(),
            Some(new_id),
            &state.bus,
        );
    }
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
            let untouched_ledger = ctx.balances.positions.is_empty()
                && ctx.balances.cash_balance.is_zero()
                && ctx.balances.realized_pnl_total.is_zero();
            ctx.account.mode = mode;
            // A LIVE account never had a paper ledger; give it the same
            // funded starting point a new PAPER account gets.
            if mode == AccountMode::Paper && untouched_ledger {
                ctx.balances.cash_balance = ctx.account.capital_allocation;
            }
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
    // Lower bounds first: a negative limit would silently invert its
    // meaning (e.g. a negative daily_loss_limit halts trading immediately,
    // a negative exposure cap rejects everything with a confusing reason).
    for (field, value) in [
        ("max_per_market_exposure", requested.max_per_market_exposure),
        ("max_per_event_exposure", requested.max_per_event_exposure),
        ("max_unhedged_notional", requested.max_unhedged_notional),
        ("daily_loss_limit", requested.daily_loss_limit),
    ] {
        if value < Decimal::ZERO {
            return CommandOutcome::rejected(format!("{field} {value} must be >= 0"));
        }
    }
    if requested.max_unhedged_seconds < 0 {
        return CommandOutcome::rejected(format!(
            "max_unhedged_seconds {} must be >= 0",
            requested.max_unhedged_seconds
        ));
    }
    if requested.max_unhedged_seconds > ceiling.max_unhedged_seconds {
        return CommandOutcome::rejected(format!(
            "max_unhedged_seconds {} exceeds platform ceiling {}",
            requested.max_unhedged_seconds, ceiling.max_unhedged_seconds
        ));
    }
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
    if let Err(e) = validate_text("reason", reason, MAX_REASON_LEN) {
        return CommandOutcome::rejected(e);
    }
    if state.global_kill_active() {
        return CommandOutcome::rejected(
            "the global kill switch is tripped - reset it with GlobalKillSwitchReset \
             (resetting one account would not re-enable trading)",
        );
    }
    let reason = reason.trim();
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

/// Also stops the embedded orchestrator from acting on any further
/// opportunity (`execute_enabled = false`) and reflects that in
/// `trading_status` (`Paused`) - a global kill switch that tripped every
/// account's own kill switch but left the orchestrator loop free to keep
/// checking out and trading *new* accounts created after the trip would
/// defeat the point of a *global* switch. Deliberately does not reset
/// either back on `GlobalKillSwitchReset` (see that command's own
/// handler) - clearing the kill condition is not the same as deciding
/// trading should resume; an operator sends `Start` for that.
fn trip_every_account(state: &BridgeState, reason: &str, actor: &str) {
    *state.trading_status.lock().unwrap() = TradingStatus::Paused;
    state.execute_enabled.store(false, Ordering::SeqCst);
    *state.global_kill.lock().unwrap() = Some(GlobalKillSwitchState {
        reason: reason.to_string(),
        actor: actor.to_string(),
        tripped_at: now(),
    });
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
    *state.global_kill.lock().unwrap() = None;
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
    if let Err(e) = validate_capital("total_capital", total_capital) {
        return CommandOutcome::rejected(e);
    }
    if let AllocationMode::Manual(explicit) = &mode {
        for (id, amount) in explicit {
            if let Err(e) = validate_capital(&format!("allocation for {id}"), *amount) {
                return CommandOutcome::rejected(e);
            }
        }
    }
    // One lock for compute + validate + apply, so the allocation is computed
    // from exactly the state it's applied to.
    let mut registry = state.registry.lock().unwrap();
    let inputs: Vec<AccountAllocationInput> = registry
        .all()
        .map(|ctx| AccountAllocationInput {
            account_id: ctx.account.id,
            enabled: ctx.account.enabled,
            // Capital currently committed to positions (paper ledger), the
            // quantity the allocator's headroom weighting is about.
            current_balance: (ctx.account.capital_allocation - ctx.balances.cash_balance)
                .max(Decimal::ZERO),
            risk_limits: ctx.risk_limits.clone(),
        })
        .collect();

    let allocations = match allocate_to_accounts(total_capital, &inputs, &mode) {
        Ok(a) => a,
        Err(e) => return CommandOutcome::rejected(e.to_string()),
    };
    if allocations.is_empty() {
        return CommandOutcome::rejected(
            "no account is eligible for allocation (automatic mode needs at least one enabled \
             account with risk headroom)",
        );
    }
    // Round down to the 6 decimal places the database stores, so the sum
    // can never exceed total_capital through rounding.
    let rounded: HashMap<AccountId, Decimal> = allocations
        .into_iter()
        .map(|(id, amount)| {
            (
                id,
                amount.round_dp_with_strategy(6, rust_decimal::RoundingStrategy::ToZero),
            )
        })
        .collect();

    // Validate every account first; apply only if all succeed (atomic).
    for (id, amount) in &rounded {
        let Some(ctx) = registry.get(id) else {
            return CommandOutcome::rejected(format!("account {id} not found"));
        };
        if ctx.account.mode == AccountMode::Paper {
            let new_cash = ctx.balances.cash_balance + (*amount - ctx.account.capital_allocation);
            if new_cash < Decimal::ZERO {
                return CommandOutcome::rejected(format!(
                    "allocation {amount} for account {} ({}) is below the capital already \
                     committed to its positions ({})",
                    ctx.account.label,
                    id,
                    ctx.account.capital_allocation - ctx.balances.cash_balance
                ));
            }
        }
    }
    for (id, amount) in &rounded {
        if let Some(ctx) = registry.get_mut(id) {
            ctx.set_capital_allocation(*amount)
                .expect("validated above under the same lock");
        }
    }
    CommandOutcome::ok()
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
    if requested.max_participation_pct <= Decimal::ZERO {
        return CommandOutcome::rejected("max_participation_pct must be > 0");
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
    if requested.max_book_age_ms < 100 || requested.max_book_age_ms > 600_000 {
        return CommandOutcome::rejected("max_book_age_ms must be between 100 and 600000");
    }
    if requested.max_unhedged_time_s < 0 {
        return CommandOutcome::rejected("max_unhedged_time_s must be >= 0");
    }
    if requested.max_order_size <= Decimal::ZERO {
        return CommandOutcome::rejected("max_order_size must be > 0");
    }
    let platform_max = state.ceilings.account_limits.max_order_size.raw();
    if requested.max_order_size > platform_max {
        return CommandOutcome::rejected(format!(
            "max_order_size {} exceeds platform ceiling {platform_max}",
            requested.max_order_size
        ));
    }
    *state.strategy_thresholds.lock().unwrap() = requested.clone();
    // Written through to what the running loop reads - takes effect on its
    // next evaluation.
    *state.strategy.write().unwrap() = requested.to_settings();
    CommandOutcome::ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlatformCeilings;
    use rust_decimal_macros::dec;
    use spreadforge_common::Size;
    use spreadforge_events::EventBus;

    #[test]
    fn type_name_covers_every_variant_with_a_distinct_name() {
        let id = AccountId::new_v4();
        let commands = [
            DashboardCommand::Start,
            DashboardCommand::Pause,
            DashboardCommand::StopNew,
            DashboardCommand::Cancel { trade_id: None },
            DashboardCommand::EmergencyHedge {
                trade_id: uuid::Uuid::new_v4(),
            },
            DashboardCommand::EmergencyUnwind {
                trade_id: uuid::Uuid::new_v4(),
            },
            DashboardCommand::GlobalKillSwitch { reason: "x".into() },
            DashboardCommand::GlobalKillSwitchReset { reason: "x".into() },
            DashboardCommand::AccountCreate {
                label: "l".into(),
                mode: AccountMode::Paper,
                capital_allocation: dec!(1),
            },
            DashboardCommand::AccountEnable { account_id: id },
            DashboardCommand::AccountDisable { account_id: id },
            DashboardCommand::AccountSetMode {
                account_id: id,
                mode: AccountMode::Paper,
            },
            DashboardCommand::AccountKillSwitchReset {
                account_id: id,
                reason: "x".into(),
            },
            DashboardCommand::AllocateCapitalManual {
                total_capital: dec!(1),
                allocations: HashMap::new(),
            },
            DashboardCommand::AllocateCapitalAutomatic {
                total_capital: dec!(1),
            },
            DashboardCommand::AccountSetCredentials {
                account_id: id,
                api_key: "k".into(),
                api_secret: "s".into(),
                api_passphrase: "p".into(),
            },
        ];
        let names: std::collections::HashSet<&str> =
            commands.iter().map(|c| c.type_name()).collect();
        assert_eq!(
            names.len(),
            commands.len(),
            "every variant must have a distinct type_name"
        );
    }

    #[test]
    fn named_account_id_is_only_present_for_account_scoped_commands() {
        let id = AccountId::new_v4();
        assert_eq!(DashboardCommand::Start.named_account_id(), None);
        assert_eq!(
            DashboardCommand::AccountEnable { account_id: id }.named_account_id(),
            Some(id)
        );
        assert_eq!(
            DashboardCommand::AccountKillSwitchReset {
                account_id: id,
                reason: "x".into()
            }
            .named_account_id(),
            Some(id)
        );
    }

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

    fn state() -> BridgeState {
        BridgeState::new(EventBus::default(), ceilings(), false)
    }

    fn state_with_live_unlocked() -> BridgeState {
        BridgeState::new(EventBus::default(), ceilings(), true)
    }

    fn create(state: &BridgeState, label: &str) -> AccountId {
        let outcome = validate_and_apply(
            &DashboardCommand::AccountCreate {
                label: label.into(),
                mode: AccountMode::Paper,
                capital_allocation: dec!(1000),
            },
            state,
            "test",
        );
        assert!(outcome.accepted);
        outcome.account_id.unwrap()
    }

    #[test]
    fn account_create_returns_the_new_account_id() {
        let s = state();
        let id = create(&s, "A");
        assert!(s.registry.lock().unwrap().get(&id).is_some());
    }

    #[test]
    fn account_create_rejects_negative_capital() {
        let s = state();
        let outcome = validate_and_apply(
            &DashboardCommand::AccountCreate {
                label: "A".into(),
                mode: AccountMode::Paper,
                capital_allocation: dec!(-1),
            },
            &s,
            "test",
        );
        assert!(!outcome.accepted);
    }

    #[test]
    fn account_set_limits_rejects_when_any_field_exceeds_the_platform_ceiling() {
        let s = state();
        let id = create(&s, "A");
        let mut limits = ceilings().account_limits;
        limits.max_order_size = Size::new(dec!(999_999)).unwrap(); // way over the 1000 ceiling

        let outcome = validate_and_apply(
            &DashboardCommand::AccountSetLimits {
                account_id: id,
                limits,
            },
            &s,
            "test",
        );

        assert!(!outcome.accepted);
        assert!(outcome.reason.unwrap().contains("max_order_size"));
        // Rejected - the account's limits must be unchanged, not partially applied.
        assert_eq!(
            s.registry
                .lock()
                .unwrap()
                .get(&id)
                .unwrap()
                .risk_limits
                .max_order_size,
            ceilings().account_limits.max_order_size
        );
    }

    #[test]
    fn account_set_limits_accepts_when_within_the_platform_ceiling() {
        let s = state();
        let id = create(&s, "A");
        let mut limits = ceilings().account_limits;
        limits.max_order_size = Size::new(dec!(500)).unwrap();

        let outcome = validate_and_apply(
            &DashboardCommand::AccountSetLimits {
                account_id: id,
                limits: limits.clone(),
            },
            &s,
            "test",
        );

        assert!(outcome.accepted);
        assert_eq!(
            s.registry
                .lock()
                .unwrap()
                .get(&id)
                .unwrap()
                .risk_limits
                .max_order_size,
            limits.max_order_size
        );
    }

    #[test]
    fn account_set_limits_on_unknown_account_is_rejected() {
        let s = state();
        let outcome = validate_and_apply(
            &DashboardCommand::AccountSetLimits {
                account_id: AccountId::new_v4(),
                limits: ceilings().account_limits,
            },
            &s,
            "test",
        );
        assert!(!outcome.accepted);
    }

    #[test]
    fn account_set_mode_to_live_is_rejected_when_bridge_is_locked() {
        let s = state(); // live_mode_unlocked = false
        let id = create(&s, "A");
        let outcome = validate_and_apply(
            &DashboardCommand::AccountSetMode {
                account_id: id,
                mode: AccountMode::Live,
            },
            &s,
            "test",
        );
        assert!(!outcome.accepted);
        assert_eq!(
            s.registry.lock().unwrap().get(&id).unwrap().account.mode,
            AccountMode::Paper
        );
    }

    #[test]
    fn account_set_mode_to_live_succeeds_when_bridge_is_unlocked() {
        let s = state_with_live_unlocked();
        let id = create(&s, "A");
        let outcome = validate_and_apply(
            &DashboardCommand::AccountSetMode {
                account_id: id,
                mode: AccountMode::Live,
            },
            &s,
            "test",
        );
        assert!(outcome.accepted);
        assert_eq!(
            s.registry.lock().unwrap().get(&id).unwrap().account.mode,
            AccountMode::Live
        );
    }

    #[test]
    fn disabling_one_account_does_not_affect_another() {
        let s = state();
        let a = create(&s, "A");
        let b = create(&s, "B");

        validate_and_apply(
            &DashboardCommand::AccountDisable { account_id: a },
            &s,
            "test",
        );

        let registry = s.registry.lock().unwrap();
        assert!(!registry.get(&a).unwrap().account.enabled);
        assert!(registry.get(&b).unwrap().account.enabled);
    }

    #[test]
    fn account_kill_switch_reset_only_touches_the_named_account() {
        let s = state();
        let a = create(&s, "A");
        let b = create(&s, "B");
        {
            let mut registry = s.registry.lock().unwrap();
            registry.get_mut(&a).unwrap().kill_switch.trip_global(
                KillSwitchTrigger::ApiFailure {
                    context: "x".into(),
                },
                spreadforge_common::FeedTimestamp::now(),
            );
            registry.get_mut(&b).unwrap().kill_switch.trip_global(
                KillSwitchTrigger::ApiFailure {
                    context: "x".into(),
                },
                spreadforge_common::FeedTimestamp::now(),
            );
        }

        validate_and_apply(
            &DashboardCommand::AccountKillSwitchReset {
                account_id: a,
                reason: "resolved".into(),
            },
            &s,
            "ops",
        );

        let registry = s.registry.lock().unwrap();
        assert!(!registry.get(&a).unwrap().kill_switch.is_globally_tripped());
        assert!(registry.get(&b).unwrap().kill_switch.is_globally_tripped()); // untouched
    }

    #[test]
    fn global_kill_switch_trips_every_account() {
        let s = state();
        let a = create(&s, "A");
        let b = create(&s, "B");

        validate_and_apply(
            &DashboardCommand::GlobalKillSwitch {
                reason: "manual halt".into(),
            },
            &s,
            "ops",
        );

        let registry = s.registry.lock().unwrap();
        assert!(registry.get(&a).unwrap().kill_switch.is_globally_tripped());
        assert!(registry.get(&b).unwrap().kill_switch.is_globally_tripped());
    }

    #[test]
    fn global_kill_switch_reset_clears_every_account() {
        let s = state();
        let a = create(&s, "A");
        validate_and_apply(
            &DashboardCommand::GlobalKillSwitch {
                reason: "halt".into(),
            },
            &s,
            "ops",
        );
        validate_and_apply(
            &DashboardCommand::GlobalKillSwitchReset {
                reason: "resolved".into(),
            },
            &s,
            "ops",
        );
        assert!(!s
            .registry
            .lock()
            .unwrap()
            .get(&a)
            .unwrap()
            .kill_switch
            .is_globally_tripped());
    }

    #[test]
    fn allocate_capital_manual_exceeding_total_is_rejected_and_applies_nothing() {
        let s = state();
        let a = create(&s, "A");
        let mut allocations = HashMap::new();
        allocations.insert(a, dec!(99_999)); // way more than total_capital below

        let outcome = validate_and_apply(
            &DashboardCommand::AllocateCapitalManual {
                total_capital: dec!(1000),
                allocations,
            },
            &s,
            "ops",
        );

        assert!(!outcome.accepted);
        // capital_allocation must be unchanged from account creation (1000), not overwritten.
        assert_eq!(
            s.registry
                .lock()
                .unwrap()
                .get(&a)
                .unwrap()
                .account
                .capital_allocation,
            dec!(1000)
        );
    }

    #[test]
    fn allocate_capital_manual_within_total_is_applied() {
        let s = state();
        let a = create(&s, "A");
        let mut allocations = HashMap::new();
        allocations.insert(a, dec!(750));

        let outcome = validate_and_apply(
            &DashboardCommand::AllocateCapitalManual {
                total_capital: dec!(1000),
                allocations,
            },
            &s,
            "ops",
        );

        assert!(outcome.accepted);
        assert_eq!(
            s.registry
                .lock()
                .unwrap()
                .get(&a)
                .unwrap()
                .account
                .capital_allocation,
            dec!(750)
        );
    }

    #[test]
    fn strategy_thresholds_exceeding_ceiling_are_rejected() {
        let s = state();
        let thresholds = StrategyThresholds {
            max_slippage_bps: 99999,
            ..StrategyThresholds::default()
        }; // way over the 100bps ceiling

        let outcome = validate_and_apply(
            &DashboardCommand::StrategySetThresholds(thresholds),
            &s,
            "ops",
        );
        assert!(!outcome.accepted);
    }

    #[test]
    fn strategy_thresholds_within_ceiling_are_applied() {
        let s = state();
        let thresholds = StrategyThresholds {
            max_slippage_bps: 50,
            ..StrategyThresholds::default()
        };

        let outcome = validate_and_apply(
            &DashboardCommand::StrategySetThresholds(thresholds.clone()),
            &s,
            "ops",
        );
        assert!(outcome.accepted);
        assert_eq!(s.strategy_thresholds.lock().unwrap().max_slippage_bps, 50);
    }

    #[test]
    fn start_pause_stop_new_all_update_trading_status() {
        let s = state();
        validate_and_apply(&DashboardCommand::Start, &s, "ops");
        assert_eq!(*s.trading_status.lock().unwrap(), TradingStatus::Running);
        validate_and_apply(&DashboardCommand::Pause, &s, "ops");
        assert_eq!(*s.trading_status.lock().unwrap(), TradingStatus::Paused);
        validate_and_apply(&DashboardCommand::StopNew, &s, "ops");
        assert_eq!(*s.trading_status.lock().unwrap(), TradingStatus::StoppedNew);
    }

    #[test]
    fn redact_for_audit_strips_plaintext_from_account_set_credentials() {
        let id = AccountId::new_v4();
        let command = DashboardCommand::AccountSetCredentials {
            account_id: id,
            api_key: "sk_live_super_secret_key".into(),
            api_secret: "super_secret_value".into(),
            api_passphrase: "correct horse battery staple".into(),
        };
        let redacted = command.redact_for_audit();
        let json = serde_json::to_string(&redacted).unwrap();
        assert!(!json.contains("sk_live_super_secret_key"));
        assert!(!json.contains("super_secret_value"));
        assert!(!json.contains("correct horse battery staple"));
        // account_id itself isn't a secret and must survive redaction -
        // the audit row still needs it for the FK/lookup.
        assert!(json.contains(&id.to_string()));
    }

    #[test]
    fn redact_for_audit_is_a_no_op_for_every_other_variant() {
        let command = DashboardCommand::GlobalKillSwitch {
            reason: "halt".into(),
        };
        let redacted = command.redact_for_audit();
        assert_eq!(
            serde_json::to_string(&command).unwrap(),
            serde_json::to_string(&redacted).unwrap()
        );
    }

    #[test]
    fn validate_and_apply_refuses_account_set_credentials_directly() {
        let s = state();
        let outcome = validate_and_apply(
            &DashboardCommand::AccountSetCredentials {
                account_id: AccountId::new_v4(),
                api_key: "k".into(),
                api_secret: "s".into(),
                api_passphrase: "p".into(),
            },
            &s,
            "test",
        );
        assert!(!outcome.accepted);
    }

    #[test]
    fn cancel_hedge_and_unwind_are_refused_with_the_reason_not_faked_as_done() {
        let s = state();
        for command in [
            DashboardCommand::Cancel { trade_id: None },
            DashboardCommand::EmergencyHedge {
                trade_id: uuid::Uuid::new_v4(),
            },
            DashboardCommand::EmergencyUnwind {
                trade_id: uuid::Uuid::new_v4(),
            },
        ] {
            let outcome = validate_and_apply(&command, &s, "ops");
            assert!(!outcome.accepted, "{command:?} must not report success");
            assert!(outcome.reason.unwrap().contains("synchronously"));
        }
    }

    #[test]
    fn the_global_kill_switch_latches_until_explicitly_reset() {
        let s = state();
        let a = create(&s, "A");
        validate_and_apply(
            &DashboardCommand::GlobalKillSwitch {
                reason: "halt".into(),
            },
            &s,
            "ops",
        );
        assert!(s.global_kill_active());

        // Start is refused while latched.
        let start = validate_and_apply(&DashboardCommand::Start, &s, "ops");
        assert!(!start.accepted);
        assert!(!s.execute_enabled.load(Ordering::SeqCst));

        // A fresh account can't be used to route around the halt.
        let b = create(&s, "B");
        assert!(s
            .registry
            .lock()
            .unwrap()
            .get(&b)
            .unwrap()
            .kill_switch
            .is_globally_tripped());

        // Resetting a single account doesn't clear a global halt.
        let one = validate_and_apply(
            &DashboardCommand::AccountKillSwitchReset {
                account_id: a,
                reason: "x".into(),
            },
            &s,
            "ops",
        );
        assert!(!one.accepted);

        validate_and_apply(
            &DashboardCommand::GlobalKillSwitchReset {
                reason: "ok".into(),
            },
            &s,
            "ops",
        );
        assert!(!s.global_kill_active());
        assert!(validate_and_apply(&DashboardCommand::Start, &s, "ops").accepted);
        let reg = s.registry.lock().unwrap();
        assert!(!reg.get(&a).unwrap().kill_switch.is_globally_tripped());
        assert!(!reg.get(&b).unwrap().kill_switch.is_globally_tripped());
    }

    #[test]
    fn kill_switch_commands_require_a_reason() {
        let s = state();
        let outcome = validate_and_apply(
            &DashboardCommand::GlobalKillSwitch {
                reason: "  ".into(),
            },
            &s,
            "ops",
        );
        assert!(!outcome.accepted);
        assert!(!s.global_kill_active());
    }

    #[test]
    fn creating_a_live_account_is_gated_exactly_like_switching_to_live() {
        let locked = state();
        let outcome = validate_and_apply(
            &DashboardCommand::AccountCreate {
                label: "L".into(),
                mode: AccountMode::Live,
                capital_allocation: dec!(1),
            },
            &locked,
            "ops",
        );
        assert!(!outcome.accepted);
        assert!(locked.registry.lock().unwrap().is_empty());

        let unlocked = state_with_live_unlocked();
        assert!(
            validate_and_apply(
                &DashboardCommand::AccountCreate {
                    label: "L".into(),
                    mode: AccountMode::Live,
                    capital_allocation: dec!(1),
                },
                &unlocked,
                "ops",
            )
            .accepted
        );
    }

    #[test]
    fn account_labels_are_validated_and_unique() {
        let s = state();
        create(&s, "desk-1");
        for label in ["", "   ", &"x".repeat(MAX_LABEL_LEN + 1), "DESK-1"] {
            let outcome = validate_and_apply(
                &DashboardCommand::AccountCreate {
                    label: label.to_string(),
                    mode: AccountMode::Paper,
                    capital_allocation: dec!(1),
                },
                &s,
                "ops",
            );
            assert!(!outcome.accepted, "label {label:?} should be rejected");
        }
    }

    #[test]
    fn a_new_paper_account_is_funded_with_its_capital() {
        let s = state();
        let id = create(&s, "A");
        assert_eq!(
            s.registry
                .lock()
                .unwrap()
                .get(&id)
                .unwrap()
                .balances
                .cash_balance,
            dec!(1000)
        );
    }

    #[test]
    fn negative_or_over_ceiling_limits_are_rejected_field_by_field() {
        let s = state();
        let id = create(&s, "A");
        let base = ceilings().account_limits;
        let cases: Vec<(&str, RiskLimits)> = vec![
            (
                "daily_loss_limit",
                RiskLimits {
                    daily_loss_limit: dec!(-1),
                    ..base.clone()
                },
            ),
            (
                "max_per_market_exposure",
                RiskLimits {
                    max_per_market_exposure: dec!(-5),
                    ..base.clone()
                },
            ),
            (
                "max_unhedged_seconds",
                RiskLimits {
                    max_unhedged_seconds: -1,
                    ..base.clone()
                },
            ),
            (
                "max_unhedged_seconds",
                RiskLimits {
                    max_unhedged_seconds: 99_999,
                    ..base.clone()
                },
            ),
        ];
        for (field, limits) in cases {
            let outcome = validate_and_apply(
                &DashboardCommand::AccountSetLimits {
                    account_id: id,
                    limits,
                },
                &s,
                "ops",
            );
            assert!(!outcome.accepted);
            assert!(outcome.reason.unwrap().contains(field));
        }
    }

    #[test]
    fn a_negative_max_order_size_cannot_even_be_deserialized() {
        let json = r#"{"type":"AccountSetLimits","account_id":"00000000-0000-0000-0000-000000000001",
            "limits":{"max_order_size":"-1","max_per_market_exposure":"1","max_per_event_exposure":"1",
            "max_unhedged_notional":"1","max_unhedged_seconds":1,"max_concurrent_arb_trades":1,
            "max_open_orders":1,"daily_loss_limit":"1"}}"#;
        assert!(serde_json::from_str::<DashboardCommand>(json).is_err());
    }

    #[test]
    fn reallocation_moves_paper_cash_and_is_atomic() {
        let s = state();
        let a = create(&s, "A");
        let b = create(&s, "B");
        // A commits 900 of its 1000 to positions.
        s.registry
            .lock()
            .unwrap()
            .get_mut(&a)
            .unwrap()
            .balances
            .cash_balance = dec!(100);

        // Giving A only 500 would need 500 back out of 100 cash - refused,
        // and B (listed in the same command) is untouched too.
        let mut allocations = HashMap::new();
        allocations.insert(a, dec!(500));
        allocations.insert(b, dec!(2000));
        let outcome = validate_and_apply(
            &DashboardCommand::AllocateCapitalManual {
                total_capital: dec!(5000),
                allocations,
            },
            &s,
            "ops",
        );
        assert!(!outcome.accepted);
        assert_eq!(
            s.registry
                .lock()
                .unwrap()
                .get(&b)
                .unwrap()
                .account
                .capital_allocation,
            dec!(1000)
        );

        let mut allocations = HashMap::new();
        allocations.insert(a, dec!(1500));
        allocations.insert(b, dec!(2000));
        assert!(
            validate_and_apply(
                &DashboardCommand::AllocateCapitalManual {
                    total_capital: dec!(5000),
                    allocations
                },
                &s,
                "ops",
            )
            .accepted
        );
        let reg = s.registry.lock().unwrap();
        assert_eq!(reg.get(&a).unwrap().balances.cash_balance, dec!(600));
        assert_eq!(reg.get(&b).unwrap().balances.cash_balance, dec!(2000));
    }

    #[test]
    fn automatic_allocation_rounds_down_and_never_exceeds_the_total() {
        let s = state();
        create(&s, "A");
        create(&s, "B");
        create(&s, "C");
        assert!(
            validate_and_apply(
                &DashboardCommand::AllocateCapitalAutomatic {
                    total_capital: dec!(100)
                },
                &s,
                "ops",
            )
            .accepted
        );
        let reg = s.registry.lock().unwrap();
        let total: Decimal = reg.all().map(|c| c.account.capital_allocation).sum();
        assert!(total <= dec!(100));
        assert!(reg.all().all(|c| c.account.capital_allocation.scale() <= 6));
    }

    #[test]
    fn negative_total_capital_is_rejected() {
        let s = state();
        create(&s, "A");
        let outcome = validate_and_apply(
            &DashboardCommand::AllocateCapitalAutomatic {
                total_capital: dec!(-1),
            },
            &s,
            "ops",
        );
        assert!(!outcome.accepted);
    }

    #[test]
    fn accepted_thresholds_are_written_through_to_the_running_loop() {
        let s = state();
        let thresholds = StrategyThresholds {
            min_net_edge: dec!(0.42),
            max_slippage_bps: 30,
            max_book_age_ms: 2500,
            max_order_size: dec!(25),
            max_participation_pct: dec!(20),
            ..StrategyThresholds::default()
        };
        assert!(
            validate_and_apply(
                &DashboardCommand::StrategySetThresholds(thresholds),
                &s,
                "ops"
            )
            .accepted
        );
        let live = s.strategy.read().unwrap().clone();
        assert_eq!(live.min_net_edge, dec!(0.42));
        assert_eq!(live.slippage_bps, 30);
        assert_eq!(live.max_book_age_ms, 2500);
        assert_eq!(live.max_order_size, dec!(25));
        assert_eq!(live.max_participation_pct, dec!(20));
    }

    #[test]
    fn nonsensical_thresholds_are_rejected() {
        let s = state();
        for bad in [
            StrategyThresholds {
                max_book_age_ms: 0,
                ..StrategyThresholds::default()
            },
            StrategyThresholds {
                max_order_size: Decimal::ZERO,
                ..StrategyThresholds::default()
            },
            StrategyThresholds {
                max_order_size: dec!(1000000),
                ..StrategyThresholds::default()
            },
            StrategyThresholds {
                max_participation_pct: Decimal::ZERO,
                ..StrategyThresholds::default()
            },
            StrategyThresholds {
                max_unhedged_time_s: -1,
                ..StrategyThresholds::default()
            },
        ] {
            assert!(
                !validate_and_apply(
                    &DashboardCommand::StrategySetThresholds(bad.clone()),
                    &s,
                    "ops"
                )
                .accepted,
                "{bad:?}"
            );
        }
        assert_eq!(
            *s.strategy.read().unwrap(),
            spreadforge_orchestrator::StrategySettings::default()
        );
    }
}
