//! The orchestrator loop `docs/complete-guide.md` Section 4 describes:
//! wires the live feed, arb detection, the risk gate, and the execution
//! state machine into one running process. Every order goes through
//! `spreadforge_execution::PaperGateway` - no real order is ever
//! submitted, no real credentials are needed, matching the "PAPER-mode
//! live scanning" milestone in that doc.
//!
//! Scope: only 2-leg relationships (`YES_NO_COMPLEMENT`, and any 2-leg
//! `VERIFIED_EQUIVALENT`/`VERIFIED_CONDITIONAL`) are executable here -
//! `spreadforge_execution`'s state machine is fundamentally a Leg1/Leg2
//! model. A `MULTI_OUTCOME_EXHAUSTIVE` relationship with 3+ legs is still
//! *detected* (arb evaluates every tradable relationship regardless of
//! leg count) but skipped at execution time - logged, never silently
//! dropped.
//!
//! Deliberately not wired here, on purpose (see `docs/complete-guide.md`
//! Section 4 for why): a live `EventBus` hookup to the dashboard (this is
//! a standalone process, not run inside `dashboard-bridge`, so nothing
//! would subscribe yet - `tracing` logs are the observability surface for
//! now) and reconciliation (nothing to reconcile against without a real
//! exchange connection). Both are natural follow-ups once this loop has
//! proven itself, not part of this pass.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use spreadforge_arb::{
    detect_relationship_opportunity, ArbParams, FeeSchedule, Opportunity, Relationship,
    RelationshipConfig, RelationshipIndex,
};
use spreadforge_book::BookStore;
use spreadforge_common::{Side, Size, TokenId};
use spreadforge_execution::{
    Event as ExecEvent, ExecutionMachine, OrderGateway, OrderOutcome, OrderRequest, OrderType,
    PaperGateway,
};
use spreadforge_feed::{FeedEngine, FeedEngineConfig};
use spreadforge_risk::{
    pre_trade_check, KillSwitch, KillSwitchTrigger, RiskLimits, RiskState, SignedRiskLimits,
    TradeRequest,
};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

pub struct OrchestratorConfig {
    pub relationships: RelationshipConfig,
    pub risk_limits: RiskLimits,
    pub arb_params: ArbParams,
    pub probe_size: Size,
    pub ws_url: String,
    pub rest_url: String,
    /// `false` for `Mode::Monitor` (detect and log only, never submit an
    /// order); `true` for `Mode::Paper`/`Mode::Shadow`.
    pub execute_trades: bool,
}

pub fn load_relationship_config(path: &Path) -> Result<RelationshipConfig> {
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read relationships file {}", path.display()))?;
    serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse relationships file {}", path.display()))
}

/// `path` points at the same `SignedRiskLimits` JSON shape
/// `SPREADFORGE_RISK_LIMITS_FILE`/`rust/risk/examples/sign.rs` produce
/// (see `docs/configuration-guide.md` Section 4) - only the `.limits`
/// field is used here, since PAPER/MONITOR mode never checks the
/// signature (that's LIVE-mode-only, in `live_gate::gate_startup`, and
/// happens separately from this function).
pub fn load_risk_limits(path: Option<&Path>) -> Result<RiskLimits> {
    match path {
        Some(p) => {
            let contents = std::fs::read_to_string(p)
                .with_context(|| format!("failed to read risk-limits file {}", p.display()))?;
            let signed: SignedRiskLimits = serde_json::from_str(&contents)
                .with_context(|| format!("failed to parse risk-limits file {}", p.display()))?;
            Ok(signed.limits)
        }
        None => Ok(default_risk_limits()),
    }
}

