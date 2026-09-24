//! Strategy knobs the running loop reads *live* - changing them (e.g. via
//! the dashboard's `StrategySetThresholds`) takes effect on the very next
//! evaluation, so what an operator sees configured is always what the loop
//! is actually using. Before this existed the loop captured its parameters
//! once at startup and dashboard threshold changes were stored but ignored.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use spreadforge_arb::{ArbParams, FeeSchedule};
use spreadforge_common::Size;
use std::sync::{Arc, RwLock};

/// Fixed extra margin (bps of notional) on top of the slippage buffer - not
/// currently exposed as a dashboard threshold.
pub const SAFETY_BUFFER_BPS: u32 = 25;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategySettings {
    /// Minimum net edge (USDC, after fees and buffers) to act on.
    pub min_net_edge: Decimal,
    /// Modeled slippage buffer, bps of total leg notional, deducted from
    /// the edge before it is compared to `min_net_edge`.
    pub slippage_bps: u32,
    /// A leg whose book is *not* confirmed current by a healthy live
    /// subscription (see `gates::leg_book_check`) and is older than this is
    /// not traded on.
    pub max_book_age_ms: i64,
    /// Upper bound on the size probed/traded per leg (shares).
    pub max_order_size: Decimal,
    /// The probe may take at most this percentage of the visible depth on
    /// the levels it walks, per leg - a guard against "fills" that only
    /// work because the whole visible book is assumed to be ours.
    pub max_participation_pct: Decimal,
}

impl Default for StrategySettings {
    fn default() -> Self {
        Self {
            min_net_edge: Decimal::new(1, 2), // 0.01
            slippage_bps: 50,
            max_book_age_ms: 5_000,
            max_order_size: Decimal::from(1000),
            max_participation_pct: Decimal::from(50),
        }
    }
}

impl StrategySettings {
    pub fn arb_params(&self, fee_schedule: &FeeSchedule) -> ArbParams {
        ArbParams {
            fee_schedule: fee_schedule.clone(),
            slippage_bps: self.slippage_bps,
            safety_buffer_bps: SAFETY_BUFFER_BPS,
            min_net_edge: self.min_net_edge,
        }
    }

    /// The configured probe size, capped by `max_order_size`. `None` if the
    /// cap leaves nothing to probe (a zero/negative `max_order_size`).
    pub fn effective_probe_size(&self, configured: Size) -> Option<Size> {
        let capped = configured.raw().min(self.max_order_size);
        if capped <= Decimal::ZERO {
            return None;
        }
        Size::new(capped).ok()
    }
}

/// Shared handle: the bridge writes, the loop reads a clone per batch.
pub type SharedStrategy = Arc<RwLock<StrategySettings>>;

pub fn shared_strategy(settings: StrategySettings) -> SharedStrategy {
    Arc::new(RwLock::new(settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn probe_size_is_capped_by_max_order_size() {
        let s = StrategySettings {
            max_order_size: dec!(4),
            ..Default::default()
        };
        assert_eq!(
            s.effective_probe_size(Size::new(dec!(10)).unwrap())
                .unwrap()
                .raw(),
            dec!(4)
        );
        let zero = StrategySettings {
            max_order_size: Decimal::ZERO,
            ..Default::default()
        };
        assert!(zero
            .effective_probe_size(Size::new(dec!(10)).unwrap())
            .is_none());
    }

    #[test]
    fn arb_params_reflect_the_live_settings() {
        let s = StrategySettings {
            min_net_edge: dec!(0.5),
            slippage_bps: 7,
            ..Default::default()
        };
        let p = s.arb_params(&FeeSchedule::flat(100));
        assert_eq!(p.min_net_edge, dec!(0.5));
        assert_eq!(p.slippage_bps, 7);
        assert_eq!(p.safety_buffer_bps, SAFETY_BUFFER_BPS);
        assert_eq!(p.fee_schedule.default_fee_rate_bps, 100);
    }
}
