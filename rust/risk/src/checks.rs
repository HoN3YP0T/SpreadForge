//! Hard pre-trade checks. Every one of these is a blocking gate evaluated
//! before a trade may enter LEG1 - none of them are advisory/logged-only.
//! `pre_trade_check` returns the *first* violated check as an error;
//! callers that want every violation at once can call the individual
//! `check_*` functions directly.

use crate::kill_switch::KillSwitch;
use crate::limits::RiskLimits;
use crate::state::RiskState;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use spreadforge_common::{ConditionId, Size, TokenId};

#[derive(Debug, Clone)]
pub struct TradeRequest {
    pub market_condition_id: ConditionId,
    /// Grouping key for per-event exposure. Polymarket's relationship
    /// config (Phase 2) does not currently carry a distinct event id per
    /// leg, so this defaults to the relationship id - every leg of one
    /// arb trade is, by construction, part of the same real-world event.
    pub event_id: String,
    pub order_size: Size,
    /// Total USDC notional committed across both legs of the trade.
    pub notional: Decimal,
    pub tokens_involved: Vec<TokenId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum RiskRejection {
    #[error("kill switch blocks new entries: {reason}")]
    KillSwitchBlocked { reason: String },
    #[error("order size {requested} exceeds max_order_size {limit}")]
    OrderSizeExceeded { requested: String, limit: String },
    #[error("market exposure {projected} would exceed max_per_market_exposure {limit}")]
    MarketExposureExceeded { projected: String, limit: String },
    #[error("event exposure {projected} would exceed max_per_event_exposure {limit}")]
    EventExposureExceeded { projected: String, limit: String },
    #[error("unhedged notional {projected} would exceed max_unhedged_notional {limit}")]
    UnhedgedNotionalExceeded { projected: String, limit: String },
    #[error("concurrent arb trades {current} at or above max_concurrent_arb_trades {limit}")]
    ConcurrentTradeLimitExceeded { current: u32, limit: u32 },
    #[error("open orders {projected} would exceed max_open_orders {limit}")]
    OpenOrderLimitExceeded { projected: u32, limit: u32 },
    #[error("daily loss limit reached: net pnl {net_pnl} <= -{limit}")]
    DailyLossLimitReached { net_pnl: String, limit: String },
}

pub fn pre_trade_check(
    limits: &RiskLimits,
    state: &RiskState,
    kill_switch: &KillSwitch,
    now: DateTime<Utc>,
    request: &TradeRequest,
) -> Result<(), RiskRejection> {
    for token_id in &request.tokens_involved {
        if kill_switch.blocks_leg1(token_id) {
            return Err(RiskRejection::KillSwitchBlocked {
                reason: format!("token {token_id} (or global) is kill-switch blocked"),
            });
        }
    }

    if request.order_size > limits.max_order_size {
        return Err(RiskRejection::OrderSizeExceeded {
            requested: request.order_size.to_string(),
            limit: limits.max_order_size.to_string(),
        });
    }

    let projected_market = state.market_exposure(&request.market_condition_id) + request.notional;
    if projected_market > limits.max_per_market_exposure {
        return Err(RiskRejection::MarketExposureExceeded {
            projected: projected_market.to_string(),
            limit: limits.max_per_market_exposure.to_string(),
        });
    }

    let projected_event = state.event_exposure(&request.event_id) + request.notional;
    if projected_event > limits.max_per_event_exposure {
        return Err(RiskRejection::EventExposureExceeded {
            projected: projected_event.to_string(),
            limit: limits.max_per_event_exposure.to_string(),
        });
    }

    let projected_unhedged = state.total_unhedged_notional() + request.notional;
    if projected_unhedged > limits.max_unhedged_notional {
        return Err(RiskRejection::UnhedgedNotionalExceeded {
            projected: projected_unhedged.to_string(),
            limit: limits.max_unhedged_notional.to_string(),
        });
    }

    if state.concurrent_trades() >= limits.max_concurrent_arb_trades {
        return Err(RiskRejection::ConcurrentTradeLimitExceeded {
            current: state.concurrent_trades(),
            limit: limits.max_concurrent_arb_trades,
        });
    }

    let projected_open_orders = state.open_orders() + 2; // this trade will open 2 legs
    if projected_open_orders > limits.max_open_orders {
        return Err(RiskRejection::OpenOrderLimitExceeded {
            projected: projected_open_orders,
            limit: limits.max_open_orders,
        });
    }

    let net_pnl = state.daily_net_pnl(now);
    if net_pnl <= -limits.daily_loss_limit {
        return Err(RiskRejection::DailyLossLimitReached {
            net_pnl: net_pnl.to_string(),
            limit: limits.daily_loss_limit.to_string(),
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn base_limits() -> RiskLimits {
        RiskLimits {
            max_order_size: Size::new(dec!(1000)).unwrap(),
            max_per_market_exposure: dec!(5000),
            max_per_event_exposure: dec!(15000),
            max_unhedged_notional: dec!(10000),
            max_unhedged_seconds: 30,
            max_concurrent_arb_trades: 5,
            max_open_orders: 20,
            daily_loss_limit: dec!(2000),
        }
    }

    fn base_request() -> TradeRequest {
        TradeRequest {
            market_condition_id: ConditionId::from("0xabc"),
            event_id: "evt1".into(),
            order_size: Size::new(dec!(100)).unwrap(),
            notional: dec!(100),
            tokens_involved: vec![TokenId::from("tok-a"), TokenId::from("tok-b")],
        }
    }

    #[test]
    fn passes_when_nothing_is_near_a_limit() {
        let limits = base_limits();
        let state = RiskState::new(Utc::now());
        let ks = KillSwitch::new();
        assert!(pre_trade_check(&limits, &state, &ks, Utc::now(), &base_request()).is_ok());
    }

    #[test]
    fn kill_switch_hard_blocks_even_when_every_other_limit_is_fine() {
        let limits = base_limits();
        let state = RiskState::new(Utc::now());
        let mut ks = KillSwitch::new();
        ks.trip_token(
            TokenId::from("tok-a"),
            crate::kill_switch::KillSwitchTrigger::StaleBook {
                token_id: TokenId::from("tok-a"),
                age_ms: 9999,
            },
            spreadforge_common::FeedTimestamp::now(),
        );
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &base_request()).unwrap_err();
        assert!(matches!(err, RiskRejection::KillSwitchBlocked { .. }));
    }

    #[test]
    fn order_size_over_limit_is_hard_blocked() {
        let limits = base_limits();
        let state = RiskState::new(Utc::now());
        let ks = KillSwitch::new();
        let mut req = base_request();
        req.order_size = Size::new(dec!(1001)).unwrap();
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &req).unwrap_err();
        assert!(matches!(err, RiskRejection::OrderSizeExceeded { .. }));
    }

    #[test]
    fn market_exposure_over_limit_is_hard_blocked() {
        let limits = base_limits();
        let mut state = RiskState::new(Utc::now());
        state.open_trade(
            uuid::Uuid::new_v4(),
            ConditionId::from("0xabc"),
            "evt1".into(),
            dec!(4950),
            spreadforge_common::FeedTimestamp::now(),
            2,
        );
        let ks = KillSwitch::new();
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &base_request()).unwrap_err();
        assert!(matches!(err, RiskRejection::MarketExposureExceeded { .. }));
    }

    #[test]
    fn event_exposure_over_limit_is_hard_blocked() {
        let limits = base_limits();
        let mut state = RiskState::new(Utc::now());
        // Spread across different markets but the same event, so market
        // exposure alone wouldn't trip - only the event-level aggregate does.
        state.open_trade(
            uuid::Uuid::new_v4(),
            ConditionId::from("0x1"),
            "evt1".into(),
            dec!(4990),
            spreadforge_common::FeedTimestamp::now(),
            2,
        );
        state.open_trade(
            uuid::Uuid::new_v4(),
            ConditionId::from("0x2"),
            "evt1".into(),
            dec!(4990),
            spreadforge_common::FeedTimestamp::now(),
            2,
        );
        state.open_trade(
            uuid::Uuid::new_v4(),
            ConditionId::from("0x3"),
            "evt1".into(),
            dec!(4990),
            spreadforge_common::FeedTimestamp::now(),
            2,
        );
        let ks = KillSwitch::new();
        let mut req = base_request();
        req.market_condition_id = ConditionId::from("0x4"); // different market, same event
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &req).unwrap_err();
        assert!(matches!(err, RiskRejection::EventExposureExceeded { .. }));
    }

