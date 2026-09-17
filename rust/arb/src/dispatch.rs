//! Entry point called on every book delta: recompute only the relationships
//! that include the token that just changed, not the whole relationship set.

use crate::detect::{detect_relationship_opportunity, Opportunity};
use crate::index::RelationshipIndex;
use crate::params::ArbParams;
use spreadforge_book::BookStore;
use spreadforge_common::{Size, TokenId};

pub fn recompute_for_token(
    index: &RelationshipIndex,
    book_store: &BookStore,
    token_id: &TokenId,
    params: &ArbParams,
    probe_size: Size,
) -> Vec<Opportunity> {
    index
        .relationships_for_token(token_id)
        .filter_map(|rel| detect_relationship_opportunity(rel, book_store, params, probe_size))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fees::FeeSchedule;
    use crate::relationship::{
        Leg, Relationship, RelationshipConfig, RelationshipStatus, RelationshipType,
    };
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;
    use spreadforge_book::BookStore;
    use spreadforge_common::{ConditionId, FeedTimestamp, Price};

    fn rel(id: &str, legs: &[&str]) -> Relationship {
        Relationship {
            id: id.into(),
            kind: RelationshipType::YesNoComplement,
            status: RelationshipStatus::Tradable,
            legs: legs
                .iter()
                .map(|t| Leg {
                    token_id: TokenId::from(*t),
                    outcome: "YES".into(),
                    market_condition_id: ConditionId::from("0xabc"),
                    market_slug: None,
                })
                .collect(),
            settlement_value: "1.0".into(),
        }
    }

    fn params() -> ArbParams {
        ArbParams {
            fee_schedule: FeeSchedule::flat(0),
            slippage_bps: 0,
            safety_buffer_bps: 0,
            min_net_edge: Decimal::ZERO,
        }
    }

    fn seed_ask(store: &mut BookStore, token: &str, price: Decimal, size: Decimal) {
        store.apply_snapshot(
            TokenId::from(token),
            Price::new(dec!(0.01)).unwrap(),
            spreadforge_common::Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(
                Price::new(price).unwrap(),
                spreadforge_common::Size::new(size).unwrap(),
            )],
            None,
            FeedTimestamp::now(),
        );
    }

    #[test]
    fn only_relationships_touching_the_updated_token_are_recomputed() {
        let config = RelationshipConfig {
            version: "v1".into(),
            relationships: vec![rel("r1", &["a", "b"]), rel("r2", &["c", "d"])],
        };
        let index = RelationshipIndex::from_config(config);

        let mut store = BookStore::new();
        seed_ask(&mut store, "a", dec!(0.40), dec!(100));
        seed_ask(&mut store, "b", dec!(0.40), dec!(100));
        seed_ask(&mut store, "c", dec!(0.40), dec!(100));
        seed_ask(&mut store, "d", dec!(0.40), dec!(100));

        let opps = recompute_for_token(
            &index,
            &store,
            &TokenId::from("a"),
            &params(),
            Size::new(dec!(10)).unwrap(),
        );
        assert_eq!(opps.len(), 1);
        assert_eq!(opps[0].relationship_id, "r1");
    }

    #[test]
    fn unrelated_token_update_produces_no_opportunities() {
        let config = RelationshipConfig {
            version: "v1".into(),
            relationships: vec![rel("r1", &["a", "b"])],
        };
        let index = RelationshipIndex::from_config(config);
        let store = BookStore::new();
        let opps = recompute_for_token(
            &index,
            &store,
            &TokenId::from("unrelated"),
            &params(),
            Size::new(dec!(10)).unwrap(),
        );
        assert!(opps.is_empty());
    }
}
