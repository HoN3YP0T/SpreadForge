//! Wire types for the Polymarket CLOB market WebSocket channel and REST
//! order-book endpoints.
//!
//! Field names originally verified against docs.polymarket.com on
//! 2026-09-17 (see docs/polymarket-api-notes.md) - but the enum tag field
//! that research produced (`"type"`) turned out to be wrong once actually
//! checked against a real live connection: a real book snapshot burst
//! received from `wss://ws-subscriptions-clob.polymarket.com/ws/market`
//! (200 real markets, captured while building the orchestrator loop -
//! see `docs/complete-guide.md` Section 4) uses `"event_type"` as the tag
//! key, not `"type"`. Only the `"book"`/`event_type` shape has been
//! directly confirmed this way; `last_trade_price`/`tick_size_change`'s
//! tag values are unchanged from the original docs research (still not
//! live-verified) - `#[serde(rename_all = "snake_case")]` already
//! produces the right value for each of those from its variant name, so
//! only the tag *key* needed to change. `price_change` was also captured
//! live and confirmed - see `PriceChangeEvent`'s doc comment for the
//! second real mismatch that capture found (`price_changes`, not
//! `priceChanges`).
//! One field is also defensively aliased: the REST `GET /book` response
//! names the token field `asset_id`, but one docs revision of the WS
//! market-channel payload showed `tokenId` for the same concept -
//! `#[serde(alias = "tokenId")]` accepts either.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct WireLevel {
    pub price: String,
    pub size: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event_type", rename_all = "snake_case")]
pub enum MarketEvent {
    Book(BookEvent),
    PriceChange(PriceChangeEvent),
    LastTradePrice(LastTradePriceEvent),
    TickSizeChange(TickSizeChangeEvent),
    /// Anything we don't explicitly model yet (e.g. custom_feature_enabled
    /// extras) is captured rather than failing deserialization outright.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BookEvent {
    pub market: String,
    #[serde(alias = "tokenId")]
    pub asset_id: String,
    pub bids: Vec<WireLevel>,
    pub asks: Vec<WireLevel>,
    pub hash: Option<String>,
    pub timestamp: Option<String>,
    pub min_order_size: Option<String>,
    pub tick_size: Option<String>,
    #[serde(default)]
    pub neg_risk: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PriceChangeEvent {
    /// A real captured `price_change` message (see the module doc
    /// comment) uses `price_changes` (snake_case), not the `priceChanges`
    /// the original docs research assumed - `price_changes` is now the
    /// primary name, with `priceChanges` kept as a defensive alias rather
    /// than deleted outright, same pattern as `asset_id`/`tokenId` below.
    #[serde(alias = "priceChanges")]
    pub price_changes: Vec<PriceChangeItem>,
    /// Exchange-side unix-ms timestamp (a string on the wire), confirmed
    /// present on real captured messages. Used to discard deltas older
    /// than a REST snapshot applied in the meantime.
    #[serde(default)]
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PriceChangeItem {
    #[serde(alias = "tokenId")]
    pub asset_id: String,
    pub price: String,
    pub size: String,
    pub side: String,
    pub hash: Option<String>,
    /// The exchange's own best bid/ask for this asset *after* this change.
    /// Verified against a live capture (2026-09-24, 552 items across 25
    /// markets): a locally rebuilt book matched these on every item except
    /// where a side was empty, which the exchange reports as `"0"` (bid)
    /// / `"1"` (ask). `FeedEngine` uses them as a free consistency check
    /// on the local book - a mismatch means a missed/misapplied delta and
    /// triggers a resync instead of trading on a silently wrong book.
    #[serde(default, alias = "bestBid")]
    pub best_bid: Option<String>,
    #[serde(default, alias = "bestAsk")]
    pub best_ask: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LastTradePriceEvent {
    #[serde(alias = "tokenId")]
    pub asset_id: String,
    pub price: String,
    pub size: String,
    #[serde(rename = "feeRateBps")]
    pub fee_rate_bps: Option<i64>,
    pub side: String,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TickSizeChangeEvent {
    #[serde(alias = "tokenId")]
    pub asset_id: String,
    pub old_tick_size: Option<String>,
    pub new_tick_size: Option<String>,
}

/// Polymarket sends exchange timestamps as unix-millisecond strings.
pub fn parse_exchange_ts(ts: Option<&str>) -> Option<i64> {
    ts.and_then(|t| t.trim().parse::<i64>().ok())
        .filter(|ms| *ms > 0)
}

/// REST `GET /book` / `POST /books` response shape.
#[derive(Debug, Clone, Deserialize)]
pub struct OrderBookSummary {
    pub market: String,
    pub asset_id: String,
    pub timestamp: Option<String>,
    pub hash: Option<String>,
    pub bids: Vec<WireLevel>,
    pub asks: Vec<WireLevel>,
    pub min_order_size: String,
    pub tick_size: String,
    #[serde(default)]
    pub neg_risk: bool,
    pub last_trade_price: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_book_event_with_asset_id() {
        let json = r#"{
            "event_type": "book",
            "market": "0xabc",
            "asset_id": "1111",
            "bids": [{"price": "0.40", "size": "10"}],
            "asks": [{"price": "0.60", "size": "10"}],
            "hash": "h1",
            "timestamp": "1700000000"
        }"#;
        let ev: MarketEvent = serde_json::from_str(json).unwrap();
        match ev {
            MarketEvent::Book(b) => {
                assert_eq!(b.asset_id, "1111");
                assert_eq!(b.bids.len(), 1);
            }
            other => panic!("expected Book, got {other:?}"),
        }
    }

    #[test]
    fn parses_book_event_with_token_id_alias() {
        let json = r#"{
            "event_type": "book",
            "market": "0xabc",
            "tokenId": "1111",
            "bids": [],
            "asks": []
        }"#;
        let ev: MarketEvent = serde_json::from_str(json).unwrap();
        match ev {
            MarketEvent::Book(b) => assert_eq!(b.asset_id, "1111"),
            other => panic!("expected Book, got {other:?}"),
        }
    }

    /// A real book-snapshot message captured from
    /// `wss://ws-subscriptions-clob.polymarket.com/ws/market` while
    /// building the orchestrator loop (see `docs/complete-guide.md`
    /// Section 4) - not a hand-written fixture. Includes `last_trade_price`
    /// and omits `min_order_size`/`neg_risk` exactly as production sent
    /// them, proving both "extra unmodeled field" and "absent optional
    /// field" are handled, not just the idealized shape above.
    #[test]
    fn parses_a_real_captured_production_book_event() {
        let json = r#"{
            "market": "0x74dba1ce1ae9dd535414e85f2d9ab5ea32c0fb1acc9b7130b67e6d91217e24e1",
            "asset_id": "107829893465244243112531790315844862173967342141753896250561816305880797209350",
            "timestamp": "1789915537352",
            "hash": "2ee903fdce49691b2775252eb97a5580e4edb0cd",
            "tick_size": "0.001",
            "event_type": "book",
            "last_trade_price": "0.835",
            "bids": [{"price": "0.001", "size": "6105409.13"}],
            "asks": [{"price": "0.9", "size": "100"}]
        }"#;
        let ev: MarketEvent = serde_json::from_str(json).unwrap();
        match ev {
            MarketEvent::Book(b) => {
                assert_eq!(b.asset_id, "107829893465244243112531790315844862173967342141753896250561816305880797209350");
                assert_eq!(b.tick_size.as_deref(), Some("0.001"));
                assert_eq!(b.min_order_size, None);
                assert!(!b.neg_risk);
            }
            other => panic!("expected Book, got {other:?}"),
        }
    }

    #[test]
    fn parses_price_change_event() {
        let json = r#"{
            "event_type": "price_change",
            "priceChanges": [
                {"tokenId": "1111", "price": "0.61", "size": "5", "side": "SELL", "hash": "h2"}
            ]
        }"#;
        let ev: MarketEvent = serde_json::from_str(json).unwrap();
        match ev {
            MarketEvent::PriceChange(p) => {
                assert_eq!(p.price_changes.len(), 1);
                assert_eq!(p.price_changes[0].asset_id, "1111");
            }
            other => panic!("expected PriceChange, got {other:?}"),
        }
    }

