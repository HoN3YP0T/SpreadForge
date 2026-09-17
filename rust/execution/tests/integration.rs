//! Integration tests for the full execution pipeline: risk pre-trade gate
//! -> state machine -> paper order gateway -> risk state bookkeeping ->
//! kill switch, wired together the way a real orchestrator would use them
//! (each module's own unit tests already cover it in isolation; these
//! prove the modules compose correctly, including the failure modes the
//! project explicitly calls out: reject, partial fill/disappearing
//! liquidity requiring unwind, and a reconciliation mismatch tripping the
//! kill switch and blocking further LEG1 entries).

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use spreadforge_book::BookStore;
use spreadforge_common::{FeedTimestamp, Price, Side, Size, TokenId};
use spreadforge_execution::{
    Event, ExecutionMachine, OrderGateway, OrderOutcome, OrderRequest, OrderType, PaperGateway,
    State,
};
use spreadforge_risk::{
    pre_trade_check, KillSwitch, KillSwitchTrigger, RiskLimits, RiskRejection, RiskState,
    TradeRequest,
};

fn generous_limits() -> RiskLimits {
    RiskLimits {
        max_order_size: Size::new(dec!(1000)).unwrap(),
        max_per_market_exposure: dec!(5000),
        max_per_event_exposure: dec!(15000),
        max_unhedged_notional: dec!(10000),
        max_unhedged_seconds: 30,
        max_concurrent_arb_trades: 10,
        max_open_orders: 50,
        daily_loss_limit: dec!(2000),
    }
}

fn store_with_asks(yes: (&str, Decimal, Decimal), no: (&str, Decimal, Decimal)) -> BookStore {
    let mut store = BookStore::new();
    store.apply_snapshot(
        TokenId::from(yes.0),
        Price::new(dec!(0.01)).unwrap(),
        Size::new(dec!(1)).unwrap(),
        false,
        vec![],
        vec![(Price::new(yes.1).unwrap(), Size::new(yes.2).unwrap())],
        None,
        FeedTimestamp::now(),
    );
    store.apply_snapshot(
        TokenId::from(no.0),
        Price::new(dec!(0.01)).unwrap(),
        Size::new(dec!(1)).unwrap(),
        false,
        vec![],
        vec![(Price::new(no.1).unwrap(), Size::new(no.2).unwrap())],
        None,
        FeedTimestamp::now(),
    );
    store
}

/// Happy path: risk approves, both legs fill fully via the paper gateway,
/// the state machine reaches COMPLETE, and risk state's exposure returns
/// to zero once the trade closes.
#[tokio::test]
async fn full_paired_execution_end_to_end() {
    let store = store_with_asks(
        ("yes", dec!(0.45), dec!(100)),
        ("no", dec!(0.50), dec!(100)),
    );
    let gateway = PaperGateway::new(&store);
    let limits = generous_limits();
    let mut risk_state = RiskState::new(Utc::now());
    let kill_switch = KillSwitch::new();

    let request = TradeRequest {
        market_condition_id: "0xabc".into(),
        event_id: "evt1".into(),
        order_size: Size::new(dec!(10)).unwrap(),
        notional: dec!(9.5),
        tokens_involved: vec![TokenId::from("yes"), TokenId::from("no")],
    };
    assert!(pre_trade_check(&limits, &risk_state, &kill_switch, Utc::now(), &request).is_ok());

    let mut machine = ExecutionMachine::new("rel_1");
    machine.apply(Event::BeginValidation).unwrap();
    machine.apply(Event::ValidationPassed).unwrap();
    machine.apply(Event::RiskApproved).unwrap();

    let trade_id = machine.id;
    risk_state.open_trade(
        trade_id,
        "0xabc".into(),
        "evt1".into(),
        dec!(9.5),
        FeedTimestamp::now(),
        2,
    );

    let leg1 = gateway
        .submit_order(OrderRequest {
            token_id: TokenId::from("yes"),
            side: Side::Buy,
            size: Size::new(dec!(10)).unwrap(),
            order_type: OrderType::Fok,
        })
        .await;
    assert!(matches!(leg1, OrderOutcome::Filled { .. }));
    machine.apply(Event::Leg1Filled).unwrap();
    assert_eq!(machine.state(), State::Leg2);

    let leg2 = gateway
        .submit_order(OrderRequest {
            token_id: TokenId::from("no"),
            side: Side::Buy,
            size: Size::new(dec!(10)).unwrap(),
            order_type: OrderType::Fok,
        })
        .await;
    assert!(matches!(leg2, OrderOutcome::Filled { .. }));
    machine.apply(Event::Leg2Filled).unwrap();
    assert_eq!(machine.state(), State::Hedged);

    machine.apply(Event::FinalizeRecorded).unwrap();
    assert_eq!(machine.state(), State::Complete);
    assert!(machine.state().is_terminal());

    risk_state.close_trade(trade_id, dec!(0.5), Utc::now(), 2);
    assert_eq!(risk_state.market_exposure(&"0xabc".into()), Decimal::ZERO);
    assert_eq!(risk_state.concurrent_trades(), 0);
}

