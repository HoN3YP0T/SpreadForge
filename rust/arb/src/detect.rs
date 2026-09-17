//! Net-edge computation. Every leg's cost comes from `BookStore::vwap_cost`
//! (depth-walked), never from `best_bid`/`best_ask` midpoint math - that's
//! the whole point of this module, and it's enforced by construction here
//! (there is no code path that reads a single price level).

use crate::fees::FeeSchedule;
use crate::params::ArbParams;
use crate::relationship::Relationship;
use rust_decimal::Decimal;
use spreadforge_book::BookStore;
use spreadforge_common::{FeedTimestamp, Price, Side, Size, TokenId};

#[derive(Debug, Clone)]
pub struct LegFill {
    pub token_id: TokenId,
    pub filled_size: Size,
    pub total_cost: Decimal,
    pub avg_price: Price,
}

#[derive(Debug, Clone)]
pub struct Opportunity {
    pub relationship_id: String,
    pub probe_size: Size,
    pub leg_fills: Vec<LegFill>,
    pub total_leg_cost: Decimal,
    pub fees: Decimal,
    pub slippage_buffer: Decimal,
    pub safety_buffer: Decimal,
    pub settlement_value_total: Decimal,
    pub net_edge: Decimal,
    pub detected_at: FeedTimestamp,
}

/// Evaluates a single relationship for a "buy every leg" arbitrage: if the
/// combined depth-walked cost of buying `probe_size` of every leg, plus
/// fees, modeled slippage, and the safety buffer, is less than the
/// relationship's settlement value, the complete set is underpriced.
///
/// Returns `None` (not an error) when the relationship isn't currently
/// profitable at `probe_size` or when any leg lacks sufficient depth to
/// fill it - both are normal, expected outcomes on most book deltas.
///
/// Scope note: this only evaluates the order-book-executable direction
/// (buying legs that are already resting on the book). The reverse
/// direction - minting a complete set on-chain via the CTF contract and
/// selling the legs when their combined bid value exceeds 1 - requires a
/// different capital/settlement path (on-chain split, not a CLOB order) and
/// is out of scope here.
pub fn detect_relationship_opportunity(
    relationship: &Relationship,
    book_store: &BookStore,
    params: &ArbParams,
    probe_size: Size,
) -> Option<Opportunity> {
    let settlement_value = relationship.settlement_value_decimal()?;

    let mut leg_fills = Vec::with_capacity(relationship.legs.len());
    let mut total_leg_cost = Decimal::ZERO;
    for leg in &relationship.legs {
        let fill = book_store
            .vwap_cost(&leg.token_id, Side::Buy, probe_size)
            .ok()?;
        total_leg_cost += fill.total_cost;
        leg_fills.push(LegFill {
            token_id: leg.token_id.clone(),
            filled_size: fill.filled_size,
            total_cost: fill.total_cost,
            avg_price: fill.avg_price,
        });
    }

    let settlement_value_total = settlement_value * probe_size.raw();
    let fees = fees_for_legs(&params.fee_schedule, relationship, &leg_fills);
    let (slippage_buffer, safety_buffer) = params.notional_buffer(total_leg_cost);
    let net_edge = settlement_value_total - total_leg_cost - fees - slippage_buffer - safety_buffer;

    if net_edge < params.min_net_edge {
        return None;
    }

    Some(Opportunity {
        relationship_id: relationship.id.clone(),
        probe_size,
        leg_fills,
        total_leg_cost,
        fees,
        slippage_buffer,
        safety_buffer,
        settlement_value_total,
        net_edge,
        detected_at: FeedTimestamp::now(),
    })
}

