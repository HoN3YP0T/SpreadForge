//! What the hot path currently believes its own orders/positions are -
//! built up from the execution state machine's own fills and user
//! WebSocket fill events between reconciliation passes. This is the "local
//! state" side of "exchange state wins on mismatch, never the reverse."

use rust_decimal::Decimal;
use spreadforge_common::TokenId;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default, Clone)]
pub struct LocalSnapshot {
    pub open_order_ids: HashSet<String>,
    pub positions: HashMap<TokenId, Decimal>,
}

impl LocalSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_order_submitted(&mut self, order_id: impl Into<String>) {
        self.open_order_ids.insert(order_id.into());
    }

    pub fn record_order_closed(&mut self, order_id: &str) {
        self.open_order_ids.remove(order_id);
    }

    /// Applies a fill event (from the user WS channel or a gateway ack) to
    /// the local position view. `signed_size` is positive for a buy fill,
    /// negative for a sell fill.
    pub fn apply_fill(&mut self, token_id: TokenId, signed_size: Decimal) {
        *self.positions.entry(token_id).or_insert(Decimal::ZERO) += signed_size;
    }

    pub fn position(&self, token_id: &TokenId) -> Decimal {
        self.positions
            .get(token_id)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn fills_accumulate_into_a_net_position() {
        let mut snap = LocalSnapshot::new();
        let tok = TokenId::from("tok");
        snap.apply_fill(tok.clone(), dec!(10));
        snap.apply_fill(tok.clone(), dec!(-3));
        assert_eq!(snap.position(&tok), dec!(7));
    }

    #[test]
    fn order_lifecycle_tracked_in_open_set() {
        let mut snap = LocalSnapshot::new();
        snap.record_order_submitted("order-1");
        assert!(snap.open_order_ids.contains("order-1"));
        snap.record_order_closed("order-1");
        assert!(!snap.open_order_ids.contains("order-1"));
    }
}