/// Fault injection: reject. The risk gate rejects before any order is
/// submitted - the gateway is never touched, and the state machine records
/// zero exposure.
#[test]
fn risk_rejection_prevents_any_order_from_ever_being_submitted() {
    let mut tight_limits = generous_limits();
    tight_limits.max_order_size = Size::new(dec!(1)).unwrap(); // trade wants 10

    let risk_state = RiskState::new(Utc::now());
    let kill_switch = KillSwitch::new();
    let request = TradeRequest {
        market_condition_id: "0xabc".into(),
        event_id: "evt1".into(),
        order_size: Size::new(dec!(10)).unwrap(),
        notional: dec!(9.5),
        tokens_involved: vec![TokenId::from("yes"), TokenId::from("no")],
    };

    let check = pre_trade_check(
        &tight_limits,
        &risk_state,
        &kill_switch,
        Utc::now(),
        &request,
    );
    let err = check.unwrap_err();
    assert!(matches!(err, RiskRejection::OrderSizeExceeded { .. }));

    // Because the check failed, the orchestrator applies RiskRejected
    // instead of RiskApproved - the machine never reaches Leg1, so no
    // gateway call was ever made (nothing in this test constructed one).
    let mut machine = ExecutionMachine::new("rel_1");
    machine.apply(Event::BeginValidation).unwrap();
    machine.apply(Event::ValidationPassed).unwrap();
    machine
        .apply(Event::RiskRejected {
            reason: err.to_string(),
        })
        .unwrap();
    assert_eq!(machine.state(), State::RejectedPreTrade);
    assert!(!machine.state().has_exposure());
}

