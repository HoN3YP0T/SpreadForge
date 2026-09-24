//! Validation that must pass before a detected opportunity is believed,
//! let alone traded: is the data it was computed from actually current and
//! self-consistent, and is the probe something the real venue would accept?
//! Each check returns a specific, human-readable reason on failure so the
//! dashboard can show *why* an opportunity was not acted on.
//!
//! Also home to load-time validation of the relationships file itself.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use spreadforge_arb::{Opportunity, Relationship};
use spreadforge_book::{BookStore, OrderBook};
use spreadforge_common::{Side, Size, TokenId};
use spreadforge_feed::FeedStatus;
use std::collections::HashSet;

/// How current one leg's book is, as reported alongside an opportunity.
#[derive(Debug, Clone, PartialEq)]
pub struct LegBookState {
    pub age_ms: i64,
    /// Updated since the current (healthy) WS connection was established -
    /// every change since has been pushed to us and consistency-checked, so
    /// the book is current regardless of how long ago it last changed.
    pub confirmed_live: bool,
}

/// The feed itself must be healthy before *any* book is trusted.
pub fn feed_gate(feed: &FeedStatus, now_ms: i64) -> Result<(), String> {
    if feed.is_healthy(now_ms) {
        return Ok(());
    }
    let snap = feed.snapshot();
    if !snap.connected {
        Err("market data feed is disconnected".into())
    } else {
        Err(format!(
            "market data feed silent for {}ms (connection presumed unhealthy)",
            snap.last_message_age_ms.unwrap_or(-1)
        ))
    }
}

pub fn leg_book_state(book: &OrderBook, feed: &FeedStatus, now: DateTime<Utc>) -> LegBookState {
    let last = book.last_update.inner();
    let age_ms = (now - last).num_milliseconds().max(0);
    let confirmed_live = feed.is_healthy(now.timestamp_millis())
        && feed
            .connected_since_ms()
            .map(|since| last.timestamp_millis() >= since)
            .unwrap_or(false);
    LegBookState {
        age_ms,
        confirmed_live,
    }
}

/// Book-level checks for one leg: present, fresh (or live-confirmed), not
/// crossed, and able to accept an order of `probe_size`.
pub fn leg_book_check(
    store: &BookStore,
    token: &TokenId,
    feed: &FeedStatus,
    now: DateTime<Utc>,
    max_book_age_ms: i64,
    probe_size: Size,
) -> Result<LegBookState, String> {
    let book = store
        .get(token)
        .ok_or_else(|| format!("no order book for token {token}"))?;
    let state = leg_book_state(book, feed, now);
    if !state.confirmed_live && state.age_ms > max_book_age_ms {
        return Err(format!(
            "stale book for token {token}: last update {}ms ago (max {max_book_age_ms}ms) \
             and not confirmed by the live feed",
            state.age_ms
        ));
    }
    if let (Some((bid, _)), Some((ask, _))) = (book.best_bid(), book.best_ask()) {
        if bid >= ask {
            return Err(format!(
                "crossed book for token {token}: best bid {bid} >= best ask {ask} (inconsistent data)"
            ));
        }
    }
    if !book.min_order_size.is_zero() && probe_size < book.min_order_size {
        return Err(format!(
            "probe size {probe_size} is below token {token}'s exchange minimum order size {}",
            book.min_order_size
        ));
    }
    Ok(state)
}

/// Visible depth (shares) on the levels a taker order of `size` would walk,
/// i.e. every level up to and including the last one it touches.
pub fn walked_depth(book: &OrderBook, taker_side: Side, size: Size) -> Decimal {
    let levels: Box<dyn Iterator<Item = _>> = match taker_side {
        Side::Buy => Box::new(book.asks.walk_asks()),
        Side::Sell => Box::new(book.bids.walk_bids()),
    };
    let mut remaining = size.raw();
    let mut depth = Decimal::ZERO;
    for (_, level) in levels {
        depth += level.raw();
        remaining -= level.raw();
        if remaining <= Decimal::ZERO {
            break;
        }
    }
    depth
}