/// Conservative built-in ceilings, used only when no
/// `--risk-limits-file` is supplied - mirrors
/// `dashboard-bridge`'s `default_ceilings()` so a locally-run orchestrator
/// and the dashboard bridge agree on "cautious defaults" rather than each
/// inventing their own.
pub fn default_risk_limits() -> RiskLimits {
    RiskLimits {
        max_order_size: Size::new(Decimal::from(1000)).unwrap(),
        max_per_market_exposure: Decimal::from(5000),
        max_per_event_exposure: Decimal::from(15000),
        max_unhedged_notional: Decimal::from(10000),
        max_unhedged_seconds: 30,
        max_concurrent_arb_trades: 5,
        max_open_orders: 20,
        daily_loss_limit: Decimal::from(2000),
    }
}

/// `fee_rate_bps` is a flat placeholder (no per-market override table
/// wired in) - the fee schedule remains provisional pending real
/// verified Polymarket fee data, per `docs/polymarket-api-notes.md`.
pub fn default_arb_params(min_net_edge: Decimal, fee_rate_bps: u32) -> ArbParams {
    ArbParams {
        fee_schedule: FeeSchedule::flat(fee_rate_bps),
        slippage_bps: 50,
        safety_buffer_bps: 25,
        min_net_edge,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TradeOutcome {
    /// Both legs filled, fully hedged - the spread is locked in.
    Complete { realized_pnl: Decimal },
    /// Never reached Leg1 - zero exposure at any point.
    RejectedPreTrade { reason: String },
    /// Exposure existed briefly but was successfully closed back out.
    Unwound { realized_pnl: Decimal },
    /// Exposure could not be closed out - the kill switch has been
    /// tripped as part of this outcome; a human must investigate and
    /// reset it before any new trade will be approved.
    UnwindFailed,
}

fn bps_filled(filled: Size, target: Size) -> u32 {
    if target.raw().is_zero() {
        return 0;
    }
    ((filled.raw() / target.raw()) * Decimal::from(10_000))
        .to_u32()
        .unwrap_or(0)
}

/// Drives one detected opportunity through the full
/// risk-check -> execution-state-machine -> paper-fill lifecycle - the
/// same sequence `execution/tests/integration.rs` already proved composes
/// correctly, now actually wired into a runnable loop. Pure enough to
/// unit test without any network: give it an already-populated
/// `BookStore`. Only ever mutates the `risk_state`/`kill_switch` it's
/// given - the same per-caller isolation guarantee used everywhere else
/// in this project.
///
/// Precondition: `relationship.legs.len() == 2` (callers filter for this
/// - see the module doc comment on scope).
pub async fn execute_opportunity(
    relationship: &Relationship,
    opp: &Opportunity,
    store: &BookStore,
    limits: &RiskLimits,
    params: &ArbParams,
    risk_state: &mut RiskState,
    kill_switch: &mut KillSwitch,
) -> TradeOutcome {
    debug_assert_eq!(
        relationship.legs.len(),
        2,
        "execute_opportunity only supports 2-leg relationships"
    );
    let leg1 = &relationship.legs[0];
    let leg2 = &relationship.legs[1];

    let request = TradeRequest {
        market_condition_id: leg1.market_condition_id.clone(),
        event_id: relationship.id.clone(),
        order_size: opp.probe_size,
        notional: opp.total_leg_cost,
        tokens_involved: vec![leg1.token_id.clone(), leg2.token_id.clone()],
    };

    let mut machine = ExecutionMachine::new(relationship.id.clone());
    machine.apply(ExecEvent::BeginValidation).unwrap();
    machine.apply(ExecEvent::ValidationPassed).unwrap();

    let now = Utc::now();
    if let Err(rejection) = pre_trade_check(limits, risk_state, kill_switch, now, &request) {
        machine
            .apply(ExecEvent::RiskRejected {
                reason: rejection.to_string(),
            })
            .unwrap();
        tracing::info!(
            relationship_id = %relationship.id,
            reason = %rejection,
            "opportunity rejected by risk gate"
        );
        return TradeOutcome::RejectedPreTrade {
            reason: rejection.to_string(),
        };
    }
    machine.apply(ExecEvent::RiskApproved).unwrap();

    let trade_id = machine.id;
    risk_state.open_trade(
        trade_id,
        leg1.market_condition_id.clone(),
        relationship.id.clone(),
        opp.total_leg_cost,
        spreadforge_common::FeedTimestamp::now(),
        2,
    );

    let gateway = PaperGateway::new(store);

    let leg1_fill = gateway
        .submit_order(OrderRequest {
            token_id: leg1.token_id.clone(),
            side: Side::Buy,
            size: opp.probe_size,
            order_type: OrderType::Fok,
        })
        .await;

    let leg1_cost = match leg1_fill {
        OrderOutcome::Filled { total_cost, .. } => {
            machine.apply(ExecEvent::Leg1Filled).unwrap();
            total_cost
        }
        OrderOutcome::Rejected { reason } => {
            machine
                .apply(ExecEvent::Leg1Rejected {
                    reason: reason.clone(),
                })
                .unwrap();
            risk_state.close_trade(trade_id, Decimal::ZERO, now, 2);
            tracing::info!(relationship_id = %relationship.id, reason, "leg1 rejected, zero exposure");
            return TradeOutcome::RejectedPreTrade { reason };
        }
        OrderOutcome::TimedOut => {
            // Not reachable via the FOK order type used here (PaperGateway
            // only times out a GTC order) - handled for exhaustiveness.
            machine.apply(ExecEvent::Leg1TimedOut).unwrap();
            risk_state.close_trade(trade_id, Decimal::ZERO, now, 2);
            return TradeOutcome::RejectedPreTrade {
                reason: "leg1 timed out".into(),
            };
        }
        OrderOutcome::PartiallyFilled {
            total_cost,
            filled_size,
            ..
        } => {
            // Not reachable via FOK either (only FAK partially fills) -
            // handled for exhaustiveness, not because this path is live.
            machine
                .apply(ExecEvent::Leg1PartiallyFilled {
                    filled_bps_of_target: bps_filled(filled_size, opp.probe_size),
                })
                .unwrap();
            return unwind(
                &mut machine,
                &gateway,
                &leg1.token_id,
                filled_size,
                total_cost,
                risk_state,
                kill_switch,
                trade_id,
                now,
            )
            .await;
        }
    };

    // Pre-submit re-check: has the edge disappeared between leg1 filling
    // and now (the book moved)? `detect_relationship_opportunity` already
    // returns `None` when the relationship no longer clears
    // `params.min_net_edge`, so this re-evaluates fresh rather than
    // trusting the original probe.
    let still_profitable =
        detect_relationship_opportunity(relationship, store, params, opp.probe_size).is_some();
    if !still_profitable {
        machine.apply(ExecEvent::LiquidityDisappeared).unwrap();
        return unwind(
            &mut machine,
            &gateway,
            &leg1.token_id,
            opp.probe_size,
            leg1_cost,
            risk_state,
            kill_switch,
            trade_id,
            now,
        )
        .await;
    }

    let leg2_fill = gateway
        .submit_order(OrderRequest {
            token_id: leg2.token_id.clone(),
            side: Side::Buy,
            size: opp.probe_size,
            order_type: OrderType::Fok,
        })
        .await;

    match leg2_fill {
        OrderOutcome::Filled {
            total_cost: leg2_cost,
            ..
        } => {
            machine.apply(ExecEvent::Leg2Filled).unwrap();
            machine.apply(ExecEvent::FinalizeRecorded).unwrap();
            let realized_pnl = opp.settlement_value_total - leg1_cost - leg2_cost - opp.fees;
            risk_state.close_trade(trade_id, realized_pnl, now, 2);
            tracing::info!(
                relationship_id = %relationship.id,
                trade_id = %trade_id,
                realized_pnl = %realized_pnl,
                "trade complete"
            );
            TradeOutcome::Complete { realized_pnl }
        }
        OrderOutcome::Rejected { reason } => {
            machine.apply(ExecEvent::Leg2Rejected { reason }).unwrap();
            unwind(
                &mut machine,
                &gateway,
                &leg1.token_id,
                opp.probe_size,
                leg1_cost,
                risk_state,
                kill_switch,
                trade_id,
                now,
            )
            .await
        }
        OrderOutcome::TimedOut => {
            machine.apply(ExecEvent::Leg2TimedOut).unwrap();
            unwind(
                &mut machine,
                &gateway,
                &leg1.token_id,
                opp.probe_size,
                leg1_cost,
                risk_state,
                kill_switch,
                trade_id,
                now,
            )
            .await
        }
        OrderOutcome::PartiallyFilled { filled_size, .. } => {
            machine
                .apply(ExecEvent::Leg2PartiallyFilled {
                    filled_bps_of_target: bps_filled(filled_size, opp.probe_size),
                })
                .unwrap();
            unwind(
                &mut machine,
                &gateway,
                &leg1.token_id,
                opp.probe_size,
                leg1_cost,
                risk_state,
                kill_switch,
                trade_id,
                now,
            )
            .await
        }
    }
}

/// Every recovery path funnels through here: `ForceUnwind` is legal from
/// every non-terminal intermediate state this module can reach
/// (`Leg1PartialUnwind`, `Leg2LiquidityGone`, `Leg2TimedOut`,
/// `Leg2PartialHedge`), always landing at `UnwindInProgress` - matching
/// `execution/src/state.rs`'s documented invariant. Attempts to actually
/// sell the exposed `unwind_token` position back into the book; if that
/// also fails, this is `UnwindFailed` (residual exposure) and trips the
/// kill switch, exactly as `docs/complete-guide.md` Section 2.7 requires -
/// never a silent terminal state.
#[allow(clippy::too_many_arguments)]
async fn unwind(
    machine: &mut ExecutionMachine,
    gateway: &PaperGateway<'_>,
    unwind_token: &TokenId,
    unwind_size: Size,
    entry_cost: Decimal,
    risk_state: &mut RiskState,
    kill_switch: &mut KillSwitch,
    trade_id: Uuid,
    now: DateTime<Utc>,
) -> TradeOutcome {
    machine
        .apply(ExecEvent::ForceUnwind {
            reason: "unwinding exposed position".into(),
        })
        .unwrap();

    let sell = gateway
        .submit_order(OrderRequest {
            token_id: unwind_token.clone(),
            side: Side::Sell,
            size: unwind_size,
            order_type: OrderType::Fok,
        })
        .await;

    match sell {
        OrderOutcome::Filled {
            total_cost: proceeds,
            ..
        } => {
            machine.apply(ExecEvent::UnwindComplete).unwrap();
            let realized_pnl = proceeds - entry_cost;
            risk_state.close_trade(trade_id, realized_pnl, now, 2);
            tracing::warn!(
                trade_id = %trade_id,
                realized_pnl = %realized_pnl,
                "trade unwound"
            );
            TradeOutcome::Unwound { realized_pnl }
        }
        _ => {
            machine
                .apply(ExecEvent::UnwindFailed {
                    reason: "could not sell back the exposed position".into(),
                })
                .unwrap();
            kill_switch.trip_global(
                KillSwitchTrigger::ApiFailure {
                    context: format!(
                        "unwind failed for trade {trade_id}: residual exposure, manual intervention required"
                    ),
                },
                spreadforge_common::FeedTimestamp::now(),
            );
            risk_state.close_trade(trade_id, -entry_cost, now, 2);
            tracing::error!(
                trade_id = %trade_id,
                "UNWIND FAILED - residual exposure, global kill switch tripped"
            );
            TradeOutcome::UnwindFailed
        }
    }
}

/// The main loop: loads the relationship index, starts the live feed,
/// and reacts to every book update by recomputing just the relationships
/// touching the token that changed (see `spreadforge_arb::RelationshipIndex`),
/// running each opportunity found through the risk gate and (if
/// `config.execute_trades`) the execution state machine. Runs until
/// Ctrl-C.
pub async fn run(config: OrchestratorConfig) -> Result<()> {
    let index = RelationshipIndex::from_config(config.relationships);
    let executable = index.all().filter(|r| r.legs.len() == 2).count();
    let skipped = index.len() - executable;
    if skipped > 0 {
        tracing::warn!(
            skipped,
            "relationships with more than 2 legs are detected but not \
             executable by this orchestrator yet (see docs/complete-guide.md Section 4)"
        );
    }

    let mut token_ids: Vec<TokenId> = index
        .all()
        .flat_map(|r| r.legs.iter().map(|l| l.token_id.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    token_ids.sort();
    if token_ids.is_empty() {
        anyhow::bail!("no tokens to watch - relationships file had no TRADABLE relationships");
    }
    tracing::info!(
        tradable = index.len(),
        executable,
        tokens = token_ids.len(),
        execute_trades = config.execute_trades,
        "orchestrator starting"
    );

    let store = Arc::new(RwLock::new(BookStore::new()));
    let feed_cfg = FeedEngineConfig {
        ws_url: config.ws_url.clone(),
        rest_url: config.rest_url.clone(),
        backoff: Default::default(),
    };
    let engine = FeedEngine::new(feed_cfg, store.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
    let feed_tokens = token_ids.clone();
    tokio::spawn(async move {
        engine.run(feed_tokens, tx).await;
    });

    let mut risk_state = RiskState::new(Utc::now());
    let mut kill_switch = KillSwitch::new();

    let mut trades_complete: u32 = 0;
    let mut trades_unwound: u32 = 0;
    let mut trades_unwind_failed: u32 = 0;
    let mut total_realized_pnl = Decimal::ZERO;
    let mut feed_events_processed: u64 = 0;
    let mut opportunities_found: u64 = 0;

    // A periodic "still alive" line - the only signal a quiet-market run
    // (zero opportunities found, which is normal and expected for a
    // genuinely efficient market most of the time) would otherwise give
    // that the loop is still connected and processing real updates, not
    // silently stuck.
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(60));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!(
                    trades_complete,
                    trades_unwound,
                    trades_unwind_failed,
                    total_realized_pnl = %total_realized_pnl,
                    "shutting down"
                );
                return Ok(());
            }
            _ = heartbeat.tick() => {
                tracing::info!(
                    feed_events_processed,
                    opportunities_found,
                    trades_complete,
                    trades_unwound,
                    trades_unwind_failed,
                    total_realized_pnl = %total_realized_pnl,
                    "heartbeat"
                );
            }
            maybe_event = rx.recv() => {
                let Some(feed_event) = maybe_event else {
                    anyhow::bail!("feed engine channel closed unexpectedly");
                };
                feed_events_processed += 1;

                let opportunities: Vec<(&Relationship, Opportunity)> = {
                    let store_guard = store.read().await;
                    index
                        .relationships_for_token(&feed_event.token_id)
                        .filter(|r| r.legs.len() == 2)
                        .filter_map(|r| {
                            detect_relationship_opportunity(r, &store_guard, &config.arb_params, config.probe_size)
                                .map(|opp| (r, opp))
                        })
                        .collect()
                };

                for (relationship, opp) in opportunities {
                    opportunities_found += 1;
                    tracing::info!(
                        relationship_id = %relationship.id,
                        net_edge = %opp.net_edge,
                        probe_size = %opp.probe_size,
                        "opportunity found"
                    );

                    if !config.execute_trades {
                        continue;
                    }

                    let outcome = {
                        let store_guard = store.read().await;
                        execute_opportunity(
                            relationship,
                            &opp,
                            &store_guard,
                            &config.risk_limits,
                            &config.arb_params,
                            &mut risk_state,
                            &mut kill_switch,
                        )
                        .await
                    };

                    match outcome {
                        TradeOutcome::Complete { realized_pnl } => {
                            trades_complete += 1;
                            total_realized_pnl += realized_pnl;
                        }
                        TradeOutcome::Unwound { realized_pnl } => {
                            trades_unwound += 1;
                            total_realized_pnl += realized_pnl;
                        }
                        TradeOutcome::UnwindFailed => {
                            trades_unwind_failed += 1;
                            tracing::error!(
                                "kill switch tripped after a failed unwind - no new trades \
                                 will be approved until an explicit reset"
                            );
                        }
                        TradeOutcome::RejectedPreTrade { .. } => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use spreadforge_arb::{Relationship as Rel, RelationshipStatus, RelationshipType};
    use spreadforge_common::{FeedTimestamp, Price};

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
        use spreadforge_arb::relationship::Leg;
        Rel {
            id: "rel_test".into(),
            kind: RelationshipType::YesNoComplement,
            status: RelationshipStatus::Tradable,
            legs: vec![
                Leg {
                    token_id: TokenId::from("yes"),
                    outcome: "YES".into(),
                    market_condition_id: "0xabc".into(),
                    market_slug: None,
                },
                Leg {
                    token_id: TokenId::from("no"),
                    outcome: "NO".into(),
                    market_condition_id: "0xabc".into(),
                    market_slug: None,
                },
            ],
            settlement_value: "1.0".into(),
        }
    }

    fn store_with_asks(yes: (Decimal, Decimal), no: (Decimal, Decimal)) -> BookStore {
        let mut store = BookStore::new();
        store.apply_snapshot(
            TokenId::from("yes"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(Price::new(yes.0).unwrap(), Size::new(yes.1).unwrap())],
            None,
            FeedTimestamp::now(),
        );
        store.apply_snapshot(
            TokenId::from("no"),
            Price::new(dec!(0.01)).unwrap(),
            Size::new(dec!(1)).unwrap(),
            false,
            vec![],
            vec![(Price::new(no.0).unwrap(), Size::new(no.1).unwrap())],
            None,
            FeedTimestamp::now(),
        );
        store
    }

    /// Also gives the token a resting bid, so an unwind (a Sell) has
    /// somewhere to fill against - `store_with_asks` alone only sets up
    /// the ask side an entry Buy needs.
    fn add_bid(store: &mut BookStore, token: &str, price: Decimal, size: Decimal) {
        let outcome = store.apply_level_update(
            &TokenId::from(token),
            spreadforge_book::BookSide::Bid,
            Price::new(price).unwrap(),
            Size::new(size).unwrap(),
            None,
            FeedTimestamp::now(),
        );
        assert_eq!(outcome, spreadforge_book::ApplyOutcome::Applied);
    }

    #[tokio::test]
    async fn full_fill_reaches_complete_with_the_locked_in_edge_as_pnl() {
        let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
        let relationship = yes_no_relationship();
        let opp = detect_relationship_opportunity(
            &relationship,
            &store,
            &params(),
            Size::new(dec!(10)).unwrap(),
        )
        .unwrap();

        let mut risk_state = RiskState::new(Utc::now());
        let mut kill_switch = KillSwitch::new();
        let outcome = execute_opportunity(
            &relationship,
            &opp,
            &store,
            &generous_limits(),
            &params(),
            &mut risk_state,
            &mut kill_switch,
        )
        .await;

        match outcome {
            TradeOutcome::Complete { realized_pnl } => assert_eq!(realized_pnl, dec!(0.5)),
            other => panic!("expected Complete, got {other:?}"),
        }
        assert_eq!(risk_state.concurrent_trades(), 0);
        assert_eq!(risk_state.market_exposure(&"0xabc".into()), Decimal::ZERO);
    }

    #[tokio::test]
    async fn risk_rejection_never_touches_the_gateway() {
        let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
        let relationship = yes_no_relationship();
        let opp = detect_relationship_opportunity(
            &relationship,
            &store,
            &params(),
            Size::new(dec!(10)).unwrap(),
        )
        .unwrap();

        let mut tight_limits = generous_limits();
        tight_limits.max_order_size = Size::new(dec!(1)).unwrap(); // opp wants 10

        let mut risk_state = RiskState::new(Utc::now());
        let mut kill_switch = KillSwitch::new();
        let outcome = execute_opportunity(
            &relationship,
            &opp,
            &store,
            &tight_limits,
            &params(),
            &mut risk_state,
            &mut kill_switch,
        )
        .await;

        assert!(matches!(outcome, TradeOutcome::RejectedPreTrade { .. }));
        assert_eq!(risk_state.concurrent_trades(), 0);
    }

    #[tokio::test]
    async fn leg2_liquidity_gone_unwinds_leg1_successfully() {
        // Leg1 has depth; leg2's ask depth is too thin for the probe size,
        // so leg2 FOK-rejects and leg1 must be sold back. A bid is added
        // for "yes" so that sell-back has somewhere to fill.
        let mut store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(2)));
        add_bid(&mut store, "yes", dec!(0.40), dec!(100));
        let relationship = yes_no_relationship();

        // Detect against a version of the book where leg2 *does* have
        // enough depth, so we get an Opportunity to act on - then the
        // thin leg2 book above is what execute_opportunity actually
        // trades against, reproducing "the book moved between detection
        // and leg2 submission."
        let detect_store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
        let opp = detect_relationship_opportunity(
            &relationship,
            &detect_store,
            &params(),
            Size::new(dec!(10)).unwrap(),
        )
        .unwrap();

        let mut risk_state = RiskState::new(Utc::now());
        let mut kill_switch = KillSwitch::new();
        let outcome = execute_opportunity(
            &relationship,
            &opp,
            &store,
            &generous_limits(),
            &params(),
            &mut risk_state,
            &mut kill_switch,
        )
        .await;

        match outcome {
            TradeOutcome::Unwound { .. } => {}
            other => panic!("expected Unwound, got {other:?}"),
        }
        assert_eq!(risk_state.concurrent_trades(), 0);
        assert_eq!(risk_state.market_exposure(&"0xabc".into()), Decimal::ZERO);
        assert!(!kill_switch.is_globally_tripped());
    }

    #[tokio::test]
    async fn a_failed_unwind_trips_the_kill_switch() {
        // Leg2 has no depth at all (FOK-rejects), and "yes" has no bid
        // side either - the unwind sell has nothing to fill against.
        let store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(0.001)));
        let relationship = yes_no_relationship();

        let detect_store = store_with_asks((dec!(0.45), dec!(100)), (dec!(0.50), dec!(100)));
        let opp = detect_relationship_opportunity(
            &relationship,
            &detect_store,
            &params(),
            Size::new(dec!(10)).unwrap(),
        )
        .unwrap();

        let mut risk_state = RiskState::new(Utc::now());
        let mut kill_switch = KillSwitch::new();
        let outcome = execute_opportunity(
            &relationship,
            &opp,
            &store,
            &generous_limits(),
            &params(),
            &mut risk_state,
            &mut kill_switch,
        )
        .await;

        assert_eq!(outcome, TradeOutcome::UnwindFailed);
        assert!(kill_switch.is_globally_tripped());
    }

    /// `RiskLimits` doesn't derive `PartialEq` (it's a `risk`-crate
    /// decision-logic file this project's constraints say never to
    /// modify), so tests compare field-by-field instead.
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
        let limits = load_risk_limits(None).unwrap();
        assert_limits_eq(&limits, &default_risk_limits());
    }

    #[test]
    fn load_risk_limits_reads_the_limits_field_of_a_signed_file() {
        use spreadforge_risk::sign_risk_limits;
        let dir = std::env::temp_dir();
        let path = dir.join(format!("hotpath-test-risk-limits-{}.json", Uuid::new_v4()));
        let signed = sign_risk_limits(
            generous_limits(),
            "test",
            "2026-01-01T00:00:00Z",
            b"test-key",
        )
        .unwrap();
        std::fs::write(&path, serde_json::to_string(&signed).unwrap()).unwrap();

        let loaded = load_risk_limits(Some(&path)).unwrap();
        assert_limits_eq(&loaded, &generous_limits());

        std::fs::remove_file(&path).ok();
    }
}
