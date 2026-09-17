//! Event-emitting wrappers around this crate's pre-trade check and kill
//! switch. Every function here calls straight through to the unchanged
//! function in `checks.rs`/`kill_switch.rs` and only adds a
//! `bus.publish(...)` based on the result already computed - no existing
//! file in this crate is modified for the dashboard extension.

use crate::checks::{pre_trade_check, RiskRejection, TradeRequest};
use crate::kill_switch::{KillSwitch, KillSwitchTrigger};
use crate::limits::RiskLimits;
use crate::state::RiskState;
use chrono::{DateTime, Utc};
use spreadforge_common::FeedTimestamp;
use spreadforge_events::{AccountId, Event, EventBus};

#[allow(clippy::too_many_arguments)]
pub fn pre_trade_check_emit(
    limits: &RiskLimits,
    state: &RiskState,
    kill_switch: &KillSwitch,
    now: DateTime<Utc>,
    request: &TradeRequest,
    account_id: AccountId,
    relationship_id: &str,
    bus: &EventBus,
) -> Result<(), RiskRejection> {
    let result = pre_trade_check(limits, state, kill_switch, now, request);
    bus.publish(Event::RiskCheck {
        account_id,
        relationship_id: relationship_id.to_string(),
        passed: result.is_ok(),
        reason: result.as_ref().err().map(|e| e.to_string()),
        at: now,
    });
    result
}

pub fn trip_emit(
    kill_switch: &mut KillSwitch,
    trigger: KillSwitchTrigger,
    at: FeedTimestamp,
    account_id: Option<AccountId>,
    bus: &EventBus,
) {
    let trigger_desc = format!("{trigger:?}");
    let token_id = match &trigger {
        KillSwitchTrigger::StaleBook { token_id, .. }
        | KillSwitchTrigger::SequenceDesync { token_id, .. } => Some(token_id.clone()),
        _ => None,
    };
    let scope = if token_id.is_some() {
        "token"
    } else {
        "global"
    };
    kill_switch.trip(trigger, at);
    bus.publish(Event::KillSwitchTriggered {
        account_id,
        token_id,
        trigger: trigger_desc,
        scope: scope.to_string(),
        at: at.inner(),
    });
}

pub fn reset_global_emit(
    kill_switch: &mut KillSwitch,
    operator: &str,
    reason: &str,
    account_id: Option<AccountId>,
    bus: &EventBus,
) {
    kill_switch.reset_global(operator, reason);
    bus.publish(Event::KillSwitchReset {
        account_id,
        token_id: None,
        operator: operator.to_string(),
        reason: reason.to_string(),
        at: FeedTimestamp::now().inner(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kill_switch::KillSwitchTrigger;
    use rust_decimal_macros::dec;
    use spreadforge_common::{ConditionId, Size, TokenId};

    fn limits() -> RiskLimits {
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

    fn request() -> TradeRequest {
        TradeRequest {
            market_condition_id: ConditionId::from("0xabc"),
            event_id: "evt1".into(),
            order_size: Size::new(dec!(10)).unwrap(),
            notional: dec!(10),
            tokens_involved: vec![TokenId::from("a")],
        }
    }

    #[test]
    fn pre_trade_check_emit_publishes_pass_result_matching_the_unwrapped_function() {
        let state = RiskState::new(Utc::now());
        let ks = KillSwitch::new();
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let result = pre_trade_check_emit(
            &limits(),
            &state,
            &ks,
            Utc::now(),
            &request(),
            AccountId::new_v4(),
            "rel_1",
            &bus,
        );
        assert!(result.is_ok());
        match rx.try_recv().unwrap() {
            Event::RiskCheck { passed, reason, .. } => {
                assert!(passed);
                assert!(reason.is_none());
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn pre_trade_check_emit_publishes_rejection_reason_on_failure() {
        let state = RiskState::new(Utc::now());
        let ks = KillSwitch::new();
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let mut tight = limits();
        tight.max_order_size = Size::new(dec!(1)).unwrap();

        let result = pre_trade_check_emit(
            &tight,
            &state,
            &ks,
            Utc::now(),
            &request(),
            AccountId::new_v4(),
            "rel_1",
            &bus,
        );
        assert!(result.is_err());
        match rx.try_recv().unwrap() {
            Event::RiskCheck { passed, reason, .. } => {
                assert!(!passed);
                assert!(reason.is_some());
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn trip_emit_actually_trips_the_kill_switch_and_publishes() {
        let mut ks = KillSwitch::new();
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        trip_emit(
            &mut ks,
            KillSwitchTrigger::ApiFailure {
                context: "test".into(),
            },
            FeedTimestamp::now(),
            None,
            &bus,
        );

        assert!(ks.is_globally_tripped());
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::KillSwitchTriggered { .. }
        ));
    }

    #[test]
    fn reset_global_emit_actually_resets_and_publishes() {
        let mut ks = KillSwitch::new();
        ks.trip_global(
            KillSwitchTrigger::ApiFailure {
                context: "x".into(),
            },
            FeedTimestamp::now(),
        );
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        reset_global_emit(&mut ks, "ops@example.com", "investigated", None, &bus);

        assert!(!ks.is_globally_tripped());
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::KillSwitchReset { .. }
        ));
    }

    #[test]
    fn stale_book_trip_publishes_token_scope_not_global() {
        let mut ks = KillSwitch::new();
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let tok = TokenId::from("tok-a");

        trip_emit(
            &mut ks,
            KillSwitchTrigger::StaleBook {
                token_id: tok.clone(),
                age_ms: 5000,
            },
            FeedTimestamp::now(),
            None,
            &bus,
        );

        match rx.try_recv().unwrap() {
            Event::KillSwitchTriggered {
                scope, token_id, ..
            } => {
                assert_eq!(scope, "token");
                assert_eq!(token_id, Some(tok));
            }
            other => panic!("unexpected event {other:?}"),
        }
        assert!(!ks.is_globally_tripped());
    }
}