    /// A real `price_change` message captured live alongside the `book`
    /// one above - proves the primary (snake_case) field name works, and
    /// that the extra unmodeled `best_bid`/`best_ask` fields production
    /// actually sends don't break parsing.
    #[test]
    fn parses_a_real_captured_production_price_change_event() {
        let json = r#"{
            "market": "0x46dbd48d6bde5b81edb480e0f676a2cdda6c6b592c4d86a9367c7ad5a9870195",
            "price_changes": [
                {"asset_id": "63802361760137863513735993346883582181207639895442036953936089060482564982249", "price": "0.5", "size": "0", "side": "BUY", "hash": "df8b86a6e21833049f373dde9c93da6641f8f1f0", "best_bid": "0.999", "best_ask": "1"}
            ],
            "timestamp": "1789915742005",
            "event_type": "price_change"
        }"#;
        let ev: MarketEvent = serde_json::from_str(json).unwrap();
        match ev {
            MarketEvent::PriceChange(p) => {
                assert_eq!(p.price_changes.len(), 1);
                assert_eq!(
                    p.price_changes[0].asset_id,
                    "63802361760137863513735993346883582181207639895442036953936089060482564982249"
                );
                assert_eq!(p.price_changes[0].best_bid.as_deref(), Some("0.999"));
                assert_eq!(p.price_changes[0].best_ask.as_deref(), Some("1"));
                assert_eq!(
                    parse_exchange_ts(p.timestamp.as_deref()),
                    Some(1789915742005)
                );
            }
            other => panic!("expected PriceChange, got {other:?}"),
        }
    }

    #[test]
    fn unknown_event_type_does_not_fail_parsing() {
        let json = r#"{"event_type": "market_resolved", "market": "0xabc"}"#;
        let ev: MarketEvent = serde_json::from_str(json).unwrap();
        assert!(matches!(ev, MarketEvent::Unknown));
    }

    #[test]
    fn parses_order_book_summary_rest_response() {
        let json = r#"{
            "market": "0xabc",
            "asset_id": "1111",
            "timestamp": "1700000000",
            "hash": "h1",
            "bids": [{"price": "0.40", "size": "10"}],
            "asks": [{"price": "0.60", "size": "10"}],
            "min_order_size": "1",
            "tick_size": "0.01",
            "neg_risk": false,
            "last_trade_price": "0.5"
        }"#;
        let summary: OrderBookSummary = serde_json::from_str(json).unwrap();
        assert_eq!(summary.asset_id, "1111");
        assert_eq!(summary.bids.len(), 1);
    }
}