/// Each leg's probe may be at most `max_participation_pct` of the depth on
/// the levels it walks.
pub fn participation_gate(
    store: &BookStore,
    opp: &Opportunity,
    max_participation_pct: Decimal,
) -> Result<(), String> {
    for leg in &opp.leg_fills {
        let Some(book) = store.get(&leg.token_id) else {
            return Err(format!("no order book for token {}", leg.token_id));
        };
        let depth = walked_depth(book, Side::Buy, opp.probe_size);
        if depth.is_zero() {
            return Err(format!("no ask depth for token {}", leg.token_id));
        }
        let pct = opp.probe_size.raw() / depth * Decimal::from(100);
        if pct > max_participation_pct {
            return Err(format!(
                "probe {} would take {:.1}% of the visible depth walked on token {} (max {}%)",
                opp.probe_size,
                pct,
                leg.token_id,
                max_participation_pct.normalize()
            ));
        }
    }
    Ok(())
}

/// Why a relationship in the file was refused at load time.
#[derive(Debug, Clone, PartialEq)]
pub struct InvalidRelationship {
    pub id: String,
    pub reason: String,
}

/// Structural sanity checks on a TRADABLE relationship - the arb index
/// trusts the file's `status` field, so this is the last line of defence
/// against a malformed or hand-edited entry turning into "free money".
pub fn validate_relationship(rel: &Relationship) -> Result<(), String> {
    if rel.legs.len() < 2 {
        return Err(format!(
            "has {} leg(s); at least 2 required",
            rel.legs.len()
        ));
    }
    let mut seen = HashSet::new();
    for leg in &rel.legs {
        if leg.token_id.as_str().trim().is_empty() {
            return Err("has a leg with an empty token_id".into());
        }
        if !seen.insert(leg.token_id.clone()) {
            return Err(format!("lists token {} more than once", leg.token_id));
        }
    }
    let Some(settlement) = rel.settlement_value_decimal() else {
        return Err(format!(
            "settlement_value {:?} is not a number",
            rel.settlement_value
        ));
    };
    if settlement <= Decimal::ZERO {
        return Err(format!("settlement_value {settlement} must be > 0"));
    }
    // Buying one share of every leg can never be worth more than one
    // dollar per leg.
    if settlement > Decimal::from(rel.legs.len() as u64) {
        return Err(format!(
            "settlement_value {settlement} exceeds its {} legs' maximum possible payout",
            rel.legs.len()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use spreadforge_arb::relationship::Leg;
    use spreadforge_arb::{RelationshipStatus, RelationshipType};
    use spreadforge_common::{FeedTimestamp, Price};

    fn rel(tokens: &[&str], settlement: &str) -> Relationship {
        Relationship {
            id: "r".into(),
            kind: RelationshipType::YesNoComplement,
            status: RelationshipStatus::Tradable,
            legs: tokens
                .iter()
                .map(|t| Leg {
                    token_id: TokenId::from(*t),
                    outcome: "YES".into(),
                    market_condition_id: "0xabc".into(),
                    market_slug: None,
                })
                .collect(),
            settlement_value: settlement.into(),
        }
    }

    #[test]
    fn relationship_validation_rejects_malformed_entries() {
        assert!(validate_relationship(&rel(&["a", "b"], "1.0")).is_ok());
        assert!(validate_relationship(&rel(&["a"], "1.0")).is_err());
        assert!(validate_relationship(&rel(&["a", "a"], "1.0")).is_err());
        assert!(validate_relationship(&rel(&["a", ""], "1.0")).is_err());
        assert!(validate_relationship(&rel(&["a", "b"], "abc")).is_err());
        assert!(validate_relationship(&rel(&["a", "b"], "0")).is_err());
        assert!(validate_relationship(&rel(&["a", "b"], "2.5")).is_err());
    }

    fn store_with(
        bids: &[(Decimal, Decimal)],
        asks: &[(Decimal, Decimal)],
        min: Decimal,
    ) -> BookStore {
        let mut store = BookStore::new();
        let conv = |v: &[(Decimal, Decimal)]| {
            v.iter()
                .map(|(p, s)| (Price::new(*p).unwrap(), Size::new(*s).unwrap()))
                .collect::<Vec<_>>()
        };
        store.apply_snapshot(
            TokenId::from("t"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(min).unwrap(),
            false,
            conv(bids),
            conv(asks),
            None,
            FeedTimestamp::now(),
        );
        store
    }

    fn healthy_feed() -> FeedStatus {
        let f = FeedStatus::new();
        f.mark_connected();
        f.mark_message();
        f
    }

    #[test]
    fn crossed_books_are_refused_as_inconsistent_data() {
        let store = store_with(
            &[(dec!(0.50), dec!(10))],
            &[(dec!(0.45), dec!(10))],
            dec!(0),
        );
        let err = leg_book_check(
            &store,
            &TokenId::from("t"),
            &healthy_feed(),
            Utc::now(),
            5000,
            Size::new(dec!(1)).unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("crossed"), "{err}");
    }

    #[test]
    fn a_probe_below_the_exchange_minimum_order_size_is_refused() {
        let store = store_with(&[], &[(dec!(0.45), dec!(100))], dec!(5));
        let err = leg_book_check(
            &store,
            &TokenId::from("t"),
            &healthy_feed(),
            Utc::now(),
            5000,
            Size::new(dec!(2)).unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("minimum order size"), "{err}");
    }

    #[test]
    fn an_old_book_is_stale_unless_the_live_feed_confirms_it() {
        let store = store_with(&[], &[(dec!(0.45), dec!(100))], dec!(0));
        let later = Utc::now() + chrono::Duration::seconds(60);

        // Feed connected *before* the book's last update and still healthy
        // at `later`: the book is live-confirmed, so its age doesn't matter.
        let feed = FeedStatus::new();
        feed.mark_connected();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let store = {
            // re-snapshot so last_update is after connected_since
            let mut s = store;
            s.apply_snapshot(
                TokenId::from("t"),
                Price::new(dec!(0.01)).unwrap(),
                Size::zero(),
                false,
                vec![],
                vec![(
                    Price::new(dec!(0.45)).unwrap(),
                    Size::new(dec!(100)).unwrap(),
                )],
                None,
                FeedTimestamp::now(),
            );
            s
        };
        feed.mark_message();
        let state = leg_book_check(
            &store,
            &TokenId::from("t"),
            &feed,
            Utc::now(),
            5000,
            Size::new(dec!(1)).unwrap(),
        )
        .unwrap();
        assert!(state.confirmed_live);

        // Disconnected feed: the same book, 60s old, is stale.
        feed.mark_disconnected(None);
        let err = leg_book_check(
            &store,
            &TokenId::from("t"),
            &feed,
            later,
            5000,
            Size::new(dec!(1)).unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("stale book"), "{err}");
    }

    #[test]
    fn the_feed_gate_names_the_reason() {
        let f = FeedStatus::new();
        assert!(feed_gate(&f, spreadforge_feed::status::now_ms())
            .unwrap_err()
            .contains("disconnected"));
        assert!(feed_gate(&healthy_feed(), spreadforge_feed::status::now_ms()).is_ok());
    }

    #[test]
    fn walked_depth_counts_every_level_the_order_touches() {
        let store = store_with(
            &[],
            &[
                (dec!(0.40), dec!(3)),
                (dec!(0.41), dec!(10)),
                (dec!(0.50), dec!(100)),
            ],
            dec!(0),
        );
        let book = store.get(&TokenId::from("t")).unwrap();
        assert_eq!(
            walked_depth(book, Side::Buy, Size::new(dec!(2)).unwrap()),
            dec!(3)
        );
        assert_eq!(
            walked_depth(book, Side::Buy, Size::new(dec!(5)).unwrap()),
            dec!(13)
        );
    }
}
