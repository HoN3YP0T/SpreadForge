//! Compares local state against exchange-reported state and produces the
//! set of corrections needed to make local state match. Exchange state
//! always wins; nothing here ever proposes correcting the exchange to
//! match local state. Pure/deterministic - no I/O.

use crate::local_state::LocalSnapshot;
use crate::wire::ExchangeOrder;
use rust_decimal::Decimal;
use spreadforge_common::{FeedTimestamp, TokenId};
use std::collections::{HashMap, HashSet};

const LIVE_ORDER_STATUSES: &[&str] = &["LIVE", "OPEN", "PENDING"];

fn is_live(status: &str) -> bool {
    LIVE_ORDER_STATUSES.contains(&status.to_ascii_uppercase().as_str())
}

#[derive(Debug, Clone, PartialEq)]
pub enum Correction {
    /// Exchange reports this order as live but local state doesn't know
    /// about it - add it locally.
    AddMissingOrder { order_id: String },
    /// Local state thinks this order is still open but the exchange
    /// doesn't report it as live (filled, cancelled, or simply unknown to
    /// the exchange) - remove it locally.
    RemoveStaleOrder { order_id: String },
    /// Local position for a token disagrees with the exchange-derived
    /// position - local is overwritten with the exchange value.
    PositionCorrected {
        token_id: TokenId,
        local_was: Decimal,
        corrected_to: Decimal,
    },
}

#[derive(Debug, Clone)]
pub struct ReconciliationReport {
    pub corrections: Vec<Correction>,
    pub checked_at: FeedTimestamp,
}

impl ReconciliationReport {
    pub fn is_clean(&self) -> bool {
        self.corrections.is_empty()
    }
}

