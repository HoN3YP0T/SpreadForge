//! Configurable arb-detection knobs. These are exactly the values the
//! Python optimizer (Phase 8) is expected to re-tune and hand back as a new
//! versioned parameter file - never hardcode a "good enough" number here
//! and call it done.

use crate::fees::FeeSchedule;
use rust_decimal::Decimal;

#[derive(Debug, Clone)]
pub struct ArbParams {
    pub fee_schedule: FeeSchedule,
    /// Modeled slippage: expected adverse price movement between detection
    /// and submission, applied as bps of total leg notional. Distinct from
    /// the executable cost itself (already depth-walked) - this covers
    /// latency risk the VWAP snapshot can't see.
    pub slippage_bps: u32,
    /// Extra safety margin required on top of slippage, bps of notional.
    pub safety_buffer_bps: u32,
    /// Minimum net edge (USDC) required before an opportunity is surfaced.
    pub min_net_edge: Decimal,
}

impl ArbParams {
    pub fn notional_buffer(&self, notional: Decimal) -> (Decimal, Decimal) {
        let slippage = notional * Decimal::from(self.slippage_bps) / Decimal::from(10_000);
        let safety = notional * Decimal::from(self.safety_buffer_bps) / Decimal::from(10_000);
        (slippage, safety)
    }
}
