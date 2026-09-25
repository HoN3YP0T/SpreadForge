use super::*;
use rust_decimal_macros::dec;
use spreadforge_arb::relationship::Leg;
use spreadforge_arb::{Relationship as Rel, RelationshipStatus, RelationshipType};
use spreadforge_book::BookSide;
use spreadforge_common::{FeedTimestamp, Price};
use spreadforge_feed::FeedEventKind;
use spreadforge_risk::{KillSwitch, KillSwitchTrigger, RiskState};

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

fn params() -> ArbParams {
    default_arb_params(dec!(0.01), 0)
}

fn yes_no_relationship() -> Rel {
    Rel {
        id: "rel_test".into(),
        kind: RelationshipType::YesNoComplement,
        status: RelationshipStatus::Tradable,
        legs: vec![
            Leg {
                token_id: TokenId::from("yes"),
                outcome: "YES".into(),
                market_condition_id: "0xabc".into(),
                market_slug: Some("test-market".into()),
            },
            Leg {
                token_id: TokenId::from("no"),
                outcome: "NO".into(),
                market_condition_id: "0xabc".into(),
                market_slug: Some("test-market".into()),
            },
        ],
        settlement_value: "1.0".into(),
    }
}

fn snapshot(
    store: &mut BookStore,
    token: &str,
    asks: &[(Decimal, Decimal)],
    bids: &[(Decimal, Decimal)],
) {
    let conv = |v: &[(Decimal, Decimal)]| {
        v.iter()
            .map(|(p, s)| (Price::new(*p).unwrap(), Size::new(*s).unwrap()))
            .collect::<Vec<_>>()
    };
    store.apply_snapshot(
        TokenId::from(token),
        Price::new(dec!(0.01)).unwrap(),
        Size::new(dec!(1)).unwrap(),
        false,
        conv(bids),
        conv(asks),
        None,
        FeedTimestamp::now(),
    );
}

fn store_with_asks(yes: (Decimal, Decimal), no: (Decimal, Decimal)) -> BookStore {
    let mut store = BookStore::new();
    snapshot(&mut store, "yes", &[yes], &[]);
    snapshot(&mut store, "no", &[no], &[]);
    store
}

fn add_bid(store: &mut BookStore, token: &str, price: Decimal, size: Decimal) {
    let outcome = store.apply_level_update(
        &TokenId::from(token),
        BookSide::Bid,
        Price::new(price).unwrap(),
        Size::new(size).unwrap(),
        None,
        FeedTimestamp::now(),
    );
    assert_eq!(outcome, spreadforge_book::ApplyOutcome::Applied);
}

fn detect(store: &BookStore, size: Decimal) -> Opportunity {
    detect_relationship_opportunity(
        &yes_no_relationship(),
        store,
        &params(),
        Size::new(size).unwrap(),
    )
    .unwrap()
}

// ---- execute_opportunity (all three phases) ------------------------------

#[tokio::test]
async fn full_fill_reaches_complete_with_the_locked_in_edge_as_pnl() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&store, dec!(10));
    let mut risk_state = RiskState::new(Utc::now());
    let mut kill_switch = KillSwitch::new();
    let (_id, outcome) = execute_opportunity(
        &yes_no_relationship(),
        &opp,
        &store,
        &generous_limits(),
        &params(),
        &mut risk_state,
        &mut kill_switch,
    )
    .await;
    match outcome {
        TradeOutcome::Complete {
            realized_pnl,
            fills,
        } => {
            assert_eq!(realized_pnl, dec!(0.5));
            assert_eq!(fills.len(), 2);
            assert_eq!(
                fills[0].levels,
                vec![(
                    Price::new(dec!(0.45)).unwrap(),
                    Size::new(dec!(10)).unwrap()
                )]
            );
        }
        other => panic!("expected Complete, got {other:?}"),
    }
    assert_eq!(risk_state.concurrent_trades(), 0);
    assert_eq!(risk_state.market_exposure(&"0xabc".into()), Decimal::ZERO);
    assert_eq!(risk_state.daily_net_pnl(Utc::now()), dec!(0.5));
}

