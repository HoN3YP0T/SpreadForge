//! PAPER-mode liquidity accounting.
//!
//! A simulated fill never reaches the exchange, so the exchange's book keeps
//! showing the liquidity the simulation "took". Without correcting for that,
//! a mispricing that persists across many book updates gets "filled" again
//! and again against the same resting orders - multiplying paper P&L by the
//! number of updates instead of by the liquidity that actually existed.
//!
//! `PaperLiquidity` records, per (token, book side, price level), how much
//! the simulation has consumed, and presents detection and the paper
//! gateway with an *effective* book = exchange book minus consumed size.
//! A consumed entry is released only when the exchange removes that level
//! (size 0 / absent) - at that point every resting order there is gone, so
//! anything re-appearing at that price is genuinely new liquidity. If the
//! exchange level shrinks below what was consumed, consumption is clamped
//! to what's left (the level is fully consumed from our point of view).

use rust_decimal::Decimal;
use spreadforge_book::{BookSide, BookStore, OrderBook};
use spreadforge_common::{Price, Side, Size, TokenId};
use std::collections::{BTreeMap, HashMap};

/// Per-level breakdown of a taker order walking a book: `(price, size)` for
/// every level touched, best price first.
pub fn walk_levels(book: &OrderBook, taker_side: Side, size: Size) -> Vec<(Price, Size)> {
    let levels: Box<dyn Iterator<Item = (Price, Size)>> = match taker_side {
        Side::Buy => Box::new(book.asks.walk_asks()),
        Side::Sell => Box::new(book.bids.walk_bids()),
    };
    let mut remaining = size.raw();
    let mut out = Vec::new();
    for (price, level) in levels {
        if remaining <= Decimal::ZERO {
            break;
        }
        let take = remaining.min(level.raw());
        if take > Decimal::ZERO {
            out.push((price, Size::new(take).expect("non-negative")));
            remaining -= take;
        }
    }
    out
}

fn book_side_for_taker(taker_side: Side) -> BookSide {
    match taker_side {
        Side::Buy => BookSide::Ask,
        Side::Sell => BookSide::Bid,
    }
}

#[derive(Debug, Default)]
pub struct PaperLiquidity {
    consumed: HashMap<(TokenId, BookSide), BTreeMap<Price, Decimal>>,
}

