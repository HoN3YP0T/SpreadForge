use crate::OrderBook;
use rust_decimal::Decimal;
use spreadforge_common::{Price, Result, Side, Size, SpreadForgeError};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VwapFill {
    pub filled_size: Size,
    /// Total USDC cost (for a buy) or proceeds (for a sell) to fill `filled_size`.
    pub total_cost: Decimal,
    pub avg_price: Price,
    pub levels_walked: usize,
}

/// Depth-walked executable price for `size` on `taker_side`. A BUY walks the
/// ask side (ascending, best price first); a SELL walks the bid side
/// (descending, best price first). This is the only pricing path arb
/// detection may use - the midpoint or best-price-only is never a
/// substitute for what a taker would actually pay/receive.
pub fn vwap_cost(book: &OrderBook, taker_side: Side, size: Size) -> Result<VwapFill> {
    if size.is_zero() {
        return Err(SpreadForgeError::InvalidSize("size must be > 0".into()));
    }

    let mut remaining = size.raw();
    let mut total_cost = Decimal::ZERO;
    let mut levels_walked = 0usize;

    let levels: Box<dyn Iterator<Item = (Price, Size)>> = match taker_side {
        Side::Buy => Box::new(book.asks.walk_asks()),
        Side::Sell => Box::new(book.bids.walk_bids()),
    };

    for (price, level_size) in levels {
        if remaining <= Decimal::ZERO {
            break;
        }
        let take = remaining.min(level_size.raw());
        total_cost += take * price.raw();
        remaining -= take;
        levels_walked += 1;
    }

    if remaining > Decimal::ZERO {
        return Err(SpreadForgeError::InsufficientDepth);
    }

    let filled = Size::new(size.raw() - remaining).expect("non-negative by construction");
    let avg_price = Price::new_unchecked(total_cost / filled.raw());

    Ok(VwapFill {
        filled_size: filled,
        total_cost,
        avg_price,
        levels_walked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BookSide, OrderBook};
    use rust_decimal_macros::dec;
    use spreadforge_common::{FeedTimestamp, TokenId};

    fn book_with_asks(levels: &[(Decimal, Decimal)]) -> OrderBook {
        let mut b = OrderBook::new(
            TokenId::from("tok"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
        );
        for (p, s) in levels {
            b.apply_level(
                BookSide::Ask,
                Price::new(*p).unwrap(),
                Size::new(*s).unwrap(),
                None,
                FeedTimestamp::now(),
            );
        }
        b
    }

    fn book_with_bids(levels: &[(Decimal, Decimal)]) -> OrderBook {
        let mut b = OrderBook::new(
            TokenId::from("tok"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
        );
        for (p, s) in levels {
            b.apply_level(
                BookSide::Bid,
                Price::new(*p).unwrap(),
                Size::new(*s).unwrap(),
                None,
                FeedTimestamp::now(),
            );
        }
        b
    }

    #[test]
    fn walks_multiple_ask_levels_for_a_buy() {
        // best ask 0.50 x10, next 0.55 x10. Buying 15 must cross into the
        // second level: cost = 10*0.50 + 5*0.55 = 5.00 + 2.75 = 7.75
        let book = book_with_asks(&[(dec!(0.50), dec!(10)), (dec!(0.55), dec!(10))]);
        let fill = vwap_cost(&book, Side::Buy, Size::new(dec!(15)).unwrap()).unwrap();
        assert_eq!(fill.total_cost, dec!(7.75));
        assert_eq!(fill.filled_size.raw(), dec!(15));
        assert_eq!(fill.levels_walked, 2);
    }

    #[test]
    fn vwap_diverges_from_midpoint_when_book_is_thin() {
        // best bid 0.40, best ask 0.60 -> midpoint would be 0.50.
        // But the ask side only has 5 shares at 0.60 then jumps to 0.90.
        let book = book_with_asks(&[(dec!(0.60), dec!(5)), (dec!(0.90), dec!(20))]);
        let fill = vwap_cost(&book, Side::Buy, Size::new(dec!(10)).unwrap()).unwrap();
        let midpoint = dec!(0.50);
        assert_ne!(fill.avg_price.raw(), midpoint);
        // avg price = (5*0.60 + 5*0.90)/10 = 0.75, far worse than midpoint.
        assert_eq!(fill.avg_price.raw(), dec!(0.75));
    }

    #[test]
    fn insufficient_depth_is_an_error_not_a_partial_success() {
        let book = book_with_asks(&[(dec!(0.50), dec!(5))]);
        let err = vwap_cost(&book, Side::Buy, Size::new(dec!(100)).unwrap()).unwrap_err();
        assert!(matches!(err, SpreadForgeError::InsufficientDepth));
    }

    #[test]
    fn sell_walks_bid_side_descending() {
        let book = book_with_bids(&[(dec!(0.45), dec!(10)), (dec!(0.40), dec!(10))]);
        let fill = vwap_cost(&book, Side::Sell, Size::new(dec!(12)).unwrap()).unwrap();
        // sells 10 @ 0.45 + 2 @ 0.40 = 4.5 + 0.8 = 5.3
        assert_eq!(fill.total_cost, dec!(5.3));
        assert_eq!(fill.levels_walked, 2);
    }

    #[test]
    fn zero_size_is_rejected() {
        let book = book_with_asks(&[(dec!(0.50), dec!(5))]);
        assert!(vwap_cost(&book, Side::Buy, Size::zero()).is_err());
    }
}
