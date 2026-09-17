use crate::wire::{OrderBookSummary, WireLevel};
use spreadforge_book::BookSide;
use spreadforge_common::{Price, Result, Size, SpreadForgeError};
use std::str::FromStr;

pub fn parse_price(s: &str) -> Result<Price> {
    let d = rust_decimal::Decimal::from_str(s)
        .map_err(|e| SpreadForgeError::InvalidPrice(format!("{s}: {e}")))?;
    Price::new(d)
}

pub fn parse_size(s: &str) -> Result<Size> {
    let d = rust_decimal::Decimal::from_str(s)
        .map_err(|e| SpreadForgeError::InvalidSize(format!("{s}: {e}")))?;
    Size::new(d)
}

pub fn parse_level(level: &WireLevel) -> Result<(Price, Size)> {
    Ok((parse_price(&level.price)?, parse_size(&level.size)?))
}

pub fn parse_levels(levels: &[WireLevel]) -> Result<Vec<(Price, Size)>> {
    levels.iter().map(parse_level).collect()
}

/// Maps the wire `side` field on a `price_change` item to which side of the
/// book it modifies. "BUY" = a resting bid level changed; "SELL" = a
/// resting ask level changed.
pub fn parse_book_side(side: &str) -> Result<BookSide> {
    match side.to_ascii_uppercase().as_str() {
        "BUY" => Ok(BookSide::Bid),
        "SELL" => Ok(BookSide::Ask),
        other => Err(SpreadForgeError::InvalidPrice(format!(
            "unrecognized book side: {other}"
        ))),
    }
}

pub struct ParsedSnapshot {
    pub tick_size: Price,
    pub min_order_size: Size,
    pub neg_risk: bool,
    pub bids: Vec<(Price, Size)>,
    pub asks: Vec<(Price, Size)>,
    pub hash: Option<String>,
}

pub fn parse_snapshot(summary: &OrderBookSummary) -> Result<ParsedSnapshot> {
    Ok(ParsedSnapshot {
        tick_size: parse_price(&summary.tick_size)?,
        min_order_size: parse_size(&summary.min_order_size)?,
        neg_risk: summary.neg_risk,
        bids: parse_levels(&summary.bids)?,
        asks: parse_levels(&summary.asks)?,
        hash: summary.hash.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::OrderBookSummary;

    #[test]
    fn parses_valid_price_and_size() {
        assert!(parse_price("0.55").is_ok());
        assert!(parse_size("10.5").is_ok());
    }

    #[test]
    fn rejects_out_of_range_price() {
        assert!(parse_price("1.5").is_err());
    }

    #[test]
    fn book_side_mapping() {
        assert_eq!(parse_book_side("BUY").unwrap(), BookSide::Bid);
        assert_eq!(parse_book_side("sell").unwrap(), BookSide::Ask);
        assert!(parse_book_side("HOLD").is_err());
    }

    #[test]
    fn parses_full_snapshot() {
        let summary = OrderBookSummary {
            market: "0xabc".into(),
            asset_id: "1111".into(),
            timestamp: None,
            hash: Some("h1".into()),
            bids: vec![WireLevel {
                price: "0.40".into(),
                size: "10".into(),
            }],
            asks: vec![WireLevel {
                price: "0.60".into(),
                size: "10".into(),
            }],
            min_order_size: "1".into(),
            tick_size: "0.01".into(),
            neg_risk: false,
            last_trade_price: None,
        };
        let parsed = parse_snapshot(&summary).unwrap();
        assert_eq!(parsed.bids.len(), 1);
        assert_eq!(parsed.asks.len(), 1);
        assert_eq!(parsed.hash.as_deref(), Some("h1"));
    }
}
