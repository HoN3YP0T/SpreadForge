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
use spreadforge_accounts::{Account, AccountMode};
use std::sync::Arc;

fn mode_str(mode: AccountMode) -> &'static str {
    match mode {
        AccountMode::Paper => "PAPER",
        AccountMode::Live => "LIVE",
    }
}

/// Insert-or-update one `accounts` mirror row. Generic over the executor so
/// it can run inside another writer's transaction (see `persist.rs`).
pub async fn upsert_account_row<'e, E>(executor: E, account: &Account) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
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
    .bind(mode_str(account.mode))
    .bind(account.enabled)
    .bind(account.capital_allocation)
    .bind(account.created_at)
    .execute(executor)
    .await?;
    Ok(())
}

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
        let report = |result: Result<u64, sqlx::Error>, what: &str| match result {
            Ok(rows) => state.persistence.record_ok(rows),
            Err(e) => {
                tracing::warn!(error = %e, what, "dashboard audit: Postgres write failed");
                state.persistence.record_failure(format!("{what}: {e}"));
            }
        };
        if outcome.accepted && command.mutates_account_registry() {
            report(mirror_accounts(&pool, &state).await, "accounts mirror");
        }
        if outcome.accepted && command.mutates_account_risk_limits() {
            report(
                mirror_account_risk_limits(&pool, &state).await,
                "account_risk_limits mirror",
            );
        }
        if outcome.accepted {
            if let Some(result) = record_capital_allocations(&pool, &state, &command).await {
                report(result, "capital_allocations history");
            }
        }
        report(
            write_command_row(&pool, &command, &outcome, command_version, &actor).await,
            "dashboard_commands row",
        );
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
) -> Result<u64, sqlx::Error> {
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
    Ok(1)
}

/// One `capital_allocations` history row per account an accepted
/// allocation command touched. `None` for every other command.
async fn record_capital_allocations(
    pool: &sqlx::PgPool,
    state: &BridgeState,
    command: &DashboardCommand,
) -> Option<Result<u64, sqlx::Error>> {
    let (mode, total, ids): (&str, _, Option<Vec<uuid::Uuid>>) = match command {
        DashboardCommand::AllocateCapitalManual {
            total_capital,
            allocations,
        } => (
            "MANUAL",
            *total_capital,
            Some(allocations.keys().copied().collect()),
        ),
        DashboardCommand::AllocateCapitalAutomatic { total_capital } => {
            ("AUTOMATIC", *total_capital, None)
        }
        _ => return None,
    };
    let rows: Vec<(uuid::Uuid, rust_decimal::Decimal)> = {
        let registry = state.registry.lock().unwrap();
        registry
            .all()
            .filter(|c| ids.as_ref().is_none_or(|ids| ids.contains(&c.account.id)))
            .map(|c| (c.account.id, c.account.capital_allocation))
            .collect()
    };
    Some(
        async {
            let mut written = 0;
            for (account_id, amount) in rows {
                written += sqlx::query(
                    "INSERT INTO capital_allocations (account_id, mode, amount, total_capital) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(account_id)
                .bind(mode)
                .bind(amount)
                .bind(total)
                .execute(pool)
                .await?
                .rows_affected();
            }
            Ok(written)
        }
        .await,
    )
}

async fn mirror_accounts(pool: &sqlx::PgPool, state: &BridgeState) -> Result<u64, sqlx::Error> {
    let accounts: Vec<Account> = {
        let registry = state.registry.lock().unwrap();
        registry.all().map(|ctx| ctx.account.clone()).collect()
    };
    for account in &accounts {
        upsert_account_row(pool, account).await?;
    }
    Ok(accounts.len() as u64)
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
) -> Result<u64, sqlx::Error> {
    let entries: Vec<(spreadforge_events::AccountId, spreadforge_risk::RiskLimits)> = {
        let registry = state.registry.lock().unwrap();
        registry
            .all()
            .map(|ctx| (ctx.account.id, ctx.risk_limits.clone()))
            .collect()
    };

    let count = entries.len() as u64;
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
    Ok(count)
}
