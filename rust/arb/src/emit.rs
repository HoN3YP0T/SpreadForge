//! Event-emitting wrappers around this crate's detection functions.
//!
//! Nothing in this file changes any decision - each function here calls
//! straight through to the unchanged function in `detect.rs`/`dispatch.rs`
//! and only adds a `bus.publish(...)` call based on the result that
//! function already computed. No existing file in this crate is modified
//! for this - `detect.rs`, `dispatch.rs`, `index.rs`, `fees.rs`, and
//! `params.rs` are untouched by the dashboard extension.

use crate::detect::{detect_relationship_opportunity, Opportunity};
use crate::dispatch::recompute_for_token;
use crate::index::RelationshipIndex;
use crate::params::ArbParams;
use crate::relationship::Relationship;
use spreadforge_book::BookStore;
use spreadforge_common::{FeedTimestamp, Size, TokenId};
use spreadforge_events::{AccountId, Event, EventBus};

/// Same as `detect_relationship_opportunity`, plus a bus publish. The
/// rejection reason is necessarily coarse here (this wrapper only sees the
/// `None`/`Some` outcome, not detect.rs's internal branch) - a richer
/// per-cause breakdown belongs to the dashboard's own opportunity-scanner
/// computation (step 6), not to this observability hook.
pub fn detect_relationship_opportunity_emit(
    relationship: &Relationship,
    book_store: &BookStore,
    params: &ArbParams,
    probe_size: Size,
    bus: &EventBus,
) -> Option<Opportunity> {
    let result = detect_relationship_opportunity(relationship, book_store, params, probe_size);
    let at = FeedTimestamp::now().inner();
    match &result {
        Some(opp) => bus.publish(Event::OpportunityFound {
            opportunity_id: opp.relationship_id.clone(),
            relationship_id: relationship.id.clone(),
            account_id: None,
            probe_size: probe_size.to_string(),
            net_edge: opp.net_edge.to_string(),
            detail: None,
            at,
        }),
        None => bus.publish(Event::OpportunityRejected {
            relationship_id: relationship.id.clone(),
            reason: "not profitable (or insufficient depth) at current probe size".to_string(),
            stage: None,
            account_id: None,
            net_edge: None,
            at,
        }),
    }
    result
}

/// Same as `recompute_for_token`, plus one `OpportunityFound` publish per
/// surviving opportunity.
pub fn recompute_for_token_emit(
    index: &RelationshipIndex,
    book_store: &BookStore,
    token_id: &TokenId,
    params: &ArbParams,
    probe_size: Size,
    bus: &EventBus,
) -> Vec<Opportunity> {
    let opportunities = recompute_for_token(index, book_store, token_id, params, probe_size);
    let at = FeedTimestamp::now().inner();
    for opp in &opportunities {
        bus.publish(Event::OpportunityFound {
            opportunity_id: opp.relationship_id.clone(),
            relationship_id: opp.relationship_id.clone(),
            account_id: None::<AccountId>,
            probe_size: probe_size.to_string(),
            net_edge: opp.net_edge.to_string(),
            detail: None,
            at,
        });
    }
    opportunities
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fees::FeeSchedule;
    use crate::relationship::{Leg, RelationshipStatus, RelationshipType};
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;
    use spreadforge_common::{ConditionId, Price};

    fn params() -> ArbParams {
        ArbParams {
            fee_schedule: FeeSchedule::flat(0),
            slippage_bps: 0,
            safety_buffer_bps: 0,
            min_net_edge: Decimal::ZERO,
        }
    }

    fn complement_relationship(yes_tok: &str, no_tok: &str) -> Relationship {
        Relationship {
            id: "rel_1".into(),
            kind: RelationshipType::YesNoComplement,
            status: RelationshipStatus::Tradable,
            legs: vec![
                Leg {
                    token_id: TokenId::from(yes_tok),
                    outcome: "YES".into(),
                    market_condition_id: ConditionId::from("0xabc"),
                    market_slug: None,
                },
                Leg {
                    token_id: TokenId::from(no_tok),
                    outcome: "NO".into(),
                    market_condition_id: ConditionId::from("0xabc"),
                    market_slug: None,
                },
            ],
            settlement_value: "1.0".into(),
        }
    }

    fn store_with_asks(yes_ask: Decimal, no_ask: Decimal, depth: Decimal) -> BookStore {
        let mut store = BookStore::new();
        store.apply_snapshot(
            TokenId::from("yes"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(Price::new(yes_ask).unwrap(), Size::new(depth).unwrap())],
            None,
            FeedTimestamp::now(),
        );
        store.apply_snapshot(
            TokenId::from("no"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(Price::new(no_ask).unwrap(), Size::new(depth).unwrap())],
            None,
            FeedTimestamp::now(),
        );
        store
    }

    #[test]
    fn emits_opportunity_found_and_still_returns_the_same_result_as_the_unwrapped_function() {
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks(dec!(0.45), dec!(0.50), dec!(100));
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let direct =
            detect_relationship_opportunity(&rel, &store, &params(), Size::new(dec!(10)).unwrap());
        let via_emit = detect_relationship_opportunity_emit(
            &rel,
            &store,
            &params(),
            Size::new(dec!(10)).unwrap(),
            &bus,
        );

        assert_eq!(direct.map(|o| o.net_edge), via_emit.map(|o| o.net_edge));
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, Event::OpportunityFound { .. }));
    }

    #[test]
    fn emits_opportunity_rejected_when_unprofitable() {
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks(dec!(0.60), dec!(0.55), dec!(100)); // sums > 1.0
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let result = detect_relationship_opportunity_emit(
            &rel,
            &store,
            &params(),
            Size::new(dec!(10)).unwrap(),
            &bus,
        );
        assert!(result.is_none());
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, Event::OpportunityRejected { .. }));
    }

    #[test]
    fn recompute_for_token_emit_publishes_one_event_per_surviving_opportunity() {
        let r1 = complement_relationship("yes", "no");
        let config = crate::relationship::RelationshipConfig {
            version: "v1".into(),
            relationships: vec![r1],
        };
        let index = RelationshipIndex::from_config(config);
        let store = store_with_asks(dec!(0.45), dec!(0.50), dec!(100));
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let opps = recompute_for_token_emit(
            &index,
            &store,
            &TokenId::from("yes"),
            &params(),
            Size::new(dec!(10)).unwrap(),
            &bus,
        );
        assert_eq!(opps.len(), 1);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::OpportunityFound { .. }
        ));
        assert!(rx.try_recv().is_err()); // exactly one event, not more
    }
}