impl PaperLiquidity {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.consumed.is_empty()
    }

    fn touches(&self, token: &TokenId) -> bool {
        self.consumed.keys().any(|(t, _)| t == token)
    }

    /// Drops/clamps consumption against the exchange's current book for
    /// `token` (see module doc).
    fn prune(&mut self, store: &BookStore, token: &TokenId) {
        for side in [BookSide::Bid, BookSide::Ask] {
            let key = (token.clone(), side);
            let Some(levels) = self.consumed.get_mut(&key) else {
                continue;
            };
            let exchange: BTreeMap<Price, Decimal> = match store.get(token) {
                Some(book) => match side {
                    BookSide::Bid => book.bids.walk_bids().map(|(p, s)| (p, s.raw())).collect(),
                    BookSide::Ask => book.asks.walk_asks().map(|(p, s)| (p, s.raw())).collect(),
                },
                None => BTreeMap::new(),
            };
            levels.retain(|price, consumed| match exchange.get(price) {
                Some(size) if *size > Decimal::ZERO => {
                    *consumed = (*consumed).min(*size);
                    true
                }
                _ => false,
            });
            if levels.is_empty() {
                self.consumed.remove(&key);
            }
        }
    }

    /// Books for `tokens` as the simulation should see them. Returns `None`
    /// when none of them has consumed liquidity (callers then use the real
    /// store directly - the common case, and no copying).
    pub fn effective_store(&mut self, store: &BookStore, tokens: &[&TokenId]) -> Option<BookStore> {
        for token in tokens {
            self.prune(store, token);
        }
        if !tokens.iter().any(|t| self.touches(t)) {
            return None;
        }
        let mut out = BookStore::new();
        for token in tokens {
            let Some(book) = store.get(token) else {
                continue;
            };
            let adjust = |side: BookSide, levels: Vec<(Price, Size)>| -> Vec<(Price, Size)> {
                let consumed = self.consumed.get(&((*token).clone(), side));
                levels
                    .into_iter()
                    .filter_map(|(p, s)| {
                        let used = consumed
                            .and_then(|c| c.get(&p))
                            .copied()
                            .unwrap_or_default();
                        let left = s.raw() - used;
                        (left > Decimal::ZERO).then(|| (p, Size::new(left).expect("positive")))
                    })
                    .collect()
            };
            let bids = adjust(BookSide::Bid, book.bids.walk_bids().collect());
            let asks = adjust(BookSide::Ask, book.asks.walk_asks().collect());
            out.apply_snapshot(
                (*token).clone(),
                book.tick_size,
                book.min_order_size,
                book.neg_risk,
                bids,
                asks,
                book.last_hash.clone(),
                book.last_update,
            );
        }
        Some(out)
    }

    /// The exchange removed this level entirely (every resting order there
    /// is gone), so anything at that price afterwards is new liquidity -
    /// release whatever the simulation consumed there. Called for every
    /// removal the feed observes, so a level cancelled and re-posted between
    /// two evaluations isn't mistaken for the same, already-used liquidity.
    pub fn release_level(&mut self, token: &TokenId, side: BookSide, price: Price) {
        let key = (token.clone(), side);
        if let Some(levels) = self.consumed.get_mut(&key) {
            levels.remove(&price);
            if levels.is_empty() {
                self.consumed.remove(&key);
            }
        }
    }

    /// Records the per-level consumption of a simulated fill.
    pub fn record(&mut self, token: &TokenId, taker_side: Side, levels: &[(Price, Size)]) {
        let entry = self
            .consumed
            .entry((token.clone(), book_side_for_taker(taker_side)))
            .or_default();
        for (price, size) in levels {
            *entry.entry(*price).or_insert(Decimal::ZERO) += size.raw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use spreadforge_common::FeedTimestamp;

    fn p(v: Decimal) -> Price {
        Price::new(v).unwrap()
    }
    fn s(v: Decimal) -> Size {
        Size::new(v).unwrap()
    }

    fn store(asks: &[(Decimal, Decimal)]) -> BookStore {
        let mut st = BookStore::new();
        st.apply_snapshot(
            TokenId::from("t"),
            p(dec!(0.01)),
            Size::zero(),
            false,
            vec![],
            asks.iter().map(|(a, b)| (p(*a), s(*b))).collect::<Vec<_>>(),
            None,
            FeedTimestamp::now(),
        );
        st
    }

    #[test]
    fn walk_levels_breaks_an_order_down_per_price_level() {
        let st = store(&[(dec!(0.40), dec!(3)), (dec!(0.42), dec!(10))]);
        let levels = walk_levels(st.get(&TokenId::from("t")).unwrap(), Side::Buy, s(dec!(5)));
        assert_eq!(
            levels,
            vec![(p(dec!(0.40)), s(dec!(3))), (p(dec!(0.42)), s(dec!(2)))]
        );
    }

    #[test]
    fn consumed_liquidity_is_not_available_again() {
        let st = store(&[(dec!(0.40), dec!(10)), (dec!(0.42), dec!(10))]);
        let token = TokenId::from("t");
        let mut paper = PaperLiquidity::new();
        assert!(paper.effective_store(&st, &[&token]).is_none());

        paper.record(&token, Side::Buy, &[(p(dec!(0.40)), s(dec!(10)))]);
        let eff = paper.effective_store(&st, &[&token]).unwrap();
        // The 0.40 level is fully used up; the best ask the simulation can
        // still hit is 0.42.
        assert_eq!(
            eff.get(&token).unwrap().best_ask().unwrap().0,
            p(dec!(0.42))
        );
    }

    #[test]
    fn consumption_is_released_when_the_exchange_removes_the_level() {
        let mut st = store(&[(dec!(0.40), dec!(10)), (dec!(0.42), dec!(10))]);
        let token = TokenId::from("t");
        let mut paper = PaperLiquidity::new();
        paper.record(&token, Side::Buy, &[(p(dec!(0.40)), s(dec!(4)))]);

        // Partially consumed: 6 left at 0.40.
        let eff = paper.effective_store(&st, &[&token]).unwrap();
        assert_eq!(
            eff.get(&token).unwrap().best_ask().unwrap(),
            (p(dec!(0.40)), s(dec!(6)))
        );

        // Exchange clears the 0.40 level, then new liquidity appears there.
        st.apply_level_update(
            &token,
            BookSide::Ask,
            p(dec!(0.40)),
            Size::zero(),
            None,
            FeedTimestamp::now(),
        );
        assert!(paper.effective_store(&st, &[&token]).is_none());
        assert!(paper.is_empty());
        st.apply_level_update(
            &token,
            BookSide::Ask,
            p(dec!(0.40)),
            s(dec!(7)),
            None,
            FeedTimestamp::now(),
        );
        assert!(paper.effective_store(&st, &[&token]).is_none());
    }

    #[test]
    fn an_observed_removal_releases_consumption_even_if_the_level_is_back() {
        let st = store(&[(dec!(0.40), dec!(10))]);
        let token = TokenId::from("t");
        let mut paper = PaperLiquidity::new();
        paper.record(&token, Side::Buy, &[(p(dec!(0.40)), s(dec!(10)))]);
        // The level was cleared and re-posted between evaluations: the book
        // looks identical, but the feed saw the removal.
        paper.release_level(&token, BookSide::Ask, p(dec!(0.40)));
        assert!(paper.effective_store(&st, &[&token]).is_none());
        // A removal on the other side of the book changes nothing.
        paper.record(&token, Side::Buy, &[(p(dec!(0.40)), s(dec!(10)))]);
        paper.release_level(&token, BookSide::Bid, p(dec!(0.40)));
        assert!(paper.effective_store(&st, &[&token]).is_some());
    }

    #[test]
    fn a_shrunken_exchange_level_clamps_consumption_to_what_is_left() {
        let mut st = store(&[(dec!(0.40), dec!(10))]);
        let token = TokenId::from("t");
        let mut paper = PaperLiquidity::new();
        paper.record(&token, Side::Buy, &[(p(dec!(0.40)), s(dec!(8)))]);
        st.apply_level_update(
            &token,
            BookSide::Ask,
            p(dec!(0.40)),
            s(dec!(5)),
            None,
            FeedTimestamp::now(),
        );
        let eff = paper.effective_store(&st, &[&token]).unwrap();
        assert!(eff.get(&token).unwrap().best_ask().is_none());
        // If the level then grows (a new maker joins), only the new size is
        // available.
        st.apply_level_update(
            &token,
            BookSide::Ask,
            p(dec!(0.40)),
            s(dec!(9)),
            None,
            FeedTimestamp::now(),
        );
        let eff = paper.effective_store(&st, &[&token]).unwrap();
        assert_eq!(
            eff.get(&token).unwrap().best_ask().unwrap(),
            (p(dec!(0.40)), s(dec!(4)))
        );
    }
}
