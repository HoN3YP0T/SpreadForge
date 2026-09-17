//! `OrderGateway`: the seam between the state machine and an actual order
//! venue. `PaperGateway` simulates fills against the in-memory book (no
//! network, no exchange exposure) for PAPER mode and for testing the state
//! machine end-to-end. A live gateway (real signed CLOB orders) is a
//! separate, not-yet-built implementation - see Phase 10 notes: it needs
//! EIP-712 order signing, which requires an Ethereum-signing dependency
//! this project hasn't been asked to add yet.

use rust_decimal::Decimal;
use spreadforge_book::BookStore;
use spreadforge_common::{Price, Side, Size, TokenId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderType {
    Gtc,
    Fok,
    Fak,
}

#[derive(Debug, Clone)]
pub struct OrderRequest {
    pub token_id: TokenId,
    pub side: Side,
    pub size: Size,
    pub order_type: OrderType,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OrderOutcome {
    Filled {
        avg_price: Price,
        filled_size: Size,
        total_cost: Decimal,
    },
    PartiallyFilled {
        avg_price: Price,
        filled_size: Size,
        total_cost: Decimal,
        remaining: Size,
    },
    Rejected {
        reason: String,
    },
    TimedOut,
}

pub trait OrderGateway {
    fn submit_order(
        &self,
        req: OrderRequest,
    ) -> impl std::future::Future<Output = OrderOutcome> + Send;
}

/// Simulates fills by walking the current in-memory book, as if the order
/// were a marketable taker order. No network I/O, no real exposure.
pub struct PaperGateway<'a> {
    pub book_store: &'a BookStore,
    /// When set, the next `submit_order` call for a matching token returns
    /// this outcome instead of walking the book - lets tests exercise
    /// reject/timeout paths deterministically.
    pub force_outcome: Option<(TokenId, OrderOutcome)>,
}

impl<'a> PaperGateway<'a> {
    pub fn new(book_store: &'a BookStore) -> Self {
        Self {
            book_store,
            force_outcome: None,
        }
    }
}

impl OrderGateway for PaperGateway<'_> {
    async fn submit_order(&self, req: OrderRequest) -> OrderOutcome {
        if let Some((tok, outcome)) = &self.force_outcome {
            if *tok == req.token_id {
                return outcome.clone();
            }
        }

        match self.book_store.vwap_cost(&req.token_id, req.side, req.size) {
            Ok(fill) => OrderOutcome::Filled {
                avg_price: fill.avg_price,
                filled_size: fill.filled_size,
                total_cost: fill.total_cost,
            },
            Err(spreadforge_common::SpreadForgeError::InsufficientDepth) => {
                // FOK/FAK with insufficient depth partially fills up to
                // whatever's available; GTC would rest, which the paper
                // gateway models as a timeout for simplicity (nothing rests
                // in this simulation).
                match req.order_type {
                    OrderType::Fak => self.partial_fill_up_to_depth(&req),
                    OrderType::Fok => OrderOutcome::Rejected {
                        reason: "FOK: insufficient depth to fill entirely".into(),
                    },
                    OrderType::Gtc => OrderOutcome::TimedOut,
                }
            }
            Err(e) => OrderOutcome::Rejected {
                reason: e.to_string(),
            },
        }
    }
}

impl PaperGateway<'_> {
    fn partial_fill_up_to_depth(&self, req: &OrderRequest) -> OrderOutcome {
        // Walk down in size until it fits, in coarse steps - good enough
        // for a paper simulation, not a precision requirement.
        let mut probe = req.size.raw();
        let step = probe / Decimal::from(20);
        while probe > Decimal::ZERO {
            if let Ok(size) = Size::new(probe) {
                if let Ok(fill) = self.book_store.vwap_cost(&req.token_id, req.side, size) {
                    let remaining =
                        Size::new(req.size.raw() - fill.filled_size.raw()).unwrap_or(Size::zero());
                    return OrderOutcome::PartiallyFilled {
                        avg_price: fill.avg_price,
                        filled_size: fill.filled_size,
                        total_cost: fill.total_cost,
                        remaining,
                    };
                }
            }
            probe -= step.max(Decimal::new(1, 6));
        }
        OrderOutcome::Rejected {
            reason: "no depth at all".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use spreadforge_common::FeedTimestamp;

    fn store_with_ask(token: &str, price: Decimal, size: Decimal) -> BookStore {
        let mut store = BookStore::new();
        store.apply_snapshot(
            TokenId::from(token),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(Price::new(price).unwrap(), Size::new(size).unwrap())],
            None,
            FeedTimestamp::now(),
        );
        store
    }

    #[tokio::test]
    async fn fills_fully_when_depth_is_sufficient() {
        let store = store_with_ask("tok", dec!(0.5), dec!(100));
        let gw = PaperGateway::new(&store);
        let outcome = gw
            .submit_order(OrderRequest {
                token_id: TokenId::from("tok"),
                side: Side::Buy,
                size: Size::new(dec!(10)).unwrap(),
                order_type: OrderType::Gtc,
            })
            .await;
        assert!(matches!(outcome, OrderOutcome::Filled { .. }));
    }

    #[tokio::test]
    async fn gtc_with_insufficient_depth_is_modeled_as_timeout() {
        let store = store_with_ask("tok", dec!(0.5), dec!(2));
        let gw = PaperGateway::new(&store);
        let outcome = gw
            .submit_order(OrderRequest {
                token_id: TokenId::from("tok"),
                side: Side::Buy,
                size: Size::new(dec!(10)).unwrap(),
                order_type: OrderType::Gtc,
            })
            .await;
        assert_eq!(outcome, OrderOutcome::TimedOut);
    }

    #[tokio::test]
    async fn fok_with_insufficient_depth_is_rejected_not_partially_filled() {
        let store = store_with_ask("tok", dec!(0.5), dec!(2));
        let gw = PaperGateway::new(&store);
        let outcome = gw
            .submit_order(OrderRequest {
                token_id: TokenId::from("tok"),
                side: Side::Buy,
                size: Size::new(dec!(10)).unwrap(),
                order_type: OrderType::Fok,
            })
            .await;
        assert!(matches!(outcome, OrderOutcome::Rejected { .. }));
    }

    #[tokio::test]
    async fn fak_with_insufficient_depth_partially_fills() {
        let store = store_with_ask("tok", dec!(0.5), dec!(2));
        let gw = PaperGateway::new(&store);
        let outcome = gw
            .submit_order(OrderRequest {
                token_id: TokenId::from("tok"),
                side: Side::Buy,
                size: Size::new(dec!(10)).unwrap(),
                order_type: OrderType::Fak,
            })
            .await;
        assert!(matches!(outcome, OrderOutcome::PartiallyFilled { .. }));
    }

    #[tokio::test]
    async fn forced_outcome_overrides_book_state() {
        let store = store_with_ask("tok", dec!(0.5), dec!(100));
        let mut gw = PaperGateway::new(&store);
        gw.force_outcome = Some((
            TokenId::from("tok"),
            OrderOutcome::Rejected {
                reason: "forced".into(),
            },
        ));
        let outcome = gw
            .submit_order(OrderRequest {
                token_id: TokenId::from("tok"),
                side: Side::Buy,
                size: Size::new(dec!(10)).unwrap(),
                order_type: OrderType::Gtc,
            })
            .await;
        assert!(matches!(outcome, OrderOutcome::Rejected { reason } if reason == "forced"));
    }
}
