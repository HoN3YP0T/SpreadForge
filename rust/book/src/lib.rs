//! In-memory CLOB order book state, one book per token. RAM-only, no I/O.
//!
//! Executable cost is always computed by walking price levels to the
//! required depth (VWAP) - `vwap_cost` never uses the midpoint or best
//! price alone as a stand-in for what a real fill would cost.

mod store;
mod vwap;

pub use store::{ApplyOutcome, BookStore};
pub use vwap::{vwap_cost, VwapFill};

use spreadforge_common::{FeedTimestamp, Price, Size, TokenId};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BookSide {
    Bid,
    Ask,
}

/// One side's price levels, ascending by price. For bids, the best price is
/// the *last* entry (`.iter().next_back()`); for asks it's the first.
#[derive(Debug, Clone, Default)]
pub struct Levels(BTreeMap<Price, Size>);

impl Levels {
    pub fn set(&mut self, price: Price, size: Size) {
        if size.is_zero() {
            self.0.remove(&price);
        } else {
            self.0.insert(price, size);
        }
    }

    pub fn replace_all(&mut self, levels: impl IntoIterator<Item = (Price, Size)>) {
        self.0.clear();
        for (p, s) in levels {
            if !s.is_zero() {
                self.0.insert(p, s);
            }
        }
    }

    pub fn best_bid(&self) -> Option<(Price, Size)> {
        self.0.iter().next_back().map(|(p, s)| (*p, *s))
    }

    pub fn best_ask(&self) -> Option<(Price, Size)> {
        self.0.iter().next().map(|(p, s)| (*p, *s))
    }

    /// Levels in the order you'd walk them for a taker fill: descending for
    /// bids (best/highest first), ascending for asks (best/lowest first).
    pub fn walk_bids(&self) -> impl Iterator<Item = (Price, Size)> + '_ {
        self.0.iter().rev().map(|(p, s)| (*p, *s))
    }

    pub fn walk_asks(&self) -> impl Iterator<Item = (Price, Size)> + '_ {
        self.0.iter().map(|(p, s)| (*p, *s))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

#[derive(Debug, Clone)]
pub struct OrderBook {
    pub token_id: TokenId,
    pub bids: Levels,
    pub asks: Levels,
    pub tick_size: Price,
    pub min_order_size: Size,
    pub neg_risk: bool,
    /// Exchange-reported content hash of the last snapshot/delta applied.
    /// Not a sequence number - Polymarket's WS feed does not expose one.
    /// Used only as a change-detection signal, never to reconstruct state.
    pub last_hash: Option<String>,
    /// Local receipt timestamp of the last applied message.
    pub last_update: FeedTimestamp,
    /// Locally-assigned monotonic counter, incremented on every applied
    /// message for this token. NOT an exchange sequence number - see
    /// docs/polymarket-api-notes.md. Used for staleness/latency tracking
    /// and to make "N messages behind" observable in logs/tests.
    pub local_seq: u64,
}

impl OrderBook {
    pub fn new(token_id: TokenId, tick_size: Price, min_order_size: Size, neg_risk: bool) -> Self {
        Self {
            token_id,
            bids: Levels::default(),
            asks: Levels::default(),
            tick_size,
            min_order_size,
            neg_risk,
            last_hash: None,
            last_update: FeedTimestamp::now(),
            local_seq: 0,
        }
    }

    pub fn apply_snapshot(
        &mut self,
        bids: impl IntoIterator<Item = (Price, Size)>,
        asks: impl IntoIterator<Item = (Price, Size)>,
        hash: Option<String>,
        received_at: FeedTimestamp,
    ) {
        self.bids.replace_all(bids);
        self.asks.replace_all(asks);
        self.last_hash = hash;
        self.last_update = received_at;
        self.local_seq += 1;
    }

    pub fn apply_level(
        &mut self,
        side: BookSide,
        price: Price,
        size: Size,
        hash: Option<String>,
        received_at: FeedTimestamp,
    ) {
        match side {
            BookSide::Bid => self.bids.set(price, size),
            BookSide::Ask => self.asks.set(price, size),
        }
        if hash.is_some() {
            self.last_hash = hash;
        }
        self.last_update = received_at;
        self.local_seq += 1;
    }

    pub fn best_bid(&self) -> Option<(Price, Size)> {
        self.bids.best_bid()
    }

    pub fn best_ask(&self) -> Option<(Price, Size)> {
        self.asks.best_ask()
    }

    pub fn is_stale(&self, now: FeedTimestamp, max_age: chrono::Duration) -> bool {
        now.elapsed_since(self.last_update) > max_age
    }
}
