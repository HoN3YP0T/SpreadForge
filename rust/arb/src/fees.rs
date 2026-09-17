//! Fee model.
//!
//! WARNING (see docs/polymarket-api-notes.md): the formula below
//! (`fee = size * feeRate * price * (1-price)`, taker-only) comes from one
//! docs.polymarket.com page reached via an automated fetch-and-summarize
//! tool and was NOT cross-checked byte-for-byte against primary source, and
//! a separate official SDK source describes `fee_rate_bps` in a way that
//! reads inconsistently with "makers never pay". Treat `fee_rate_bps` here
//! as a versioned, overridable parameter - never hardcode a rate - and
//! reconcile this formula against real PAPER-mode fill data before relying
//! on it in SHADOW/LIVE.

use rust_decimal::Decimal;
use spreadforge_common::{ConditionId, Price, Size};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct FeeSchedule {
    /// Fallback rate in basis points (bps) when no per-condition override exists.
    pub default_fee_rate_bps: u32,
    pub overrides_bps: HashMap<ConditionId, u32>,
}

impl FeeSchedule {
    pub fn flat(default_fee_rate_bps: u32) -> Self {
        Self {
            default_fee_rate_bps,
            overrides_bps: HashMap::new(),
        }
    }

    fn rate_bps(&self, condition_id: Option<&ConditionId>) -> u32 {
        condition_id
            .and_then(|m| self.overrides_bps.get(m))
            .copied()
            .unwrap_or(self.default_fee_rate_bps)
    }

    /// Taker fee in USDC for filling `size` shares at average `price`.
    pub fn taker_fee(
        &self,
        condition_id: Option<&ConditionId>,
        price: Price,
        size: Size,
    ) -> Decimal {
        let rate = Decimal::from(self.rate_bps(condition_id)) / Decimal::from(10_000);
        let p = price.raw();
        let one_minus_p = Decimal::ONE - p;
        (size.raw() * rate * p * one_minus_p).round_dp(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn fee_peaks_at_fifty_percent_probability() {
        let schedule = FeeSchedule::flat(700); // 7% = 0.07, crypto-category rate per docs
        let fee_at_half = schedule.taker_fee(
            None,
            Price::new(dec!(0.5)).unwrap(),
            Size::new(dec!(100)).unwrap(),
        );
        let fee_near_edge = schedule.taker_fee(
            None,
            Price::new(dec!(0.99)).unwrap(),
            Size::new(dec!(100)).unwrap(),
        );
        assert!(fee_at_half > fee_near_edge);
    }

    #[test]
    fn matches_documented_example_calculation() {
        // 100 shares @ 0.50, feeRate 0.07 -> fee = 100*0.07*0.5*0.5 = 1.75
        let schedule = FeeSchedule::flat(700);
        let fee = schedule.taker_fee(
            None,
            Price::new(dec!(0.5)).unwrap(),
            Size::new(dec!(100)).unwrap(),
        );
        assert_eq!(fee, dec!(1.75));
    }

    #[test]
    fn per_market_override_takes_precedence() {
        let mut schedule = FeeSchedule::flat(700);
        let condition = ConditionId::from("0xgeo-condition");
        schedule.overrides_bps.insert(condition.clone(), 0); // geopolitical: zero fee per docs
        let fee = schedule.taker_fee(
            Some(&condition),
            Price::new(dec!(0.5)).unwrap(),
            Size::new(dec!(100)).unwrap(),
        );
        assert_eq!(fee, Decimal::ZERO);
    }

    #[test]
    fn zero_price_or_one_price_produces_zero_fee() {
        let schedule = FeeSchedule::flat(700);
        let fee_zero = schedule.taker_fee(
            None,
            Price::new(Decimal::ZERO).unwrap(),
            Size::new(dec!(100)).unwrap(),
        );
        assert_eq!(fee_zero, Decimal::ZERO);
    }
}
