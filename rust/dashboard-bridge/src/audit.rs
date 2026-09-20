//! Best-effort `dashboard_commands` audit persistence, plus a minimal
//! mirror of mutated `accounts` rows (needed only to satisfy that table's
//! foreign key - this is not a general account-durability/reload
//! mechanism; the bridge's in-memory `AccountRegistry` remains the only
//! thing it reads from at runtime). Never blocks or fails the command
//! response: `server.rs::command_handler` spawns this after it already has
//! the outcome to return, so a Postgres hiccup here is logged and
//! swallowed, not surfaced to the dashboard. `state.audit_pool` being
//! `None` (no `DATABASE_URL` configured) makes every function here a
//! no-op - `tracing` logging (already in `command_handler`) is the only
//! audit trail that's ever required for the bridge to function.

use crate::command::{CommandOutcome, DashboardCommand};
use crate::state::BridgeState;
use spreadforge_accounts::AccountMode;
use std::sync::Arc;

pub fn spawn_audit_write(
    state: Arc<BridgeState>,
    command: DashboardCommand,
    outcome: CommandOutcome,
    command_version: u64,
    actor: String,
) {
    let Some(pool) = state.audit_pool.clone() else {
        return;
    };
    tokio::spawn(async move {
        if outcome.accepted && command.mutates_account_registry() {
            if let Err(e) = mirror_accounts(&pool, &state).await {
                tracing::warn!(error = %e, "dashboard audit: failed to mirror accounts to Postgres");
            }
        }
        if outcome.accepted && command.mutates_account_risk_limits() {
            if let Err(e) = mirror_account_risk_limits(&pool, &state).await {
                tracing::warn!(error = %e, "dashboard audit: failed to mirror account_risk_limits to Postgres");
            }
        }

        if let Err(e) = write_command_row(&pool, &command, &outcome, command_version, &actor).await
        {
            tracing::warn!(
                error = %e,
                command_type = command.type_name(),
                "dashboard audit: failed to persist dashboard_commands row"
            );
        }
    });
}

/// The FK-safe `account_id` for this audit row: only ever an id this call
/// just confirmed exists (either `AccountCreate`'s freshly-minted id, or
/// one `validate_and_apply` just successfully looked up), never an id
/// merely *named* by a rejected "account not found" command - that id is
/// still fully visible inside `payload`, just not risked against the
/// `accounts(id)` foreign key.
fn audit_account_id(command: &DashboardCommand, outcome: &CommandOutcome) -> Option<uuid::Uuid> {
    if let Some(id) = outcome.account_id {
        return Some(id);
    }
    if outcome.accepted {
        return command.named_account_id();
    }
    None
}

async fn write_command_row(
    pool: &sqlx::PgPool,
    command: &DashboardCommand,
    outcome: &CommandOutcome,
    command_version: u64,
    actor: &str,
) -> Result<(), sqlx::Error> {
    let account_id = audit_account_id(command, outcome);
    let payload = serde_json::to_value(command).unwrap_or(serde_json::Value::Null);

    sqlx::query(
        "INSERT INTO dashboard_commands \
         (command_version, command_type, account_id, actor, payload, accepted, rejection_reason) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(command_version as i32)
    .bind(command.type_name())
    .bind(account_id)
    .bind(actor)
    .bind(payload)
    .bind(outcome.accepted)
    .bind(&outcome.reason)
    .execute(pool)
    .await?;
    Ok(())
}

async fn mirror_accounts(pool: &sqlx::PgPool, state: &BridgeState) -> Result<(), sqlx::Error> {
    let accounts: Vec<spreadforge_accounts::Account> = {
        let registry = state.registry.lock().unwrap();
        registry.all().map(|ctx| ctx.account.clone()).collect()
    };

    for account in accounts {
        let mode = match account.mode {
            AccountMode::Paper => "PAPER",
            AccountMode::Live => "LIVE",
        };
        sqlx::query(
            "INSERT INTO accounts (id, label, mode, enabled, capital_allocation, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, now()) \
             ON CONFLICT (id) DO UPDATE SET \
                label = EXCLUDED.label, \
                mode = EXCLUDED.mode, \
                enabled = EXCLUDED.enabled, \
                capital_allocation = EXCLUDED.capital_allocation, \
                updated_at = now()",
        )
        .bind(account.id)
        .bind(&account.label)
        .bind(mode)
        .bind(account.enabled)
        .bind(account.capital_allocation)
        .bind(account.created_at)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Mirrors every account's *current* `risk_limits` - simplest correct
/// option, same "just mirror everything" shape `mirror_accounts` already
/// uses, rather than trying to track which single account a
/// `AccountSetLimits`/`AccountCreate` command touched. Needed for
/// `main.rs`'s startup reload to actually restore an account's real
/// limits rather than silently falling back to the platform ceiling.
async fn mirror_account_risk_limits(
    pool: &sqlx::PgPool,
    state: &BridgeState,
) -> Result<(), sqlx::Error> {
    let entries: Vec<(spreadforge_events::AccountId, spreadforge_risk::RiskLimits)> = {
        let registry = state.registry.lock().unwrap();
        registry
            .all()
            .map(|ctx| (ctx.account.id, ctx.risk_limits.clone()))
            .collect()
    };

    for (account_id, limits) in entries {
        sqlx::query(
            "INSERT INTO account_risk_limits \
             (account_id, max_order_size, max_per_market_exposure, max_per_event_exposure, \
              max_unhedged_notional, max_unhedged_seconds, max_concurrent_arb_trades, \
              max_open_orders, daily_loss_limit, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now()) \
             ON CONFLICT (account_id) DO UPDATE SET \
                max_order_size = EXCLUDED.max_order_size, \
                max_per_market_exposure = EXCLUDED.max_per_market_exposure, \
                max_per_event_exposure = EXCLUDED.max_per_event_exposure, \
                max_unhedged_notional = EXCLUDED.max_unhedged_notional, \
                max_unhedged_seconds = EXCLUDED.max_unhedged_seconds, \
                max_concurrent_arb_trades = EXCLUDED.max_concurrent_arb_trades, \
                max_open_orders = EXCLUDED.max_open_orders, \
                daily_loss_limit = EXCLUDED.daily_loss_limit, \
                updated_at = now()",
        )
        .bind(account_id)
        .bind(limits.max_order_size.raw())
        .bind(limits.max_per_market_exposure)
        .bind(limits.max_per_event_exposure)
        .bind(limits.max_unhedged_notional)
        .bind(limits.max_unhedged_seconds as i32)
        .bind(limits.max_concurrent_arb_trades as i32)
        .bind(limits.max_open_orders as i32)
        .bind(limits.daily_loss_limit)
        .execute(pool)
        .await?;
    }
    Ok(())
}
