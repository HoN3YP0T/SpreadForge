//! Startup reload: rebuilds `AccountRegistry` from Postgres so an account
//! created via the dashboard survives a bridge restart, instead of having
//! to be recreated from scratch every time (the gap
//! `docs/dashboard-extension-plan.md` used to document as open). Only
//! ever called once, from `main.rs`, before `axum::serve` - nothing here
//! runs on any other request path.
//!
//! Deliberately never decrypts a credential: `account_credentials.
//! api_key_masked` is read back as-is (it was computed once at write
//! time - see `credentials.rs`) so a reloaded account shows the same
//! masked identifier it had before the restart, without this function
//! ever touching `SecretsManager::decrypt`.

use rust_decimal::Decimal;
use spreadforge_accounts::{
    Account, AccountContext, AccountCredentialsMasked, AccountMode, AccountRegistry,
};
use spreadforge_common::Size;
use spreadforge_events::AccountId;
use spreadforge_risk::RiskLimits;
use sqlx::Row;

pub async fn load_accounts_from_db(
    pool: &sqlx::PgPool,
    default_limits: &RiskLimits,
) -> Result<AccountRegistry, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT a.id, a.label, a.mode, a.enabled, a.capital_allocation, a.created_at, \
                r.max_order_size, r.max_per_market_exposure, r.max_per_event_exposure, \
                r.max_unhedged_notional, r.max_unhedged_seconds, r.max_concurrent_arb_trades, \
                r.max_open_orders, r.daily_loss_limit, \
                c.api_key_masked \
         FROM accounts a \
         LEFT JOIN account_risk_limits r ON r.account_id = a.id \
         LEFT JOIN account_credentials c ON c.account_id = a.id",
    )
    .fetch_all(pool)
    .await?;

    let mut registry = AccountRegistry::new();
    for row in rows {
        let id: AccountId = row.try_get("id")?;
        let mode_str: String = row.try_get("mode")?;
        let mode = if mode_str == "LIVE" {
            AccountMode::Live
        } else {
            AccountMode::Paper
        };
        let account = Account {
            id,
            label: row.try_get("label")?,
            mode,
            enabled: row.try_get("enabled")?,
            capital_allocation: row.try_get("capital_allocation")?,
            created_at: row.try_get("created_at")?,
        };

        let limits = match row.try_get::<Option<Decimal>, _>("max_order_size")? {
            Some(max_order_size) => RiskLimits {
                max_order_size: Size::new(max_order_size).unwrap_or(default_limits.max_order_size),
                max_per_market_exposure: row.try_get("max_per_market_exposure")?,
                max_per_event_exposure: row.try_get("max_per_event_exposure")?,
                max_unhedged_notional: row.try_get("max_unhedged_notional")?,
                max_unhedged_seconds: row.try_get::<i32, _>("max_unhedged_seconds")? as i64,
                max_concurrent_arb_trades: row.try_get::<i32, _>("max_concurrent_arb_trades")?
                    as u32,
                max_open_orders: row.try_get::<i32, _>("max_open_orders")? as u32,
                daily_loss_limit: row.try_get("daily_loss_limit")?,
            },
            // No account_risk_limits row yet (e.g. an account created
            // before that table started being mirrored) - the platform
            // ceiling is the same conservative fallback a brand new
            // account without custom limits already gets.
            None => default_limits.clone(),
        };

        let mut ctx = AccountContext::new(account, limits, row.try_get("created_at")?);
        if let Some(api_key_masked) = row.try_get::<Option<String>, _>("api_key_masked")? {
            ctx.credentials_masked = Some(AccountCredentialsMasked {
                account_id: id,
                api_key_masked,
            });
        }

        // Ignored: `add` only fails on a duplicate id, impossible here
        // since `id` is this query's own primary key.
        let _ = registry.add(ctx);
    }

    restore_paper_ledgers(pool, &mut registry, chrono::Utc::now()).await?;
    Ok(registry)
}

