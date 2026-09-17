//! Risk limits: every field here is a hard pre-trade ceiling, not a
//! soft/advisory target. Deserializable from a versioned parameter file -
//! the same file Phase 10's LIVE-mode gate requires to be present and
//! signed before trading with real funds is allowed to start.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use spreadforge_common::Size;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskLimits {
    pub max_order_size: Size,
    pub max_per_market_exposure: Decimal,
    pub max_per_event_exposure: Decimal,
    pub max_unhedged_notional: Decimal,
    /// Seconds a Leg1-filled/Leg2-unfilled position may remain unhedged
    /// before the risk watchdog forces an unwind.
    pub max_unhedged_seconds: i64,
    pub max_concurrent_arb_trades: u32,
    pub max_open_orders: u32,
    /// Hard daily loss ceiling (positive number of USDC). Once realized
    /// losses for the current UTC day reach this, no new trades are
    /// approved until the day rolls over - this is a trading halt, not an
    /// alert someone has to notice and act on.
    pub daily_loss_limit: Decimal,
}

impl RiskLimits {
    pub fn max_unhedged_duration(&self) -> chrono::Duration {
        chrono::Duration::seconds(self.max_unhedged_seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn round_trips_through_json() {
        let limits = RiskLimits {
            max_order_size: Size::new(dec!(1000)).unwrap(),
            max_per_market_exposure: dec!(5000),
            max_per_event_exposure: dec!(15000),
            max_unhedged_notional: dec!(10000),
            max_unhedged_seconds: 30,
            max_concurrent_arb_trades: 10,
            max_open_orders: 50,
            daily_loss_limit: dec!(2000),
        };
        let json = serde_json::to_string(&limits).unwrap();
        let back: RiskLimits = serde_json::from_str(&json).unwrap();
        assert_eq!(back.max_order_size, limits.max_order_size);
        assert_eq!(back.daily_loss_limit, limits.daily_loss_limit);
    }
}
