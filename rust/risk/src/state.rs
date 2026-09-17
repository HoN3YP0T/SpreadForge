//! In-memory (RAM-only) risk state: current exposure per market/event, open
//! trades with their unhedged notional and open time, open order count,
//! concurrent trade count, and the running daily P&L used for the daily
//! loss halt. Updated by the execution engine as trades progress; never
//! touches a database.

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use spreadforge_common::{ConditionId, FeedTimestamp};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct OpenTrade {
    pub market_condition_id: ConditionId,
    pub event_id: String,
    pub notional: Decimal,
    pub opened_at: FeedTimestamp,
}

#[derive(Debug)]
pub struct RiskState {
    market_exposure: HashMap<ConditionId, Decimal>,
    event_exposure: HashMap<String, Decimal>,
    open_trades: HashMap<Uuid, OpenTrade>,
    open_orders: u32,
    daily_net_pnl: Decimal,
    daily_pnl_day: NaiveDate,
}

impl RiskState {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            market_exposure: HashMap::new(),
            event_exposure: HashMap::new(),
            open_trades: HashMap::new(),
            open_orders: 0,
            daily_net_pnl: Decimal::ZERO,
            daily_pnl_day: now.date_naive(),
        }
    }

    pub fn market_exposure(&self, market: &ConditionId) -> Decimal {
        self.market_exposure
            .get(market)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }

    pub fn event_exposure(&self, event_id: &str) -> Decimal {
        self.event_exposure
            .get(event_id)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }

    pub fn total_unhedged_notional(&self) -> Decimal {
        self.open_trades.values().map(|t| t.notional).sum()
    }

    pub fn concurrent_trades(&self) -> u32 {
        self.open_trades.len() as u32
    }

    pub fn open_orders(&self) -> u32 {
        self.open_orders
    }

    pub fn daily_net_pnl(&self, now: DateTime<Utc>) -> Decimal {
        if now.date_naive() != self.daily_pnl_day {
            Decimal::ZERO
        } else {
            self.daily_net_pnl
        }
    }

    fn roll_day_if_needed(&mut self, now: DateTime<Utc>) {
        let today = now.date_naive();
        if today != self.daily_pnl_day {
            self.daily_pnl_day = today;
            self.daily_net_pnl = Decimal::ZERO;
        }
    }

    /// Records that `trade_id` now has unhedged exposure (e.g. Leg1 filled).
    /// `open_orders_delta` lets the caller account for however many
    /// resting orders this trade currently has out (typically 1 or 2).
    pub fn open_trade(
        &mut self,
        trade_id: Uuid,
        market_condition_id: ConditionId,
        event_id: String,
        notional: Decimal,
        opened_at: FeedTimestamp,
        open_orders_delta: u32,
    ) {
        *self
            .market_exposure
            .entry(market_condition_id.clone())
            .or_insert(Decimal::ZERO) += notional;
        *self
            .event_exposure
            .entry(event_id.clone())
            .or_insert(Decimal::ZERO) += notional;
        self.open_orders += open_orders_delta;
        self.open_trades.insert(
            trade_id,
            OpenTrade {
                market_condition_id,
                event_id,
                notional,
                opened_at,
            },
        );
    }

    /// Closes a trade (hedged, unwound, or rejected before fill), releasing
    /// its exposure and order-count contribution, and applies its realized
    /// P&L (negative = loss) to the daily counter.
    pub fn close_trade(
        &mut self,
        trade_id: Uuid,
        realized_pnl: Decimal,
        now: DateTime<Utc>,
        open_orders_delta: u32,
    ) {
        self.roll_day_if_needed(now);
        if let Some(trade) = self.open_trades.remove(&trade_id) {
            if let Some(v) = self.market_exposure.get_mut(&trade.market_condition_id) {
                *v -= trade.notional;
            }
            if let Some(v) = self.event_exposure.get_mut(&trade.event_id) {
                *v -= trade.notional;
            }
        }
        self.open_orders = self.open_orders.saturating_sub(open_orders_delta);
        self.daily_net_pnl += realized_pnl;
    }

    pub fn open_trade_ids_exceeding_unhedged_time(
        &self,
        now: FeedTimestamp,
        max_unhedged: chrono::Duration,
    ) -> Vec<Uuid> {
        self.open_trades
            .iter()
            .filter(|(_, t)| now.elapsed_since(t.opened_at) > max_unhedged)
            .map(|(id, _)| *id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn condition(id: &str) -> ConditionId {
        ConditionId::from(id)
    }

    #[test]
    fn opening_a_trade_increases_exposure_and_counts() {
        let mut state = RiskState::new(Utc::now());
        let id = Uuid::new_v4();
        state.open_trade(
            id,
            condition("0xabc"),
            "evt1".into(),
            dec!(500),
            FeedTimestamp::now(),
            2,
        );
        assert_eq!(state.market_exposure(&condition("0xabc")), dec!(500));
        assert_eq!(state.event_exposure("evt1"), dec!(500));
        assert_eq!(state.total_unhedged_notional(), dec!(500));
        assert_eq!(state.concurrent_trades(), 1);
        assert_eq!(state.open_orders(), 2);
    }

    #[test]
    fn closing_a_trade_releases_exposure_and_applies_pnl() {
        let mut state = RiskState::new(Utc::now());
        let id = Uuid::new_v4();
        state.open_trade(
            id,
            condition("0xabc"),
            "evt1".into(),
            dec!(500),
            FeedTimestamp::now(),
            2,
        );
        state.close_trade(id, dec!(-20), Utc::now(), 2);
        assert_eq!(state.market_exposure(&condition("0xabc")), Decimal::ZERO);
        assert_eq!(state.total_unhedged_notional(), Decimal::ZERO);
        assert_eq!(state.concurrent_trades(), 0);
        assert_eq!(state.open_orders(), 0);
        assert_eq!(state.daily_net_pnl(Utc::now()), dec!(-20));
    }

    #[test]
    fn multiple_trades_in_same_market_accumulate_exposure() {
        let mut state = RiskState::new(Utc::now());
        state.open_trade(
            Uuid::new_v4(),
            condition("0xabc"),
            "evt1".into(),
            dec!(300),
            FeedTimestamp::now(),
            2,
        );
        state.open_trade(
            Uuid::new_v4(),
            condition("0xabc"),
            "evt1".into(),
            dec!(200),
            FeedTimestamp::now(),
            2,
        );
        assert_eq!(state.market_exposure(&condition("0xabc")), dec!(500));
        assert_eq!(state.concurrent_trades(), 2);
    }

    #[test]
    fn daily_pnl_resets_on_a_new_day() {
        let mut state = RiskState::new(Utc::now());
        let id = Uuid::new_v4();
        state.open_trade(
            id,
            condition("0xabc"),
            "evt1".into(),
            dec!(500),
            FeedTimestamp::now(),
            2,
        );
        state.close_trade(id, dec!(-100), Utc::now(), 2);
        assert_eq!(state.daily_net_pnl(Utc::now()), dec!(-100));

        let tomorrow = Utc::now() + chrono::Duration::days(1);
        assert_eq!(state.daily_net_pnl(tomorrow), Decimal::ZERO);
    }

    #[test]
    fn unhedged_time_violation_detection() {
        let mut state = RiskState::new(Utc::now());
        let id = Uuid::new_v4();
        let opened_at = FeedTimestamp::now();
        state.open_trade(
            id,
            condition("0xabc"),
            "evt1".into(),
            dec!(500),
            opened_at,
            1,
        );

        std::thread::sleep(std::time::Duration::from_millis(5));
        let now = FeedTimestamp::now();

        let violations =
            state.open_trade_ids_exceeding_unhedged_time(now, chrono::Duration::milliseconds(1));
        assert_eq!(violations, vec![id]);

        let none = state.open_trade_ids_exceeding_unhedged_time(now, chrono::Duration::seconds(60));
        assert!(none.is_empty());
    }
}