#[tokio::test]
async fn fees_from_actual_fills_reduce_realized_pnl() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&store, dec!(10));
    let fee_params = default_arb_params(dec!(0.0), 400);
    let mut risk_state = RiskState::new(Utc::now());
    let mut kill_switch = KillSwitch::new();
    let (_id, outcome) = execute_opportunity(
        &yes_no_relationship(),
        &opp,
        &store,
        &generous_limits(),
        &fee_params,
        &mut risk_state,
        &mut kill_switch,
    )
    .await;
    // fee = size * 0.04 * p * (1-p): 10*0.04*0.45*0.55 + 10*0.04*0.5*0.5
    let expected_fees = dec!(0.099) + dec!(0.1);
    match outcome {
        TradeOutcome::Complete {
            realized_pnl,
            fills,
        } => {
            assert_eq!(fills.iter().map(|f| f.fee).sum::<Decimal>(), expected_fees);
            assert_eq!(realized_pnl, dec!(0.5) - expected_fees);
        }
        other => panic!("expected Complete, got {other:?}"),
    }
}

#[tokio::test]
async fn risk_rejection_never_touches_the_gateway() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&store, dec!(10));
    let mut tight = generous_limits();
    tight.max_order_size = Size::new(dec!(1)).unwrap();
    let mut risk_state = RiskState::new(Utc::now());
    let mut kill_switch = KillSwitch::new();
    let (_id, outcome) = execute_opportunity(
        &yes_no_relationship(),
        &opp,
        &store,
        &tight,
        &params(),
        &mut risk_state,
        &mut kill_switch,
    )
    .await;
    assert!(matches!(outcome, TradeOutcome::RejectedPreTrade { .. }));
    assert!(outcome.fills().is_empty());
    assert_eq!(risk_state.concurrent_trades(), 0);
}

#[tokio::test]
async fn leg2_liquidity_gone_unwinds_leg1_and_books_the_real_loss() {
    let mut store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(2)));
    add_bid(&mut store, "yes", dec!(0.40), dec!(100));
    let detect_store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&detect_store, dec!(10));

    let mut risk_state = RiskState::new(Utc::now());
    let mut kill_switch = KillSwitch::new();
    let (_id, outcome) = execute_opportunity(
        &yes_no_relationship(),
        &opp,
        &store,
        &generous_limits(),
        &params(),
        &mut risk_state,
        &mut kill_switch,
    )
    .await;
    match outcome {
        // bought 10 @ 0.45, sold 10 @ 0.40 -> -0.5
        TradeOutcome::Unwound {
            realized_pnl,
            fills,
        } => {
            assert_eq!(realized_pnl, dec!(-0.5));
            assert_eq!(fills.len(), 2);
            assert_eq!(fills[1].side, Side::Sell);
        }
        other => panic!("expected Unwound, got {other:?}"),
    }
    assert_eq!(risk_state.concurrent_trades(), 0);
    assert!(!kill_switch.is_globally_tripped());
    assert_eq!(risk_state.daily_net_pnl(Utc::now()), dec!(-0.5));
}

#[tokio::test]
async fn a_failed_unwind_trips_the_kill_switch_and_books_the_entry_as_lost() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(0.001)));
    let detect_store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&detect_store, dec!(10));
    let mut risk_state = RiskState::new(Utc::now());
    let mut kill_switch = KillSwitch::new();
    let (_id, outcome) = execute_opportunity(
        &yes_no_relationship(),
        &opp,
        &store,
        &generous_limits(),
        &params(),
        &mut risk_state,
        &mut kill_switch,
    )
    .await;
    match outcome {
        TradeOutcome::UnwindFailed { realized_pnl, .. } => assert_eq!(realized_pnl, dec!(-4.5)),
        other => panic!("expected UnwindFailed, got {other:?}"),
    }
    assert!(kill_switch.is_globally_tripped());
}

// ---- config loading ---------------------------------------------------------

fn assert_limits_eq(a: &RiskLimits, b: &RiskLimits) {
    assert_eq!(a.max_order_size, b.max_order_size);
    assert_eq!(a.max_per_market_exposure, b.max_per_market_exposure);
    assert_eq!(a.max_per_event_exposure, b.max_per_event_exposure);
    assert_eq!(a.max_unhedged_notional, b.max_unhedged_notional);
    assert_eq!(a.max_unhedged_seconds, b.max_unhedged_seconds);
    assert_eq!(a.max_concurrent_arb_trades, b.max_concurrent_arb_trades);
    assert_eq!(a.max_open_orders, b.max_open_orders);
    assert_eq!(a.daily_loss_limit, b.daily_loss_limit);
}