    #[test]
    fn unhedged_notional_over_limit_is_hard_blocked() {
        let limits = base_limits();
        let mut state = RiskState::new(Utc::now());
        for i in 0..15 {
            state.open_trade(
                uuid::Uuid::new_v4(),
                ConditionId::from(format!("0x{i}").as_str()),
                format!("evt{i}"),
                dec!(700),
                spreadforge_common::FeedTimestamp::now(),
                2,
            );
        }
        let ks = KillSwitch::new();
        let mut req = base_request();
        req.market_condition_id = ConditionId::from("0xnew");
        req.event_id = "evt-new".into();
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &req).unwrap_err();
        assert!(matches!(
            err,
            RiskRejection::UnhedgedNotionalExceeded { .. }
        ));
    }

    #[test]
    fn concurrent_trade_limit_is_hard_blocked() {
        let limits = base_limits();
        let mut state = RiskState::new(Utc::now());
        for i in 0..5 {
            state.open_trade(
                uuid::Uuid::new_v4(),
                ConditionId::from(format!("0x{i}").as_str()),
                format!("evt{i}"),
                dec!(1),
                spreadforge_common::FeedTimestamp::now(),
                2,
            );
        }
        let ks = KillSwitch::new();
        let mut req = base_request();
        req.market_condition_id = ConditionId::from("0xnew");
        req.event_id = "evt-new".into();
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &req).unwrap_err();
        assert!(matches!(
            err,
            RiskRejection::ConcurrentTradeLimitExceeded { .. }
        ));
    }

    #[test]
    fn open_order_limit_is_hard_blocked() {
        let mut limits = base_limits();
        limits.max_open_orders = 1; // any new trade needs 2
        let state = RiskState::new(Utc::now());
        let ks = KillSwitch::new();
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &base_request()).unwrap_err();
        assert!(matches!(err, RiskRejection::OpenOrderLimitExceeded { .. }));
    }

    #[test]
    fn daily_loss_limit_halts_all_new_trades_once_reached() {
        let limits = base_limits();
        let mut state = RiskState::new(Utc::now());
        let id = uuid::Uuid::new_v4();
        state.open_trade(
            id,
            ConditionId::from("0xabc"),
            "evt1".into(),
            dec!(1000),
            spreadforge_common::FeedTimestamp::now(),
            2,
        );
        state.close_trade(id, dec!(-2000), Utc::now(), 2); // realize exactly the daily loss limit
        let ks = KillSwitch::new();
        let err = pre_trade_check(&limits, &state, &ks, Utc::now(), &base_request()).unwrap_err();
        assert!(matches!(err, RiskRejection::DailyLossLimitReached { .. }));
    }

    #[test]
    fn daily_loss_limit_does_not_block_when_still_under_it() {
        let limits = base_limits();
        let mut state = RiskState::new(Utc::now());
        let id = uuid::Uuid::new_v4();
        state.open_trade(
            id,
            ConditionId::from("0xabc"),
            "evt1".into(),
            dec!(1000),
            spreadforge_common::FeedTimestamp::now(),
            2,
        );
        state.close_trade(id, dec!(-500), Utc::now(), 2);
        let ks = KillSwitch::new();
        assert!(pre_trade_check(&limits, &state, &ks, Utc::now(), &base_request()).is_ok());
    }
}
