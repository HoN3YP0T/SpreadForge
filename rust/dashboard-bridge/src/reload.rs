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

    Ok(registry)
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