#[test]
fn load_risk_limits_falls_back_to_defaults_with_no_path() {
    assert_limits_eq(&load_risk_limits(None).unwrap(), &default_risk_limits());
}

#[test]
fn load_risk_limits_reads_the_limits_field_of_a_signed_file() {
    use spreadforge_risk::sign_risk_limits;
    let path =
        std::env::temp_dir().join(format!("hotpath-test-risk-limits-{}.json", Uuid::new_v4()));
    let signed = sign_risk_limits(
        generous_limits(),
        "test",
        "2026-01-01T00:00:00Z",
        b"test-key",
    )
    .unwrap();
    std::fs::write(&path, serde_json::to_string(&signed).unwrap()).unwrap();
    assert_limits_eq(&load_risk_limits(Some(&path)).unwrap(), &generous_limits());
    std::fs::remove_file(&path).ok();
}

#[test]
fn load_relationships_reads_per_market_fee_rates_and_generation_time() {
    let json = r#"{
        "version": "v1",
        "generated_at": "2026-09-24T00:00:00Z",
        "relationships": [{
            "id": "r1", "type": "YES_NO_COMPLEMENT", "status": "TRADABLE", "settlement_value": "1.0",
            "legs": [
                {"token_id": "a", "outcome": "YES", "market_condition_id": "0xm", "fee_rate_bps": 400},
                {"token_id": "b", "outcome": "NO", "market_condition_id": "0xm", "fee_rate_bps": 400}
            ]
        }]
    }"#;
    let path = std::env::temp_dir().join(format!("rels-{}.json", Uuid::new_v4()));
    std::fs::write(&path, json).unwrap();
    let loaded = load_relationships(&path).unwrap();
    std::fs::remove_file(&path).ok();
    assert_eq!(
        loaded.fee_rate_bps.get(&ConditionId::from("0xm")),
        Some(&400)
    );
    assert!(loaded.generated_at.is_some());
    assert_eq!(loaded.config.relationships.len(), 1);
}

#[test]
fn prepare_relationships_counts_invalid_and_non_executable_entries_honestly() {
    let mut three_leg = yes_no_relationship();
    three_leg.id = "three".into();
    three_leg.legs.push(Leg {
        token_id: TokenId::from("maybe"),
        outcome: "YES".into(),
        market_condition_id: "0xdef".into(),
        market_slug: None,
    });
    let mut dup = yes_no_relationship();
    dup.id = "dup".into();
    dup.legs[1].token_id = TokenId::from("yes");
    let mut review = yes_no_relationship();
    review.id = "review".into();
    review.status = RelationshipStatus::NeedsReview;

    let loaded = LoadedRelationships::from_config(RelationshipConfig {
        version: "v".into(),
        relationships: vec![yes_no_relationship(), three_leg, dup, review],
    });
    let prepared = prepare_relationships(loaded, Size::new(dec!(10)).unwrap(), 700).unwrap();
    assert_eq!(prepared.info.relationships_in_file, 4);
    assert_eq!(prepared.info.tradable, 3);
    assert_eq!(prepared.info.executable, 1);
    assert_eq!(prepared.info.not_executable, 1);
    assert_eq!(prepared.info.invalid, 1);
    assert_eq!(
        prepared.tokens,
        vec![TokenId::from("no"), TokenId::from("yes")]
    );
    let dup_summary = prepared
        .catalog
        .relationships
        .iter()
        .find(|r| r.id == "dup")
        .unwrap();
    assert!(dup_summary
        .not_executable_reason
        .as_ref()
        .unwrap()
        .contains("more than once"));
    // Unknown fee rate falls back to the default and says so.
    assert_eq!(
        prepared.catalog.relationships[0].legs[0].fee_rate_source,
        "default"
    );
    assert_eq!(prepared.catalog.relationships[0].legs[0].fee_rate_bps, 700);
}

#[test]
fn prepare_relationships_refuses_a_file_with_nothing_executable() {
    let mut review = yes_no_relationship();
    review.status = RelationshipStatus::NeedsReview;
    let loaded = LoadedRelationships::from_config(RelationshipConfig {
        version: "v".into(),
        relationships: vec![review],
    });
    assert!(prepare_relationships(loaded, Size::new(dec!(10)).unwrap(), 700).is_err());
}

// ---- account routing ---------------------------------------------------------