fn fees_for_legs(
    schedule: &FeeSchedule,
    relationship: &Relationship,
    fills: &[LegFill],
) -> Decimal {
    relationship
        .legs
        .iter()
        .zip(fills)
        .map(|(leg, fill)| {
            schedule.taker_fee(
                Some(&leg.market_condition_id),
                fill.avg_price,
                fill.filled_size,
            )
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relationship::{Leg, RelationshipStatus, RelationshipType};
    use rust_decimal_macros::dec;
    use spreadforge_common::ConditionId;

    fn tight_zero_buffer_params() -> ArbParams {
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

    fn store_with_asks(
        yes_tok: &str,
        yes_ask: Decimal,
        no_tok: &str,
        no_ask: Decimal,
        depth: Decimal,
    ) -> BookStore {
        let mut store = BookStore::new();
        store.apply_snapshot(
            TokenId::from(yes_tok),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(Price::new(yes_ask).unwrap(), Size::new(depth).unwrap())],
            None,
            FeedTimestamp::now(),
        );
        store.apply_snapshot(
            TokenId::from(no_tok),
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
    fn detects_profitable_complement_arb() {
        // YES ask 0.45 + NO ask 0.50 = 0.95 < settlement 1.0 -> profitable
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks("yes", dec!(0.45), "no", dec!(0.50), dec!(100));
        let opp = detect_relationship_opportunity(
            &rel,
            &store,
            &tight_zero_buffer_params(),
            Size::new(dec!(10)).unwrap(),
        );
        let opp = opp.expect("expected an opportunity");
        assert_eq!(opp.total_leg_cost, dec!(9.5)); // 10*0.45 + 10*0.50
        assert_eq!(opp.settlement_value_total, dec!(10.0));
        assert_eq!(opp.net_edge, dec!(0.5));
    }

    #[test]
    fn rejects_unprofitable_complement_arb() {
        // YES ask 0.55 + NO ask 0.50 = 1.05 > settlement 1.0 -> not profitable
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks("yes", dec!(0.55), "no", dec!(0.50), dec!(100));
        let opp = detect_relationship_opportunity(
            &rel,
            &store,
            &tight_zero_buffer_params(),
            Size::new(dec!(10)).unwrap(),
        );
        assert!(opp.is_none());
    }

    #[test]
    fn insufficient_depth_on_any_leg_yields_no_opportunity_not_a_panic() {
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks("yes", dec!(0.45), "no", dec!(0.50), dec!(2)); // only 2 shares deep
        let opp = detect_relationship_opportunity(
            &rel,
            &store,
            &tight_zero_buffer_params(),
            Size::new(dec!(10)).unwrap(),
        );
        assert!(opp.is_none());
    }

    #[test]
    fn thin_book_makes_vwap_diverge_from_midpoint_and_kills_an_otherwise_profitable_trade() {
        // Best-price-only view: YES best ask 0.40, NO best ask 0.50 -> sum
        // 0.90, "looks" very profitable at midpoint/best-price logic.
        // But YES only has 3 shares at 0.40 before jumping to 0.80, so a
        // depth-walked buy of 10 shares costs far more than best-price
        // alone would suggest, and the trade is NOT actually profitable.
        let rel = complement_relationship("yes", "no");
        let mut store = BookStore::new();
        store.apply_snapshot(
            TokenId::from("yes"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![
                (Price::new(dec!(0.40)).unwrap(), Size::new(dec!(3)).unwrap()),
                (Price::new(dec!(0.80)).unwrap(), Size::new(dec!(7)).unwrap()),
            ],
            None,
            FeedTimestamp::now(),
        );
        store.apply_snapshot(
            TokenId::from("no"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(
                Price::new(dec!(0.50)).unwrap(),
                Size::new(dec!(10)).unwrap(),
            )],
            None,
            FeedTimestamp::now(),
        );

        let opp = detect_relationship_opportunity(
            &rel,
            &store,
            &tight_zero_buffer_params(),
            Size::new(dec!(10)).unwrap(),
        );
        // best-price-only cost would be 10*0.40 + 10*0.50 = 9.0 (looks profitable).
        // depth-walked cost is 3*0.40 + 7*0.80 + 10*0.50 = 1.2+5.6+5.0 = 11.8 > settlement 10.0
        assert!(
            opp.is_none(),
            "VWAP-walked cost must kill this trade even though best-price would show a profit"
        );
    }

    #[test]
    fn fees_and_buffers_reduce_net_edge() {
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks("yes", dec!(0.45), "no", dec!(0.50), dec!(100));
        let mut params = tight_zero_buffer_params();
        params.fee_schedule = FeeSchedule::flat(700);
        params.slippage_bps = 10;
        params.safety_buffer_bps = 10;

        let opp =
            detect_relationship_opportunity(&rel, &store, &params, Size::new(dec!(10)).unwrap())
                .unwrap();
        assert!(opp.fees > Decimal::ZERO);
        assert!(opp.slippage_buffer > Decimal::ZERO);
        assert!(opp.safety_buffer > Decimal::ZERO);
        // 0.5 gross edge minus fees/buffers must be strictly less than the
        // zero-fee case's 0.5 net edge.
        assert!(opp.net_edge < dec!(0.5));
    }

    #[test]
    fn min_net_edge_threshold_filters_marginal_opportunities() {
        let rel = complement_relationship("yes", "no");
        let store = store_with_asks("yes", dec!(0.45), "no", dec!(0.50), dec!(100)); // 0.5 edge on size 10
        let mut params = tight_zero_buffer_params();
        params.min_net_edge = dec!(1.0); // require more edge than available
        let opp =
            detect_relationship_opportunity(&rel, &store, &params, Size::new(dec!(10)).unwrap());
        assert!(opp.is_none());
    }
}
