//! Durable trade history: consumes the embedded orchestrator's
//! `PersistRecord`s and writes them to the tables `sql/migrations/0001`
//! defined for exactly this - `relationships_config_versions`,
//! `opportunities`, `trades`, `orders`, `fills` - which nothing wrote to
//! before, so every historical analytics figure the dashboard showed was
//! computed over permanently empty tables.
//!
//! Runs on its own task behind a bounded channel: the trading loop never
//! waits on Postgres (a full channel drops the record and counts it in
//! `OrchestratorStats::persist_dropped`), and a write failure is logged and
//! counted in `BridgeState::persistence`, never retried into a backlog.
//!
//! Paper fills are written one row per matched book level (exact price x
//! size, exactly as a real exchange reports multi-maker matches), with a
//! synthetic `paper-...` order id - so `SUM(price * size)` over `fills`
//! reproduces the ledger's cash movements exactly, which `reload.rs` relies
//! on to rebuild paper ledgers after a restart.

use crate::audit::upsert_account_row;
use crate::state::BridgeState;
use spreadforge_common::Side;
use spreadforge_orchestrator::{OpportunityRecord, PersistRecord, TradeRecord};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Capacity of the orchestrator -> writer channel.
pub const PERSIST_CHANNEL_CAPACITY: usize = 4096;

pub fn spawn_trade_writer(
    state: Arc<BridgeState>,
    pool: sqlx::PgPool,
) -> mpsc::Sender<PersistRecord> {
    let (tx, mut rx) = mpsc::channel::<PersistRecord>(PERSIST_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        while let Some(record) = rx.recv().await {
            let kind = match &record {
                PersistRecord::ConfigVersion { .. } => "config_version",
                PersistRecord::Opportunity(_) => "opportunity",
                PersistRecord::Trade(_) => "trade",
            };
            match write_record(&pool, &state, &record).await {
                Ok(rows) => state.persistence.record_ok(rows),
                Err(e) => {
                    tracing::warn!(error = %e, kind, "trade history: failed to persist record");
                    state.persistence.record_failure(format!("{kind}: {e}"));
                }
            }
        }
    });
    tx
}

async fn write_record(
    pool: &sqlx::PgPool,
    state: &BridgeState,
    record: &PersistRecord,
) -> Result<u64, sqlx::Error> {
    match record {
        PersistRecord::ConfigVersion {
            version,
            generated_at,
            relationship_count,
            tradable_count,
        } => {
            let r = sqlx::query(
                "INSERT INTO relationships_config_versions \
                 (config_version, generated_at, relationship_count, tradable_count) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT (config_version) DO NOTHING",
            )
            .bind(version)
            .bind(generated_at.unwrap_or_else(chrono::Utc::now))
            .bind(*relationship_count as i32)
            .bind(*tradable_count as i32)
            .execute(pool)
            .await?;
            Ok(r.rows_affected())
        }
        PersistRecord::Opportunity(o) => write_opportunity(pool, o).await,
        PersistRecord::Trade(t) => write_trade(pool, state, t).await,
    }
}

async fn write_opportunity(pool: &sqlx::PgPool, o: &OpportunityRecord) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "INSERT INTO opportunities \
         (id, relationship_id, config_version, detected_at, probe_size, total_leg_cost, fees, \
          slippage_buffer, safety_buffer, settlement_value_total, net_edge, acted_on) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(o.id)
    .bind(&o.relationship_id)
    .bind(&o.config_version)
    .bind(o.detected_at)
    .bind(o.probe_size)
    .bind(o.total_leg_cost)
    .bind(o.fees)
    .bind(o.slippage_buffer.round_dp(6))
    .bind(o.safety_buffer.round_dp(6))
    .bind(o.settlement_value_total)
    .bind(o.net_edge.round_dp(6))
    .bind(o.acted_on)
    .execute(pool)
    .await?;
    Ok(r.rows_affected())
}

fn side_str(side: Side) -> &'static str {
    match side {
        Side::Buy => "BUY",
        Side::Sell => "SELL",
    }
}

async fn write_trade(
    pool: &sqlx::PgPool,
    state: &BridgeState,
    t: &TradeRecord,
) -> Result<u64, sqlx::Error> {
    let account = state
        .registry
        .lock()
        .unwrap()
        .get(&t.account_id)
        .map(|ctx| ctx.account.clone());

    let mut tx = pool.begin().await?;
    let mut rows = 0u64;
    // trades.account_id is a foreign key; the account's mirror row is
    // written asynchronously by audit.rs and may not exist yet (or the DB
    // may have been down when the account was created).
    if let Some(account) = &account {
        upsert_account_row(&mut *tx, account).await?;
    }
    rows += sqlx::query(
        "INSERT INTO trades \
         (id, relationship_id, config_version, opportunity_id, mode, final_state, notional, \
          realized_pnl, opened_at, closed_at, account_id) \
         VALUES ($1, $2, $3, $4, 'PAPER', $5, $6, $7, $8, $9, $10)",
    )
    .bind(t.trade_id)
    .bind(&t.relationship_id)
    .bind(&t.config_version)
    .bind(t.opportunity_id)
    .bind(t.final_state)
    .bind(t.notional)
    .bind(t.realized_pnl.map(|p| p.round_dp(6)))
    .bind(t.opened_at)
    .bind(t.closed_at)
    .bind(account.as_ref().map(|a| a.id))
    .execute(&mut *tx)
    .await?
    .rows_affected();

    for (n, fill) in t.fills.iter().enumerate() {
        let order_id = format!("paper-{}-{n}", t.trade_id);
        rows += sqlx::query(
            "INSERT INTO orders \
             (id, trade_id, leg, token_id, side, order_type, requested_price, requested_size, \
              status, submitted_at, acked_at) \
             VALUES ($1, $2, $3, $4, $5, 'FOK', $6, $7, 'FILLED', $8, $8)",
        )
        .bind(&order_id)
        .bind(t.trade_id)
        .bind(fill.leg as i16)
        .bind(fill.token_id.as_str())
        .bind(side_str(fill.side))
        // Worst level walked - the limit a marketable FOK needs to fill.
        .bind(
            fill.levels
                .last()
                .map(|(p, _)| p.raw())
                .unwrap_or(fill.avg_price.raw()),
        )
        .bind(fill.size.raw())
        .bind(fill.filled_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        for (i, (price, size)) in fill.levels.iter().enumerate() {
            let fee = fill.level_fees.get(i).copied().unwrap_or_default();
            rows += sqlx::query(
                "INSERT INTO fills (id, order_id, trade_id, token_id, side, price, size, fee, filled_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(format!("{order_id}-{i}"))
            .bind(&order_id)
            .bind(t.trade_id)
            .bind(fill.token_id.as_str())
            .bind(side_str(fill.side))
            .bind(price.raw())
            .bind(size.raw())
            .bind(fee)
            .bind(fill.filled_at)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
    }
    tx.commit().await?;
    Ok(rows)
}