pub fn reconcile(
    local: &LocalSnapshot,
    exchange_orders: &[ExchangeOrder],
    exchange_positions: &HashMap<TokenId, Decimal>,
) -> ReconciliationReport {
    let mut corrections = Vec::new();

    let exchange_live_ids: HashSet<&str> = exchange_orders
        .iter()
        .filter(|o| is_live(&o.status))
        .map(|o| o.id.as_str())
        .collect();

    for id in &exchange_live_ids {
        if !local.open_order_ids.contains(*id) {
            corrections.push(Correction::AddMissingOrder {
                order_id: id.to_string(),
            });
        }
    }
    for local_id in &local.open_order_ids {
        if !exchange_live_ids.contains(local_id.as_str()) {
            corrections.push(Correction::RemoveStaleOrder {
                order_id: local_id.clone(),
            });
        }
    }

    let mut all_tokens: HashSet<TokenId> = local.positions.keys().cloned().collect();
    all_tokens.extend(exchange_positions.keys().cloned());
    for token_id in all_tokens {
        let local_pos = local.position(&token_id);
        let exchange_pos = exchange_positions
            .get(&token_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        if local_pos != exchange_pos {
            corrections.push(Correction::PositionCorrected {
                token_id,
                local_was: local_pos,
                corrected_to: exchange_pos,
            });
        }
    }

    ReconciliationReport {
        corrections,
        checked_at: FeedTimestamp::now(),
    }
}

/// Applies every correction to `local`, logging each one, so exchange
/// state always overwrites local state and the correction is auditable.
pub fn apply_corrections(local: &mut LocalSnapshot, report: &ReconciliationReport) {
    for correction in &report.corrections {
        match correction {
            Correction::AddMissingOrder { order_id } => {
                tracing::warn!(
                    order_id,
                    "reconciliation: adding order local state was missing"
                );
                local.record_order_submitted(order_id.clone());
            }
            Correction::RemoveStaleOrder { order_id } => {
                tracing::warn!(
                    order_id,
                    "reconciliation: removing order exchange no longer reports as live"
                );
                local.record_order_closed(order_id);
            }
            Correction::PositionCorrected {
                token_id,
                local_was,
                corrected_to,
            } => {
                tracing::warn!(
                    token_id = %token_id,
                    local_was = %local_was,
                    corrected_to = %corrected_to,
                    "reconciliation: correcting local position to match exchange"
                );
                local.positions.insert(token_id.clone(), *corrected_to);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::ExchangeOrder;
    use rust_decimal_macros::dec;

    fn exchange_order(id: &str, status: &str) -> ExchangeOrder {
        ExchangeOrder {
            id: id.into(),
            market: "0xabc".into(),
            asset_id: "tok".into(),
            side: "BUY".into(),
            price: "0.5".into(),
            original_size: "10".into(),
            size_matched: "0".into(),
            outcome: "YES".into(),
            order_type: "GTC".into(),
            status: status.into(),
        }
    }

    #[test]
    fn no_corrections_when_states_agree() {
        let mut local = LocalSnapshot::new();
        local.record_order_submitted("order-1");
        local.apply_fill(TokenId::from("tok"), dec!(10));

        let exchange_orders = vec![exchange_order("order-1", "LIVE")];
        let mut exchange_positions = HashMap::new();
        exchange_positions.insert(TokenId::from("tok"), dec!(10));

        let report = reconcile(&local, &exchange_orders, &exchange_positions);
        assert!(report.is_clean());
    }

    #[test]
    fn exchange_order_local_does_not_know_about_is_added() {
        let local = LocalSnapshot::new();
        let exchange_orders = vec![exchange_order("order-unknown", "LIVE")];
        let report = reconcile(&local, &exchange_orders, &HashMap::new());
        assert_eq!(
            report.corrections,
            vec![Correction::AddMissingOrder {
                order_id: "order-unknown".into()
            }]
        );
    }

    #[test]
    fn local_order_exchange_no_longer_reports_live_is_removed() {
        let mut local = LocalSnapshot::new();
        local.record_order_submitted("order-1");
        // Exchange doesn't even list it (fully filled and archived, say).
        let report = reconcile(&local, &[], &HashMap::new());
        assert_eq!(
            report.corrections,
            vec![Correction::RemoveStaleOrder {
                order_id: "order-1".into()
            }]
        );
    }

    #[test]
    fn local_order_exchange_reports_as_filled_is_removed() {
        let mut local = LocalSnapshot::new();
        local.record_order_submitted("order-1");
        let exchange_orders = vec![exchange_order("order-1", "FILLED")];
        let report = reconcile(&local, &exchange_orders, &HashMap::new());
        assert_eq!(
            report.corrections,
            vec![Correction::RemoveStaleOrder {
                order_id: "order-1".into()
            }]
        );
    }

    #[test]
    fn position_mismatch_is_corrected_to_exchange_value() {
        let mut local = LocalSnapshot::new();
        local.apply_fill(TokenId::from("tok"), dec!(15)); // local thinks 15
        let mut exchange_positions = HashMap::new();
        exchange_positions.insert(TokenId::from("tok"), dec!(10)); // exchange says 10

        let report = reconcile(&local, &[], &exchange_positions);
        assert_eq!(
            report.corrections,
            vec![Correction::PositionCorrected {
                token_id: TokenId::from("tok"),
                local_was: dec!(15),
                corrected_to: dec!(10)
            }]
        );
    }

    #[test]
    fn apply_corrections_makes_exchange_state_win_never_the_reverse() {
        let mut local = LocalSnapshot::new();
        local.apply_fill(TokenId::from("tok"), dec!(15));
        local.record_order_submitted("stale-order");

        let mut exchange_positions = HashMap::new();
        exchange_positions.insert(TokenId::from("tok"), dec!(10));
        let exchange_orders = vec![exchange_order("real-order", "LIVE")];

        let report = reconcile(&local, &exchange_orders, &exchange_positions);
        apply_corrections(&mut local, &report);

        // Local now matches the exchange exactly, not a blend of the two.
        assert_eq!(local.position(&TokenId::from("tok")), dec!(10));
        assert!(local.open_order_ids.contains("real-order"));
        assert!(!local.open_order_ids.contains("stale-order"));

        // Reconciling again is now clean.
        let report2 = reconcile(&local, &exchange_orders, &exchange_positions);
        assert!(report2.is_clean());
    }

    #[test]
    fn missing_position_on_exchange_side_defaults_to_zero() {
        // Exchange doesn't mention this token at all -> treated as flat.
        let mut local = LocalSnapshot::new();
        local.apply_fill(TokenId::from("tok"), dec!(5));
        let report = reconcile(&local, &[], &HashMap::new());
        assert_eq!(
            report.corrections,
            vec![Correction::PositionCorrected {
                token_id: TokenId::from("tok"),
                local_was: dec!(5),
                corrected_to: Decimal::ZERO
            }]
        );
    }
}