fn test_account(label: &str, mode: AccountMode, enabled: bool, capital: Decimal) -> AccountContext {
    let account = Account {
        id: AccountId::new_v4(),
        label: label.into(),
        mode,
        enabled,
        capital_allocation: capital,
        created_at: Utc::now(),
    };
    AccountContext::new(account, generous_limits(), Utc::now())
}

fn registry_with(accounts: Vec<AccountContext>) -> AccountRegistry {
    let mut reg = AccountRegistry::new();
    for a in accounts {
        reg.add(a).unwrap();
    }
    reg
}

#[test]
fn routing_picks_an_enabled_paper_account_with_enough_cash_and_leaves_it_in_the_registry() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&store, dec!(10));
    let paper = test_account("paper", AccountMode::Paper, true, dec!(100));
    let paper_id = paper.account.id;
    let mut reg = registry_with(vec![
        test_account("disabled", AccountMode::Paper, false, dec!(100)),
        test_account("live", AccountMode::Live, true, dec!(100)),
        paper,
    ]);
    let (id, approved) =
        select_and_approve(&mut reg, &yes_no_relationship(), &opp, Utc::now()).unwrap();
    assert_eq!(id, paper_id);
    // Still visible (e.g. to GET /state and to kill-switch commands), with
    // the trade recorded as open.
    let ctx = reg.get(&paper_id).unwrap();
    assert_eq!(ctx.risk_state.concurrent_trades(), 1);
    let _ = approved;
}

#[test]
fn routing_reports_capacity_problems_precisely() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&store, dec!(10));

    let mut none = registry_with(vec![test_account(
        "live",
        AccountMode::Live,
        true,
        dec!(100),
    )]);
    assert!(matches!(
        select_and_approve(&mut none, &yes_no_relationship(), &opp, Utc::now()),
        Err(SelectionError::Capacity(r)) if r.contains("no enabled PAPER")
    ));

    let mut poor = registry_with(vec![test_account(
        "poor",
        AccountMode::Paper,
        true,
        dec!(5),
    )]);
    match select_and_approve(&mut poor, &yes_no_relationship(), &opp, Utc::now()) {
        Err(SelectionError::Capacity(r)) => {
            assert!(r.contains("insufficient paper cash"), "{r}");
            assert!(r.contains("best available 5"), "{r}");
        }
        other => panic!("unexpected {other:?}"),
    }

    let mut tripped_acct = test_account("tripped", AccountMode::Paper, true, dec!(100));
    tripped_acct.kill_switch.trip_global(
        KillSwitchTrigger::ApiFailure {
            context: "x".into(),
        },
        FeedTimestamp::now(),
    );
    let mut tripped = registry_with(vec![tripped_acct]);
    assert!(matches!(
        select_and_approve(&mut tripped, &yes_no_relationship(), &opp, Utc::now()),
        Err(SelectionError::Capacity(r)) if r.contains("kill switch")
    ));
}

