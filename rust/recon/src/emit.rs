//! Event-emitting wrapper around `reconcile()`. Calls the unchanged
//! function and only adds a `bus.publish(...)` based on its result -
//! `reconcile.rs`, `positions.rs`, `client.rs`, and `auth.rs` are
//! untouched.

use crate::local_state::LocalSnapshot;
use crate::reconcile::{reconcile, ReconciliationReport};
use crate::wire::ExchangeOrder;
use rust_decimal::Decimal;
use spreadforge_common::TokenId;
use spreadforge_events::{AccountId, Event, EventBus};
use std::collections::HashMap;

pub fn reconcile_emit(
    local: &LocalSnapshot,
    exchange_orders: &[ExchangeOrder],
    exchange_positions: &HashMap<TokenId, Decimal>,
    account_id: AccountId,
    bus: &EventBus,
) -> ReconciliationReport {
    let report = reconcile(local, exchange_orders, exchange_positions);
    bus.publish(Event::ReconciliationResult {
        account_id,
        corrections: report.corrections.len(),
        clean: report.is_clean(),
        at: report.checked_at.inner(),
    });
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn reconcile_emit_publishes_clean_result_matching_the_unwrapped_function() {
        let local = LocalSnapshot::new();
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let report = reconcile_emit(&local, &[], &HashMap::new(), AccountId::new_v4(), &bus);
        assert!(report.is_clean());
        match rx.try_recv().unwrap() {
            Event::ReconciliationResult {
                clean, corrections, ..
            } => {
                assert!(clean);
                assert_eq!(corrections, 0);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn reconcile_emit_publishes_correction_count_on_mismatch() {
        let mut local = LocalSnapshot::new();
        local.apply_fill(TokenId::from("tok"), dec!(15));
        let mut exchange_positions = HashMap::new();
        exchange_positions.insert(TokenId::from("tok"), dec!(10));
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let report = reconcile_emit(&local, &[], &exchange_positions, AccountId::new_v4(), &bus);
        assert!(!report.is_clean());
        match rx.try_recv().unwrap() {
            Event::ReconciliationResult {
                clean, corrections, ..
            } => {
                assert!(!clean);
                assert_eq!(corrections, 1);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
}