/// Rebuilds every PAPER account's ledger from the trade history
/// `persist.rs` wrote, instead of silently resetting it to "fresh capital,
/// no positions, no P&L" on every restart - which also reset the risk
/// module's daily loss counter, i.e. a restart used to lift a daily-loss
/// halt. With the same identities the live ledger maintains:
/// - cash = capital + sum of every fill's signed notional net of fees
/// - equity = capital + total realized P&L
/// - position_value = equity - cash
pub async fn restore_paper_ledgers(
    pool: &sqlx::PgPool,
    registry: &mut AccountRegistry,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), sqlx::Error> {
    let flows = sqlx::query(
        "SELECT t.account_id, \
                COALESCE(SUM(CASE WHEN f.side = 'BUY' THEN -(f.price * f.size) - f.fee \
                                  ELSE (f.price * f.size) - f.fee END), 0) AS cash_flow, \
                COALESCE(SUM(f.fee), 0) AS fees \
         FROM fills f JOIN trades t ON t.id = f.trade_id \
         WHERE t.account_id IS NOT NULL AND t.mode = 'PAPER' \
         GROUP BY t.account_id",
    )
    .fetch_all(pool)
    .await?;
    let positions = sqlx::query(
        "SELECT t.account_id, f.token_id, \
                SUM(CASE WHEN f.side = 'BUY' THEN f.size ELSE -f.size END) AS net \
         FROM fills f JOIN trades t ON t.id = f.trade_id \
         WHERE t.account_id IS NOT NULL AND t.mode = 'PAPER' \
         GROUP BY t.account_id, f.token_id \
         HAVING SUM(CASE WHEN f.side = 'BUY' THEN f.size ELSE -f.size END) <> 0",
    )
    .fetch_all(pool)
    .await?;
    let day_start = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight exists")
        .and_utc();
    let realized = sqlx::query(
        "SELECT account_id, \
                COALESCE(SUM(realized_pnl), 0) AS total, \
                COALESCE(SUM(realized_pnl) FILTER (WHERE closed_at >= $1), 0) AS today \
         FROM trades \
         WHERE account_id IS NOT NULL AND mode = 'PAPER' AND realized_pnl IS NOT NULL \
         GROUP BY account_id",
    )
    .bind(day_start)
    .fetch_all(pool)
    .await?;

    let mut restored = 0usize;
    for row in &flows {
        let id: AccountId = row.try_get("account_id")?;
        let Some(ctx) = registry.get_mut(&id) else {
            continue;
        };
        if ctx.account.mode != AccountMode::Paper {
            continue;
        }
        let flow: Decimal = row.try_get("cash_flow")?;
        ctx.balances.cash_balance = ctx.account.capital_allocation + flow;
        ctx.balances.fees_paid = row.try_get("fees")?;
        restored += 1;
    }
    for row in &positions {
        let id: AccountId = row.try_get("account_id")?;
        let Some(ctx) = registry.get_mut(&id) else {
            continue;
        };
        if ctx.account.mode != AccountMode::Paper {
            continue;
        }
        let token: String = row.try_get("token_id")?;
        let net: Decimal = row.try_get("net")?;
        ctx.balances
            .positions
            .insert(spreadforge_common::TokenId::from(token), net);
    }
    for row in &realized {
        let id: AccountId = row.try_get("account_id")?;
        let Some(ctx) = registry.get_mut(&id) else {
            continue;
        };
        if ctx.account.mode != AccountMode::Paper {
            continue;
        }
        let total: Decimal = row.try_get("total")?;
        let today: Decimal = row.try_get("today")?;
        ctx.balances.realized_pnl_total = total;
        ctx.balances.realized_pnl_today = today;
        ctx.balances.pnl_day = Some(now.date_naive());
        let equity = ctx.account.capital_allocation + total;
        ctx.balances.position_value = equity - ctx.balances.cash_balance;
        // Restore the daily-loss counter the risk gate checks: closing an
        // unknown trade id only adds to daily P&L, touching no exposure.
        if !today.is_zero() {
            ctx.risk_state
                .close_trade(uuid::Uuid::new_v4(), today, now, 0);
        }
    }
    if restored > 0 {
        tracing::info!(
            accounts = restored,
            "restored paper ledgers from trade history"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_pool() -> Option<sqlx::PgPool> {
        let url = std::env::var("TEST_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .ok()?;
        sqlx::PgPool::connect(&url).await.ok()
    }

    fn default_limits() -> RiskLimits {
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

    #[tokio::test]
    async fn reloads_an_account_with_no_risk_limits_row_using_the_default() {
        let Some(pool) = test_pool().await else {
            eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
            return;
        };
        let id = AccountId::new_v4();
        sqlx::query(
            "INSERT INTO accounts (id, label, mode, enabled, capital_allocation) \
             VALUES ($1, $2, 'PAPER', true, 500)",
        )
        .bind(id)
        .bind(format!("reload-test-{id}"))
        .execute(&pool)
        .await
        .unwrap();

        let registry = load_accounts_from_db(&pool, &default_limits())
            .await
            .unwrap();
        let ctx = registry.get(&id).expect("reloaded account must be present");
        assert_eq!(
            ctx.risk_limits.max_order_size,
            default_limits().max_order_size
        );
        assert_eq!(ctx.account.capital_allocation, Decimal::from(500));

        sqlx::query("DELETE FROM accounts WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn reload_rebuilds_a_paper_ledger_from_persisted_fills() {
        let Some(pool) = test_pool().await else {
            eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
            return;
        };
        let id = AccountId::new_v4();
        let trade_id = uuid::Uuid::new_v4();
        let version = format!("reload-test-{id}");
        sqlx::query("INSERT INTO accounts (id, label, mode, enabled, capital_allocation) VALUES ($1, $2, 'PAPER', true, 100)")
            .bind(id).bind(format!("reload-ledger-{id}")).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO relationships_config_versions (config_version, generated_at, relationship_count, tradable_count) VALUES ($1, now(), 1, 1)")
            .bind(&version).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO trades (id, relationship_id, config_version, mode, final_state, notional, realized_pnl, opened_at, closed_at, account_id) \
                     VALUES ($1, 'r', $2, 'PAPER', 'COMPLETE', 9.5, 0.3, now(), now(), $3)")
            .bind(trade_id).bind(&version).bind(id).execute(&pool).await.unwrap();
        for (n, (token, price, fee)) in [("yes", "0.45", "0.1"), ("no", "0.5", "0.1")]
            .iter()
            .enumerate()
        {
            let order_id = format!("paper-{trade_id}-{n}");
            sqlx::query("INSERT INTO orders (id, trade_id, leg, token_id, side, order_type, requested_price, requested_size, status, submitted_at) \
                         VALUES ($1, $2, $3, $4, 'BUY', 'FOK', $5::numeric, 10, 'FILLED', now())")
                .bind(&order_id).bind(trade_id).bind((n + 1) as i16).bind(token).bind(price).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO fills (id, order_id, trade_id, token_id, side, price, size, fee, filled_at) \
                         VALUES ($1, $2, $3, $4, 'BUY', $5::numeric, 10, $6::numeric, now())")
                .bind(format!("{order_id}-0")).bind(&order_id).bind(trade_id).bind(token).bind(price).bind(fee)
                .execute(&pool).await.unwrap();
        }

        let registry = load_accounts_from_db(&pool, &default_limits())
            .await
            .unwrap();
        let ctx = registry.get(&id).unwrap();
        assert_eq!(ctx.balances.cash_balance, Decimal::new(903, 1)); // 100 - 9.5 - 0.2
        assert_eq!(ctx.balances.equity(), Decimal::new(1003, 1)); // 100 + 0.3
        assert_eq!(ctx.balances.position_value, Decimal::from(10));
        assert_eq!(ctx.balances.positions.len(), 2);
        assert_eq!(
            ctx.risk_state.daily_net_pnl(chrono::Utc::now()),
            Decimal::new(3, 1)
        );

        sqlx::query("DELETE FROM fills WHERE trade_id = $1")
            .bind(trade_id)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM orders WHERE trade_id = $1")
            .bind(trade_id)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM trades WHERE id = $1")
            .bind(trade_id)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM accounts WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM relationships_config_versions WHERE config_version = $1")
            .bind(&version)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn reloads_an_account_with_its_own_custom_risk_limits() {
        let Some(pool) = test_pool().await else {
            eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
            return;
        };
        let id = AccountId::new_v4();
        sqlx::query(
            "INSERT INTO accounts (id, label, mode, enabled, capital_allocation) \
             VALUES ($1, $2, 'PAPER', true, 500)",
        )
        .bind(id)
        .bind(format!("reload-test-limits-{id}"))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO account_risk_limits \
             (account_id, max_order_size, max_per_market_exposure, max_per_event_exposure, \
              max_unhedged_notional, max_unhedged_seconds, max_concurrent_arb_trades, \
              max_open_orders, daily_loss_limit) \
             VALUES ($1, 42, 100, 200, 300, 10, 2, 3, 400)",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();

        let registry = load_accounts_from_db(&pool, &default_limits())
            .await
            .unwrap();
        let ctx = registry.get(&id).expect("reloaded account must be present");
        assert_eq!(ctx.risk_limits.max_order_size.raw(), Decimal::from(42));
        assert_eq!(ctx.risk_limits.max_concurrent_arb_trades, 2);

        sqlx::query("DELETE FROM accounts WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    }
}
