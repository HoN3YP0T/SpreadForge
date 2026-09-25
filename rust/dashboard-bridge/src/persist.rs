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
//!
//! Foreign keys never cost a trade its history: the config version a
//! record references is re-ensured before the record is written (see
//! `TradeWriter`), and a trade whose opportunity row is missing (its write
//! failed, or it was dropped from a full channel) is written unlinked
//! rather than failing - along with its orders and fills, which the ledger
//! reload depends on.

use crate::audit::upsert_account_row;
use crate::state::BridgeState;
use spreadforge_common::Side;
use spreadforge_orchestrator::{OpportunityRecord, PersistRecord, TradeRecord};
use std::collections::{HashMap, HashSet};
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
        let mut writer = TradeWriter::new(pool);
        while let Some(record) = rx.recv().await {
            let kind = match &record {
                PersistRecord::ConfigVersion { .. } => "config_version",
                PersistRecord::Opportunity(_) => "opportunity",
                PersistRecord::Trade(_) => "trade",
            };
            match writer.write(&state, &record).await {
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

/// Writes records in arrival order, remembering every config version it
/// was given. Opportunities and trades reference their config version by
/// foreign key, so if that row's own write failed (the database was down
/// when the loop started) or the row has since gone, every later record
/// would fail on it until a restart. Instead the row is re-ensured
/// (idempotently) before any record that references it, until it is known
/// to be written - and knowledge is dropped after any failure, so the next
/// record checks again.
pub struct TradeWriter {
    pool: sqlx::PgPool,
    configs: HashMap<String, PersistRecord>,
    confirmed: HashSet<String>,
}

impl TradeWriter {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            configs: HashMap::new(),
            confirmed: HashSet::new(),
        }
    }

    pub async fn write(
        &mut self,
        state: &BridgeState,
        record: &PersistRecord,
    ) -> Result<u64, sqlx::Error> {
        let result = self.write_inner(state, record).await;
        if result.is_err() {
            self.confirmed.clear();
        }
        result
    }

    async fn write_inner(
        &mut self,
        state: &BridgeState,
        record: &PersistRecord,
    ) -> Result<u64, sqlx::Error> {
        let needs = match record {
            PersistRecord::ConfigVersion { version, .. } => {
                self.configs.insert(version.clone(), record.clone());
                None
            }
            PersistRecord::Opportunity(o) => Some(&o.config_version),
            PersistRecord::Trade(t) => Some(&t.config_version),
        };
        let mut rows = 0;
        if let Some(version) = needs {
            if !self.confirmed.contains(version) {
                // An unknown version is left for the foreign key to report.
                if let Some(config) = self.configs.get(version) {
                    rows += write_record(&self.pool, state, config).await?;
                    self.confirmed.insert(version.clone());
                }
            }
        }
        rows += write_record(&self.pool, state, record).await?;
        if let PersistRecord::ConfigVersion { version, .. } = record {
            self.confirmed.insert(version.clone());
        }
        Ok(rows)
    }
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
         VALUES ($1, $2, $3, (SELECT id FROM opportunities WHERE id = $4), 'PAPER', $5, $6, $7, \
                 $8, $9, $10)",
        // ^ linked only if the opportunity row exists (see the module docs).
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlatformCeilings;
    use chrono::Utc;
    use rust_decimal_macros::dec;
    use spreadforge_common::{Price, Size, TokenId};
    use spreadforge_events::EventBus;
    use spreadforge_orchestrator::LegFill;
    use spreadforge_risk::RiskLimits;

    async fn test_pool() -> Option<sqlx::PgPool> {
        let url = std::env::var("TEST_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .ok()?;
        sqlx::PgPool::connect(&url).await.ok()
    }

    fn state() -> BridgeState {
        let ceilings = PlatformCeilings {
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
        };
        BridgeState::new(EventBus::default(), ceilings, false)
    }

    fn opportunity(version: &str) -> OpportunityRecord {
        OpportunityRecord {
            id: uuid::Uuid::new_v4(),
            relationship_id: "r".into(),
            config_version: version.into(),
            detected_at: Utc::now(),
            probe_size: dec!(10),
            total_leg_cost: dec!(9.5),
            fees: dec!(0.2),
            slippage_buffer: dec!(0),
            safety_buffer: dec!(0),
            settlement_value_total: dec!(10),
            net_edge: dec!(0.3),
            acted_on: true,
        }
    }

    #[tokio::test]
    async fn a_missing_config_row_or_opportunity_never_costs_a_trade_its_history() {
        let Some(pool) = test_pool().await else {
            eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
            return;
        };
        let state = state();
        let version = format!("persist-test-{}", uuid::Uuid::new_v4());
        let mut writer = TradeWriter::new(pool.clone());
        writer
            .write(
                &state,
                &PersistRecord::ConfigVersion {
                    version: version.clone(),
                    generated_at: None,
                    relationship_count: 1,
                    tradable_count: 1,
                },
            )
            .await
            .unwrap();

        // The row disappears after it was written (a database reset; or
        // equally, its first write failed while the database was down).
        sqlx::query("DELETE FROM relationships_config_versions WHERE config_version = $1")
            .bind(&version)
            .execute(&pool)
            .await
            .unwrap();
        let lost = opportunity(&version);
        assert!(writer
            .write(&state, &PersistRecord::Opportunity(lost.clone()))
            .await
            .is_err());
        // The failure makes the writer re-ensure the row: the next record
        // gets through instead of failing on the same key forever.
        let kept = opportunity(&version);
        writer
            .write(&state, &PersistRecord::Opportunity(kept.clone()))
            .await
            .unwrap();

        // A trade whose opportunity row never made it is still written,
        // unlinked, together with its orders and fills.
        let trade_id = uuid::Uuid::new_v4();
        let now = Utc::now();
        let fill = LegFill {
            token_id: TokenId::from("yes"),
            side: Side::Buy,
            avg_price: Price::new(dec!(0.45)).unwrap(),
            size: Size::new(dec!(10)).unwrap(),
            total_cost: dec!(4.5),
            fee: dec!(0.1),
            levels: vec![(
                Price::new(dec!(0.45)).unwrap(),
                Size::new(dec!(10)).unwrap(),
            )],
            level_fees: vec![dec!(0.1)],
            leg: 1,
            filled_at: now,
        };
        writer
            .write(
                &state,
                &PersistRecord::Trade(TradeRecord {
                    trade_id,
                    opportunity_id: lost.id,
                    account_id: spreadforge_events::AccountId::new_v4(),
                    relationship_id: "r".into(),
                    config_version: version.clone(),
                    final_state: "COMPLETE",
                    notional: dec!(4.5),
                    realized_pnl: Some(dec!(0)),
                    opened_at: now,
                    closed_at: now,
                    fills: vec![fill],
                }),
            )
            .await
            .unwrap();
        let linked: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT opportunity_id FROM trades WHERE id = $1")
                .bind(trade_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(linked, None);
        let fills: i64 = sqlx::query_scalar("SELECT count(*) FROM fills WHERE trade_id = $1")
            .bind(trade_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(fills, 1);

        for sql in [
            "DELETE FROM fills WHERE trade_id = $1",
            "DELETE FROM orders WHERE trade_id = $1",
            "DELETE FROM trades WHERE id = $1",
        ] {
            sqlx::query(sql).bind(trade_id).execute(&pool).await.ok();
        }
        sqlx::query("DELETE FROM opportunities WHERE config_version = $1")
            .bind(&version)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM relationships_config_versions WHERE config_version = $1")
            .bind(&version)
            .execute(&pool)
            .await
            .ok();
    }
}
