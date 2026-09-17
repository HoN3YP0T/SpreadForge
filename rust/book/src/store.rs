use crate::{BookSide, OrderBook, VwapFill};
use spreadforge_common::{FeedTimestamp, Price, Result, Side, Size, TokenId};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    /// The book for this token hasn't been bootstrapped yet (no snapshot
    /// applied) - the feed layer must fetch a REST snapshot before further
    /// deltas for this token can be trusted.
    UnknownToken,
}

/// All order books currently held in RAM, one per token.
#[derive(Debug, Default)]
pub struct BookStore {
    books: HashMap<TokenId, OrderBook>,
}

impl BookStore {
    pub fn new() -> Self {
        Self {
            books: HashMap::new(),
        }
    }

    pub fn get(&self, token_id: &TokenId) -> Option<&OrderBook> {
        self.books.get(token_id)
    }

    pub fn contains(&self, token_id: &TokenId) -> bool {
        self.books.contains_key(token_id)
    }

    pub fn tokens(&self) -> impl Iterator<Item = &TokenId> {
        self.books.keys()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_snapshot(
        &mut self,
        token_id: TokenId,
        tick_size: Price,
        min_order_size: Size,
        neg_risk: bool,
        bids: impl IntoIterator<Item = (Price, Size)>,
        asks: impl IntoIterator<Item = (Price, Size)>,
        hash: Option<String>,
        received_at: FeedTimestamp,
    ) {
        let book = self
            .books
            .entry(token_id.clone())
            .or_insert_with(|| OrderBook::new(token_id, tick_size, min_order_size, neg_risk));
        book.tick_size = tick_size;
        book.min_order_size = min_order_size;
        book.neg_risk = neg_risk;
        book.apply_snapshot(bids, asks, hash, received_at);
    }

    pub fn apply_level_update(
        &mut self,
        token_id: &TokenId,
        side: BookSide,
        price: Price,
        size: Size,
        hash: Option<String>,
        received_at: FeedTimestamp,
    ) -> ApplyOutcome {
        match self.books.get_mut(token_id) {
            Some(book) => {
                book.apply_level(side, price, size, hash, received_at);
                ApplyOutcome::Applied
            }
            None => ApplyOutcome::UnknownToken,
        }
    }

    pub fn remove(&mut self, token_id: &TokenId) {
        self.books.remove(token_id);
    }

    /// Tokens whose book hasn't been updated within `max_age`. The feed
    /// layer treats these as stale and re-snapshots them.
    pub fn stale_tokens(&self, now: FeedTimestamp, max_age: chrono::Duration) -> Vec<TokenId> {
        self.books
            .values()
            .filter(|b| b.is_stale(now, max_age))
            .map(|b| b.token_id.clone())
            .collect()
    }

    pub fn vwap_cost(&self, token_id: &TokenId, taker_side: Side, size: Size) -> Result<VwapFill> {
        let book = self
            .books
            .get(token_id)
            .ok_or(spreadforge_common::SpreadForgeError::InsufficientDepth)?;
        crate::vwap_cost(book, taker_side, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn tok() -> TokenId {
        TokenId::from("tok-1")
    }

    fn ts_size(p: rust_decimal::Decimal, s: rust_decimal::Decimal) -> (Price, Size) {
        (Price::new(p).unwrap(), Size::new(s).unwrap())
    }

    #[test]
    fn unknown_token_delta_reports_unknown_token() {
        let mut store = BookStore::new();
        let outcome = store.apply_level_update(
            &tok(),
            BookSide::Bid,
            Price::new(dec!(0.5)).unwrap(),
            Size::new(dec!(10)).unwrap(),
            None,
            FeedTimestamp::now(),
        );
        assert_eq!(outcome, ApplyOutcome::UnknownToken);
    }

    #[test]
    fn snapshot_then_delta_applies_cleanly() {
        let mut store = BookStore::new();
        store.apply_snapshot(
            tok(),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![ts_size(dec!(0.40), dec!(10))],
            vec![ts_size(dec!(0.60), dec!(10))],
            Some("h1".into()),
            FeedTimestamp::now(),
        );
        assert!(store.contains(&tok()));

        let outcome = store.apply_level_update(
            &tok(),
            BookSide::Ask,
            Price::new(dec!(0.60)).unwrap(),
            Size::new(dec!(0)).unwrap(), // remove the level
            Some("h2".into()),
            FeedTimestamp::now(),
        );
        assert_eq!(outcome, ApplyOutcome::Applied);
        assert!(store.get(&tok()).unwrap().best_ask().is_none());
    }

    #[test]
    fn stale_tokens_detected_after_max_age() {
        let mut store = BookStore::new();
        store.apply_snapshot(
            tok(),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![],
            None,
            FeedTimestamp::now(),
        );
        // "now" far in the future relative to last_update
        let future = FeedTimestamp::now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let stale = store.stale_tokens(FeedTimestamp::now(), chrono::Duration::milliseconds(1));
        assert_eq!(stale, vec![tok()]);
        let not_stale = store.stale_tokens(future, chrono::Duration::seconds(60));
        assert!(not_stale.is_empty());
    }
}