/// Fault injection: disappearing liquidity forces an unwind of leg1's
/// exposure, and risk state correctly reflects the (losing) unwind once closed.
#[tokio::test]
async fn disappearing_liquidity_before_leg2_forces_unwind() {
    // Leg1 has depth; leg2's book is thin (will FOK-reject at trade size).
    let store = store_with_asks(("yes", dec!(0.45), dec!(100)), ("no", dec!(0.50), dec!(2)));
    let gateway = PaperGateway::new(&store);
    let mut risk_state = RiskState::new(Utc::now());

    let mut machine = ExecutionMachine::new("rel_1");
    for event in [
        Event::BeginValidation,
        Event::ValidationPassed,
        Event::RiskApproved,
    ] {
        machine.apply(event).unwrap();
    }
    let trade_id = machine.id;
    risk_state.open_trade(
        trade_id,
        "0xabc".into(),
        "evt1".into(),
        dec!(9.5),
        FeedTimestamp::now(),
        1,
    );

    let leg1 = gateway
        .submit_order(OrderRequest {
            token_id: TokenId::from("yes"),
            side: Side::Buy,
            size: Size::new(dec!(10)).unwrap(),
            order_type: OrderType::Fok,
        })
        .await;
    assert!(matches!(leg1, OrderOutcome::Filled { .. }));
    machine.apply(Event::Leg1Filled).unwrap();

    // Leg2 can't fill at the required size -> FOK rejects.
    let leg2 = gateway
        .submit_order(OrderRequest {
            token_id: TokenId::from("no"),
            side: Side::Buy,
            size: Size::new(dec!(10)).unwrap(),
            order_type: OrderType::Fok,
        })
        .await;
    assert!(matches!(leg2, OrderOutcome::Rejected { .. }));
    machine
        .apply(Event::Leg2Rejected {
            reason: "insufficient depth".into(),
        })
        .unwrap();
    assert_eq!(machine.state(), State::Leg2LiquidityGone);
    assert!(machine.state().has_exposure());

    machine
        .apply(Event::ForceUnwind {
            reason: "leg2 liquidity gone".into(),
        })
        .unwrap();
    assert_eq!(machine.state(), State::UnwindInProgress);

    // Unwind: sell the leg1 position back (paper gateway walks the bid
    // side; our fixture only set up asks, so simulate the unwind result
    // directly at a modest loss rather than depending on bid depth here).
    machine.apply(Event::UnwindComplete).unwrap();
    assert_eq!(machine.state(), State::Unwound);
    assert!(machine.state().is_terminal());

    risk_state.close_trade(trade_id, dec!(-0.75), Utc::now(), 1);
    assert_eq!(risk_state.market_exposure(&"0xabc".into()), Decimal::ZERO);
    assert!(risk_state.daily_net_pnl(Utc::now()) < Decimal::ZERO);
}

/// Fault injection: a reconciliation mismatch trips the kill switch, which
/// then hard-blocks every subsequent LEG1 entry until an explicit reset -
/// ties recon's Correction detection to risk's pre-trade gate the way a
/// real orchestrator would.
#[test]
fn reconciliation_mismatch_trips_kill_switch_and_blocks_new_leg1_entries() {
    use spreadforge_recon::{reconcile, LocalSnapshot};

    let mut local = LocalSnapshot::new();
    local.apply_fill(TokenId::from("yes"), dec!(15)); // local thinks 15
    let mut exchange_positions = std::collections::HashMap::new();
    exchange_positions.insert(TokenId::from("yes"), dec!(10)); // exchange says 10

    let report = reconcile(&local, &[], &exchange_positions);
    assert!(!report.is_clean());

    let mut kill_switch = KillSwitch::new();
    kill_switch.trip(
        KillSwitchTrigger::ReconciliationMismatch {
            detail: format!("{} corrections found", report.corrections.len()),
        },
        FeedTimestamp::now(),
    );

    let limits = generous_limits();
    let risk_state = RiskState::new(Utc::now());
    let request = TradeRequest {
        market_condition_id: "0xabc".into(),
        event_id: "evt1".into(),
        order_size: Size::new(dec!(10)).unwrap(),
        notional: dec!(9.5),
        tokens_involved: vec![TokenId::from("yes"), TokenId::from("no")],
    };

    let err =
        pre_trade_check(&limits, &risk_state, &kill_switch, Utc::now(), &request).unwrap_err();
    assert!(matches!(err, RiskRejection::KillSwitchBlocked { .. }));

    // A fresh execution machine gets RiskRejected, never RiskApproved - it
    // can never reach Leg1 while the kill switch is tripped.
    let mut machine = ExecutionMachine::new("rel_2");
    machine.apply(Event::BeginValidation).unwrap();
    machine.apply(Event::ValidationPassed).unwrap();
    machine
        .apply(Event::RiskRejected {
            reason: err.to_string(),
        })
        .unwrap();
    assert_eq!(machine.state(), State::RejectedPreTrade);

    // Only an explicit reset clears it - and pre_trade_check must be
    // re-evaluated afterward (it is not implicitly retried).
    kill_switch.reset_global(
        "ops@example.com",
        "position mismatch investigated and resolved",
    );
    assert!(pre_trade_check(&limits, &risk_state, &kill_switch, Utc::now(), &request).is_ok());
}
