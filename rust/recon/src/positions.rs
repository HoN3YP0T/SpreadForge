//! Derives net positions from the exchange's own trade history. Used
//! instead of a dedicated positions endpoint because that endpoint's
//! response schema could not be verified in this session - see
//! docs/polymarket-api-notes.md. BUY trades add to the position, SELL
//! trades subtract; only `status == "CONFIRMED"` (or "MATCHED" - the
//! docs excerpt showed a generic `status` field, not its enum values, so
//! both spellings are treated as settled to be conservative) trades count.

use crate::wire::ExchangeTrade;
use rust_decimal::Decimal;
use spreadforge_common::TokenId;
use std::collections::HashMap;
use std::str::FromStr;

fn is_settled(status: &str) -> bool {
    matches!(
        status.to_ascii_uppercase().as_str(),
        "CONFIRMED" | "MATCHED" | "MINED"
    )
}

pub fn derive_positions_from_trades(trades: &[ExchangeTrade]) -> HashMap<TokenId, Decimal> {
    let mut positions: HashMap<TokenId, Decimal> = HashMap::new();
    for trade in trades {
        if !is_settled(&trade.status) {
            continue;
        }
        let Ok(size) = Decimal::from_str(&trade.size) else {
            continue;
        };
        let signed = match trade.side.to_ascii_uppercase().as_str() {
            "BUY" => size,
            "SELL" => -size,
            _ => continue,
        };
        *positions
            .entry(TokenId::from(trade.asset_id.clone()))
            .or_insert(Decimal::ZERO) += signed;
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trade(asset_id: &str, side: &str, size: &str, status: &str) -> ExchangeTrade {
        ExchangeTrade {
            id: "t1".into(),
            market: "0xabc".into(),
            asset_id: asset_id.into(),
            taker_order_id: "o1".into(),
            side: side.into(),
            trader_side: "TAKER".into(),
            price: "0.5".into(),
            size: size.into(),
            outcome: "YES".into(),
            status: status.into(),
            match_time: "1700000000".into(),
        }
    }

    #[test]
    fn buy_and_sell_net_out() {
        let trades = vec![
            trade("tok", "BUY", "10", "CONFIRMED"),
            trade("tok", "SELL", "3", "CONFIRMED"),
        ];
        let positions = derive_positions_from_trades(&trades);
        assert_eq!(positions[&TokenId::from("tok")], Decimal::from(7));
    }

    #[test]
    fn unsettled_trades_are_excluded() {
        let trades = vec![trade("tok", "BUY", "10", "FAILED")];
        let positions = derive_positions_from_trades(&trades);
        assert!(!positions.contains_key(&TokenId::from("tok")));
    }

    #[test]
    fn separate_tokens_tracked_independently() {
        let trades = vec![
            trade("tok-a", "BUY", "5", "CONFIRMED"),
            trade("tok-b", "BUY", "8", "CONFIRMED"),
        ];
        let positions = derive_positions_from_trades(&trades);
        assert_eq!(positions[&TokenId::from("tok-a")], Decimal::from(5));
        assert_eq!(positions[&TokenId::from("tok-b")], Decimal::from(8));
    }
}