#[test]
fn routing_surfaces_the_accounts_own_risk_rejection() {
    let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
    let opp = detect(&store, dec!(10));
    let mut acct = test_account("tight", AccountMode::Paper, true, dec!(100));
    acct.risk_limits.max_order_size = Size::new(dec!(1)).unwrap();
    let id = acct.account.id;
    let mut reg = registry_with(vec![acct]);
    match select_and_approve(&mut reg, &yes_no_relationship(), &opp, Utc::now()) {
        Err(SelectionError::Risk {
            account_id, reason, ..
        }) => {
            assert_eq!(account_id, id);
            assert!(reason.contains("max_order_size"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(reg.get(&id).unwrap().risk_state.concurrent_trades(), 0);
}

// ---- ledger recording ------------------------------------------------------------

fn fill(token: &str, side: Side, price: Decimal, size: Decimal, fee: Decimal, leg: u8) -> LegFill {
    let p = Price::new(price).unwrap();
    let s = Size::new(size).unwrap();
    LegFill {
        token_id: TokenId::from(token),
        side,
        avg_price: p,
        size: s,
        total_cost: price * size,
        fee,
        levels: vec![(p, s)],
        level_fees: vec![fee],
        leg,
        filled_at: Utc::now(),
    }
}

#[test]
fn a_completed_trade_keeps_the_ledger_reconciled() {
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let mut balances = AccountBalances::funded(dec!(100));
    let account_id = AccountId::new_v4();
    let outcome = TradeOutcome::Complete {
        fills: vec![
            fill("yes", Side::Buy, dec!(0.45), dec!(10), dec!(0.1), 1),
            fill("no", Side::Buy, dec!(0.50), dec!(10), dec!(0.1), 2),
        ],
        realized_pnl: dec!(0.3),
    };
    record_outcome(
        &bus,
        account_id,
        &mut balances,
        "rel_1",
        Uuid::new_v4(),
        &outcome,
        dec!(10),
        Utc::now(),
    );

    assert_eq!(balances.cash_balance, dec!(90.3)); // 100 - 4.5 - 5.0 - 0.2
    assert_eq!(balances.position_value, dec!(10));
    assert_eq!(balances.position(&TokenId::from("yes")), dec!(10));
    assert_eq!(balances.realized_pnl_today_at(Utc::now()), dec!(0.3));
    assert_eq!(balances.fees_paid, dec!(0.2));
    // equity - capital == realized P&L: every displayed number reconciles.
    assert_eq!(balances.equity() - dec!(100), balances.realized_pnl_total);

    let events: Vec<Event> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(
        matches!(&events[0], Event::Fill { leg: 1, simulated: true, fee: Some(f), .. } if f == "0.1")
    );
    assert!(matches!(&events[1], Event::Fill { leg: 2, .. }));
    assert!(
        matches!(&events[2], Event::StateTransition { to, realized_pnl: Some(p), .. } if to == "Complete" && p == "0.3")
    );
    assert_eq!(events.len(), 3);
}

#[test]
fn an_unwound_trade_leaves_no_position_and_reconciles() {
    let bus = EventBus::default();
    let mut balances = AccountBalances::funded(dec!(100));
    let outcome = TradeOutcome::Unwound {
        fills: vec![
            fill("yes", Side::Buy, dec!(0.45), dec!(10), dec!(0.05), 1),
            fill("yes", Side::Sell, dec!(0.40), dec!(10), dec!(0.05), 1),
        ],
        realized_pnl: dec!(-0.6),
    };
    record_outcome(
        &bus,
        AccountId::new_v4(),
        &mut balances,
        "r",
        Uuid::new_v4(),
        &outcome,
        dec!(10),
        Utc::now(),
    );
    assert!(balances.positions.is_empty());
    assert_eq!(balances.position_value, Decimal::ZERO);
    assert_eq!(balances.cash_balance, dec!(99.4));
    assert_eq!(balances.equity() - dec!(100), balances.realized_pnl_total);
}

#[test]
fn a_failed_unwind_publishes_an_account_scoped_kill_switch_event() {
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let mut balances = AccountBalances::funded(dec!(100));
    let outcome = TradeOutcome::UnwindFailed {
        fills: vec![fill("yes", Side::Buy, dec!(0.45), dec!(10), dec!(0), 1)],
        realized_pnl: dec!(-4.5),
    };
    record_outcome(
        &bus,
        AccountId::new_v4(),
        &mut balances,
        "r",
        Uuid::new_v4(),
        &outcome,
        dec!(10),
        Utc::now(),
    );
    let events: Vec<Event> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::KillSwitchTriggered {
            account_id: Some(_),
            ..
        }
    )));
    // Residual position is held but booked at zero, so equity still reconciles.
    assert_eq!(balances.position(&TokenId::from("yes")), dec!(10));
    assert_eq!(balances.equity() - dec!(100), balances.realized_pnl_total);
}

// ---- the loop's batch processing ---------------------------------------------------

struct Harness {
    state: LoopState,
    handles: EmbeddedHandles,
    rx: tokio::sync::broadcast::Receiver<Event>,
    account_id: AccountId,
}

async fn harness(execute: bool, capital: Decimal) -> Harness {
    let loaded = LoadedRelationships::from_config(RelationshipConfig {
        version: "v-test".into(),
        relationships: vec![yes_no_relationship()],
    });
    let prepared = prepare_relationships(loaded, Size::new(dec!(10)).unwrap(), 0).unwrap();
    let acct = test_account("desk", AccountMode::Paper, true, capital);
    let account_id = acct.account.id;
    let registry = Arc::new(Mutex::new(registry_with(vec![acct])));
    let bus = EventBus::default();
    let rx = bus.subscribe();
    // Zero slippage buffer and no participation cap unless a test sets them,
    // so the expected numbers stay easy to verify by hand (the fixed 25bps
    // safety buffer still applies).
    let settings = StrategySettings {
        slippage_bps: 0,
        max_participation_pct: dec!(100),
        ..StrategySettings::default()
    };
    let handles = EmbeddedHandles::new(registry, bus, shared_strategy(settings));
    handles.execute_enabled.store(execute, Ordering::SeqCst);
    handles.feed_status.mark_connected();
    handles.feed_status.mark_message();
    {
        let mut store = handles.store.write().await;
        snapshot(
            &mut store,
            "yes",
            &[(dec!(0.45), dec!(10))],
            &[(dec!(0.40), dec!(100))],
        );
        snapshot(&mut store, "no", &[(dec!(0.50), dec!(10))], &[]);
    }
    Harness {
        state: LoopState {
            prepared,
            probe_size: Size::new(dec!(10)).unwrap(),
            paper: paper::PaperLiquidity::new(),
            suppressor: RepeatSuppressor::default(),
            level_removals: Some(Default::default()),
        },
        handles,
        rx,
        account_id,
    }
}

fn feed_event(token: &str) -> FeedEvent {
    FeedEvent {
        token_id: TokenId::from(token),
        received_at: FeedTimestamp::now(),
        kind: FeedEventKind::LevelUpdate,
    }
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<Event> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[tokio::test]
async fn detection_only_publishes_a_fully_explained_opportunity_without_trading() {
    let mut h = harness(false, dec!(100)).await;
    process_batch(
        &mut h.state,
        &h.handles,
        &[feed_event("yes"), feed_event("no")],
    )
    .await;
    let events = drain(&mut h.rx);
    // One evaluation for the relationship even though both legs updated.
    assert_eq!(h.handles.stats.evaluations.load(Ordering::Relaxed), 1);
    match &events[..] {
        [Event::OpportunityFound {
            account_id: None,
            detail: Some(d),
            net_edge,
            ..
        }] => {
            // 10 - 9.5 cost - 0 fees - 0.25% safety buffer on 9.5 notional
            assert_eq!(net_edge.parse::<Decimal>().unwrap(), dec!(0.47625));
            assert_eq!(d.gross_edge.parse::<Decimal>().unwrap(), dec!(0.5));
            assert_eq!(d.safety_buffer.parse::<Decimal>().unwrap(), dec!(0.02375));
            assert_eq!(d.total_cost.parse::<Decimal>().unwrap(), dec!(9.5));
            assert_eq!(d.legs.len(), 2);
            assert_eq!(d.legs[0].best_ask.as_deref(), Some("0.45"));
            assert_eq!(d.legs[0].market_slug.as_deref(), Some("test-market"));
        }
        other => panic!("unexpected events {other:?}"),
    }
    let reg = h.handles.registry.lock().unwrap();
    assert_eq!(
        reg.get(&h.account_id).unwrap().balances.cash_balance,
        dec!(100)
    );
}

#[tokio::test]
async fn an_executed_trade_consumes_the_liquidity_it_used() {
    let mut h = harness(true, dec!(100)).await;
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 1);
    {
        let reg = h.handles.registry.lock().unwrap();
        let ctx = reg.get(&h.account_id).unwrap();
        assert_eq!(ctx.balances.cash_balance, dec!(90.5));
        assert_eq!(ctx.balances.equity(), dec!(100.5));
        assert_eq!(ctx.risk_state.concurrent_trades(), 0);
    }
    drain(&mut h.rx);

    // The exchange book is unchanged (paper fills never reach it), but all
    // 10 shares on each side were already "taken" - no second trade, and no
    // phantom opportunity, however many more updates arrive.
    for _ in 0..3 {
        process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    }
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 1);
    assert!(drain(&mut h.rx).is_empty());
}

