//! Wire types for the authenticated order/trade history endpoints. Field
//! names verified against docs.polymarket.com/developers/CLOB/clients/methods-l2
//! on 2026-09-17 - see docs/polymarket-api-notes.md.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct ExchangeOrder {
    pub id: String,
    pub market: String,
    pub asset_id: String,
    pub side: String,
    pub price: String,
    pub original_size: String,
    pub size_matched: String,
    pub outcome: String,
    pub order_type: String,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExchangeTrade {
    pub id: String,
    pub market: String,
    pub asset_id: String,
    pub taker_order_id: String,
    pub side: String,
    pub trader_side: String,
    pub price: String,
    pub size: String,
    pub outcome: String,
    pub status: String,
    pub match_time: String,
}
