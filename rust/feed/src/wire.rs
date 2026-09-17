//! Wire types for the Polymarket CLOB market WebSocket channel and REST
//! order-book endpoints.
//!
//! Field names verified against docs.polymarket.com on 2026-09-17 (see
//! docs/polymarket-api-notes.md). One field is defensively aliased: the
//! REST `GET /book` response names the token field `asset_id`, but one docs
//! revision of the WS market-channel payload showed `tokenId` for the same
//! concept - `#[serde(alias = "tokenId")]` accepts either until confirmed
//! against a live capture.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct WireLevel {
    pub price: String,
    pub size: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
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
    #[serde(rename = "priceChanges")]
    pub price_changes: Vec<PriceChangeItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PriceChangeItem {
    #[serde(alias = "tokenId")]
    pub asset_id: String,
    pub price: String,
    pub size: String,
    pub side: String,
    pub hash: Option<String>,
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
            "type": "book",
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
            "type": "book",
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

    #[test]
    fn parses_price_change_event() {
        let json = r#"{
            "type": "price_change",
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

    #[test]
    fn unknown_event_type_does_not_fail_parsing() {
        let json = r#"{"type": "market_resolved", "market": "0xabc"}"#;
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