#[tokio::test]
async fn a_level_cancelled_and_reposted_between_batches_is_new_liquidity() {
    let mut h = harness(true, dec!(100)).await;
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 1);

    // The feed observed both asks being removed and re-posted at the same
    // price and size before the next batch - the book looks unchanged.
    {
        let sink = h.state.level_removals.clone().unwrap();
        let mut removals = sink.lock().unwrap();
        removals.push((
            TokenId::from("yes"),
            BookSide::Ask,
            Price::new(dec!(0.45)).unwrap(),
        ));
        removals.push((
            TokenId::from("no"),
            BookSide::Ask,
            Price::new(dec!(0.50)).unwrap(),
        ));
    }
    // Identical in value to the first opportunity, but new liquidity - it
    // must not be suppressed as a repeat.
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn insufficient_cash_is_a_capacity_rejection_not_a_trade() {
    let mut h = harness(true, dec!(5)).await;
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    let events = drain(&mut h.rx);
    assert!(events.iter().any(|e| matches!(e,
        Event::OpportunityRejected { stage: Some(s), .. } if s == "capacity")));
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn an_unhealthy_feed_turns_an_opportunity_into_a_data_rejection() {
    let mut h = harness(true, dec!(100)).await;
    h.handles.feed_status.mark_disconnected(Some("test".into()));
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    let events = drain(&mut h.rx);
    match &events[..] {
        [Event::OpportunityRejected {
            stage: Some(s),
            reason,
            ..
        }] => {
            assert_eq!(s, "data");
            assert!(reason.contains("disconnected"), "{reason}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn strategy_changes_apply_to_the_very_next_evaluation() {
    let mut h = harness(false, dec!(100)).await;
    h.handles.strategy.write().unwrap().min_net_edge = dec!(0.6); // edge is 0.5
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    assert!(drain(&mut h.rx).is_empty());

    h.handles.strategy.write().unwrap().min_net_edge = dec!(0.01);
    h.handles.strategy.write().unwrap().max_participation_pct = dec!(50); // probe takes 100% of depth
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    let events = drain(&mut h.rx);
    assert!(matches!(&events[..],
        [Event::OpportunityRejected { stage: Some(s), reason, .. }] if s == "strategy" && reason.contains("visible depth")));
}

#[tokio::test]
async fn identical_repeats_are_suppressed_but_changes_are_reported() {
    let mut h = harness(false, dec!(100)).await;
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    assert_eq!(drain(&mut h.rx).len(), 1);
    assert_eq!(
        h.handles
            .stats
            .opportunities_suppressed
            .load(Ordering::Relaxed),
        1
    );

    {
        let mut store = h.handles.store.write().await;
        snapshot(&mut store, "no", &[(dec!(0.49), dec!(10))], &[]);
    }
    process_batch(&mut h.state, &h.handles, &[feed_event("no")]).await;
    assert_eq!(drain(&mut h.rx).len(), 1);
}

#[tokio::test]
async fn a_kill_switch_tripped_during_detection_is_respected_and_never_lost() {
    let mut h = harness(true, dec!(100)).await;
    {
        let mut reg = h.handles.registry.lock().unwrap();
        reg.get_mut(&h.account_id).unwrap().kill_switch.trip_global(
            KillSwitchTrigger::ApiFailure {
                context: "operator".into(),
            },
            FeedTimestamp::now(),
        );
    }
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    let reg = h.handles.registry.lock().unwrap();
    let ctx = reg.get(&h.account_id).unwrap();
    assert!(ctx.kill_switch.is_globally_tripped());
    assert_eq!(ctx.balances.cash_balance, dec!(100));
    assert_eq!(h.handles.stats.trades_complete.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn persistence_records_are_emitted_for_opportunities_and_trades() {
    let mut h = harness(true, dec!(100)).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    h.handles.persist = Some(tx);
    process_batch(&mut h.state, &h.handles, &[feed_event("yes")]).await;
    let first = rx.try_recv().unwrap();
    let second = rx.try_recv().unwrap();
    let opp_id = match first {
        PersistRecord::Opportunity(o) => {
            assert!(o.acted_on);
            o.id
        }
        other => panic!("unexpected {other:?}"),
    };
    match second {
        PersistRecord::Trade(t) => {
            assert_eq!(t.opportunity_id, opp_id);
            assert_eq!(t.final_state, "COMPLETE");
            assert_eq!(t.account_id, h.account_id);
            assert_eq!(t.fills.len(), 2);
            assert_eq!(t.realized_pnl, Some(dec!(0.5)));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_bare_ws_root_url_gets_the_market_channel_appended() {
    assert_eq!(
        normalize_market_ws_url("wss://ws-subscriptions-clob.polymarket.com/ws"),
        "wss://ws-subscriptions-clob.polymarket.com/ws/market"
    );
    assert_eq!(
        normalize_market_ws_url("wss://ws-subscriptions-clob.polymarket.com/ws/market/"),
        "wss://ws-subscriptions-clob.polymarket.com/ws/market"
    );
    assert_eq!(
        normalize_market_ws_url("ws://127.0.0.1:9000"),
        "ws://127.0.0.1:9000"
    );
}
