//! Capital-aware position sizing: a pure function of available capital,
//! live book depth, current exposure, and a fixed risk fraction.
//!
//! The key property this is designed for is "scale-up without proportional
//! risk increase": the fixed-fraction term (`available_capital *
//! risk_fraction`) does grow linearly with capital, but the final size is
//! always the *minimum* of that term and three independent hard caps
//! (remaining per-market exposure headroom, live depth, and the risk
//! module's max_order_size). As capital grows, one of those caps
//! eventually binds and position size plateaus - it does not keep growing
//! 1:1 with capital forever, which is what "proportional risk increase"
//! would mean here.

use crate::limits::RiskLimits;
use rust_decimal::Decimal;
use spreadforge_common::Size;

/// Computes the position size for a new trade. All inputs are read-only;
/// this performs no I/O and mutates nothing.
///
/// - `available_capital`: USDC currently free to deploy (not already
///   committed to other open trades).
/// - `live_depth`: the depth-walked size actually available on the book
///   for this trade (e.g. the smallest `filled_size` across legs from
///   `spreadforge_book::vwap_cost`), so sizing never outruns liquidity.
/// - `current_market_exposure`: USDC already committed in this market.
/// - `risk_fraction`: fraction of available capital to risk on one trade,
///   in `(0, 1]`.
pub fn position_size(
    available_capital: Decimal,
    live_depth: Size,
    current_market_exposure: Decimal,
    risk_fraction: Decimal,
    limits: &RiskLimits,
) -> Size {
    if available_capital <= Decimal::ZERO || risk_fraction <= Decimal::ZERO {
        return Size::zero();
    }

    let from_capital = available_capital * risk_fraction;

    let exposure_headroom =
        (limits.max_per_market_exposure - current_market_exposure).max(Decimal::ZERO);

    let capped = from_capital
        .min(exposure_headroom)
        .min(live_depth.raw())
        .min(limits.max_order_size.raw());

    Size::new(capped.max(Decimal::ZERO)).expect("clamped non-negative by construction")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn limits() -> RiskLimits {
        RiskLimits {
            max_order_size: Size::new(dec!(500)).unwrap(),
            max_per_market_exposure: dec!(5000),
            max_per_event_exposure: dec!(15000),
            max_unhedged_notional: dec!(10000),
            max_unhedged_seconds: 30,
            max_concurrent_arb_trades: 10,
            max_open_orders: 50,
            daily_loss_limit: dec!(2000),
        }
    }

    #[test]
    fn small_capital_is_capital_bound() {
        // 1% of 1000 = 10, well under every other cap.
        let size = position_size(
            dec!(1000),
            Size::new(dec!(1000)).unwrap(),
            Decimal::ZERO,
            dec!(0.01),
            &limits(),
        );
        assert_eq!(size.raw(), dec!(10));
    }

    #[test]
    fn scale_up_does_not_increase_risk_proportionally_once_capped() {
        let depth = Size::new(dec!(100_000)).unwrap();
        let l = limits(); // max_order_size = 500

        let size_at_10k = position_size(dec!(10_000), depth, Decimal::ZERO, dec!(0.1), &l); // capital term = 1000, capped at 500
        let size_at_1m = position_size(dec!(1_000_000), depth, Decimal::ZERO, dec!(0.1), &l); // capital term = 100_000, capped at 500

        assert_eq!(size_at_10k.raw(), dec!(500));
        assert_eq!(size_at_1m.raw(), dec!(500));
        // A 100x increase in capital produced a 1x increase in size, not 100x.
        assert_eq!(size_at_1m.raw() / size_at_10k.raw(), Decimal::ONE);
    }

    #[test]
    fn below_the_cap_size_scales_linearly_with_capital() {
        let depth = Size::new(dec!(100_000)).unwrap();
        let l = limits();
        let size_at_1k = position_size(dec!(1_000), depth, Decimal::ZERO, dec!(0.01), &l); // 10
        let size_at_2k = position_size(dec!(2_000), depth, Decimal::ZERO, dec!(0.01), &l); // 20
        assert_eq!(size_at_2k.raw(), size_at_1k.raw() * dec!(2));
    }

    #[test]
    fn live_depth_can_be_the_binding_constraint() {
        let thin_depth = Size::new(dec!(3)).unwrap();
        let size = position_size(
            dec!(1_000_000),
            thin_depth,
            Decimal::ZERO,
            dec!(0.5),
            &limits(),
        );
        assert_eq!(size.raw(), dec!(3));
    }

    #[test]
    fn exposure_headroom_can_be_the_binding_constraint() {
        let l = limits(); // max_per_market_exposure = 5000
        let already_committed = dec!(4990);
        let size = position_size(
            dec!(1_000_000),
            Size::new(dec!(100_000)).unwrap(),
            already_committed,
            dec!(0.5),
            &l,
        );
        assert_eq!(size.raw(), dec!(10));
    }

    #[test]
    fn market_already_at_exposure_limit_yields_zero_size() {
        let l = limits();
        let size = position_size(
            dec!(1_000_000),
            Size::new(dec!(100_000)).unwrap(),
            l.max_per_market_exposure,
            dec!(0.5),
            &l,
        );
        assert_eq!(size.raw(), Decimal::ZERO);
    }

    #[test]
    fn market_over_exposure_limit_yields_zero_not_negative() {
        let l = limits();
        let over_limit = l.max_per_market_exposure + dec!(1000);
        let size = position_size(
            dec!(1_000_000),
            Size::new(dec!(100_000)).unwrap(),
            over_limit,
            dec!(0.5),
            &l,
        );
        assert_eq!(size.raw(), Decimal::ZERO);
    }

    #[test]
    fn zero_available_capital_yields_zero_size() {
        let size = position_size(
            Decimal::ZERO,
            Size::new(dec!(1000)).unwrap(),
            Decimal::ZERO,
            dec!(0.1),
            &limits(),
        );
        assert_eq!(size.raw(), Decimal::ZERO);
    }

    #[test]
    fn zero_risk_fraction_yields_zero_size() {
        let size = position_size(
            dec!(10_000),
            Size::new(dec!(1000)).unwrap(),
            Decimal::ZERO,
            Decimal::ZERO,
            &limits(),
        );
        assert_eq!(size.raw(), Decimal::ZERO);
    }

    #[test]
    fn negative_available_capital_is_treated_as_zero_not_negative_size() {
        let size = position_size(
            dec!(-500),
            Size::new(dec!(1000)).unwrap(),
            Decimal::ZERO,
            dec!(0.1),
            &limits(),
        );
        assert_eq!(size.raw(), Decimal::ZERO);
    }
}
