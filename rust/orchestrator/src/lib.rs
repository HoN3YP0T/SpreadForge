//! The orchestrator loop `docs/complete-guide.md` Section 4 describes:
//! wires the live feed, arb detection, the risk gate, and the execution
//! state machine into one running process. Every order goes through
//! `spreadforge_execution::PaperGateway` - no real order is ever
//! submitted, no real credentials are needed, matching the "PAPER-mode
//! live scanning" milestone in that doc.
//!
//! Two entry points share the same core (`execute_opportunity`):
//! - `run()` - the standalone loop `bin/hotpath` drives: its own local
//!   `RiskState`/`KillSwitch`, no dashboard, no bus events. Live-verified
//!   against real Polymarket traffic (see `docs/complete-guide.md`
//!   Section 4.1).
//! - `run_embedded()` - the loop `dashboard-bridge` drives: trades happen
//!   against a real dashboard account's own `AccountContext` (its risk
//!   limits, its risk state, its kill switch, its balances), and every
//!   opportunity/fill/rejection is published onto the shared `EventBus`
//!   so the dashboard UI sees it live. See `record_outcome` and
//!   `docs/dashboard-extension-plan.md`'s "Known gaps" section for what
//!   this does and doesn't cover.
//!
//! Scope: only 2-leg relationships (`YES_NO_COMPLEMENT`, and any 2-leg
//! `VERIFIED_EQUIVALENT`/`VERIFIED_CONDITIONAL`) are executable here -
//! `spreadforge_execution`'s state machine is fundamentally a Leg1/Leg2
//! model. A `MULTI_OUTCOME_EXHAUSTIVE` relationship with 3+ legs is still
//! *detected* (arb evaluates every tradable relationship regardless of
//! leg count) but skipped at execution time - logged, never silently
//! dropped.
//!
//! Deliberately not wired here, on purpose: reconciliation (nothing to
//! reconcile against without a real exchange connection - a natural
//! follow-up once this loop has proven itself further). And within
//! `run_embedded`, `Cancel`/`EmergencyHedge`/`EmergencyUnwind` still can't
//! target a specific in-flight trade: every trade here is a synchronous
//! FOK sequence that resolves (filled, rejected, or unwound) within a
//! single opportunity-processing pass, so there is never a resting order
//! or an open position waiting across loop iterations for a dashboard
//! operator to act on by trade id. That's a real architectural property
//! of this synchronous execution model, not an oversight.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use spreadforge_accounts::{AccountBalances, AccountContext, AccountMode, AccountRegistry};
use spreadforge_arb::{
    detect_relationship_opportunity, ArbParams, FeeSchedule, Opportunity, Relationship,
    RelationshipConfig, RelationshipIndex,
};
use spreadforge_book::BookStore;
use spreadforge_common::{Side, Size, TokenId};
use spreadforge_events::{AccountId, Event, EventBus};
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;
use uuid::Uuid;

// Re-exported so a caller building a `ws_url`/`rest_url` default (`bin/hotpath`,
// `dashboard-bridge`) doesn't need its own direct `spreadforge-feed` dependency
// just for these two constants.
pub use spreadforge_feed::rest::DEFAULT_CLOB_REST_URL;
pub use spreadforge_feed::ws::DEFAULT_CLOB_WS_URL;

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

/// `dashboard-bridge`'s equivalent of `OrchestratorConfig` - no
/// `risk_limits`/`execute_trades` fields, since `run_embedded` sources
/// risk limits from whichever account it's trading (see
/// `checkout_trading_account`) and is always gated by the caller-supplied
/// `execute_enabled` flag instead of a fixed startup choice.
pub struct EmbeddedConfig {
    pub relationships: RelationshipConfig,
    pub arb_params: ArbParams,
    pub probe_size: Size,
    pub ws_url: String,
    pub rest_url: String,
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

/// One completed order fill, recorded at the moment `execute_opportunity`
/// observes it - carries everything `run_embedded`'s `record_outcome`
/// needs to publish an `Event::Fill` and apply it to an `AccountBalances`,
/// without `execute_opportunity` itself knowing anything about the bus or
/// an account (see the module doc comment on why that separation exists).
#[derive(Debug, Clone, PartialEq)]
pub struct LegFill {
    pub token_id: TokenId,
    pub side: Side,
    pub avg_price: spreadforge_common::Price,
    pub size: Size,
    pub total_cost: Decimal,
    pub leg: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TradeOutcome {
    /// Both legs filled, fully hedged - the spread is locked in.
    Complete {
        fills: Vec<LegFill>,
        realized_pnl: Decimal,
    },
    /// Never reached Leg1 - zero exposure at any point.
    RejectedPreTrade { reason: String },
    /// Exposure existed briefly but was successfully closed back out.
    Unwound {
        fills: Vec<LegFill>,
        realized_pnl: Decimal,
    },
    /// Exposure could not be closed out - the kill switch has been
    /// tripped as part of this outcome; a human must investigate and
    /// reset it before any new trade will be approved.
    UnwindFailed { fills: Vec<LegFill> },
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
/// given, and never touches an `EventBus` or an `AccountBalances` -
/// `run_embedded`'s `record_outcome` is the only place those effects
/// happen, from the `LegFill`s and `TradeOutcome` returned here. That
/// separation is what keeps this function exactly as unit-testable as it
/// was before `run_embedded` existed.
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
) -> (Uuid, TradeOutcome) {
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
    let trade_id = machine.id;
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
        return (
            trade_id,
            TradeOutcome::RejectedPreTrade {
                reason: rejection.to_string(),
            },
        );
    }
    machine.apply(ExecEvent::RiskApproved).unwrap();

    risk_state.open_trade(
        trade_id,
        leg1.market_condition_id.clone(),
        relationship.id.clone(),
        opp.total_leg_cost,
        spreadforge_common::FeedTimestamp::now(),
        2,
    );

    let gateway = PaperGateway::new(store);
    let mut fills: Vec<LegFill> = Vec::new();

    let leg1_fill = gateway
        .submit_order(OrderRequest {
            token_id: leg1.token_id.clone(),
            side: Side::Buy,
            size: opp.probe_size,
            order_type: OrderType::Fok,
        })
        .await;

    let leg1_cost = match leg1_fill {
        OrderOutcome::Filled {
            avg_price,
            filled_size,
            total_cost,
        } => {
            machine.apply(ExecEvent::Leg1Filled).unwrap();
            fills.push(LegFill {
                token_id: leg1.token_id.clone(),
                side: Side::Buy,
                avg_price,
                size: filled_size,
                total_cost,
                leg: 1,
            });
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
            return (trade_id, TradeOutcome::RejectedPreTrade { reason });
        }
        OrderOutcome::TimedOut => {
            // Not reachable via the FOK order type used here (PaperGateway
            // only times out a GTC order) - handled for exhaustiveness.
            machine.apply(ExecEvent::Leg1TimedOut).unwrap();
            risk_state.close_trade(trade_id, Decimal::ZERO, now, 2);
            return (
                trade_id,
                TradeOutcome::RejectedPreTrade {
                    reason: "leg1 timed out".into(),
                },
            );
        }
        OrderOutcome::PartiallyFilled {
            avg_price,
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
            fills.push(LegFill {
                token_id: leg1.token_id.clone(),
                side: Side::Buy,
                avg_price,
                size: filled_size,
                total_cost,
                leg: 1,
            });
            let outcome = unwind(
                &mut machine,
                &gateway,
                &leg1.token_id,
                filled_size,
                total_cost,
                risk_state,
                kill_switch,
                trade_id,
                now,
                &mut fills,
            )
            .await;
            return (trade_id, outcome);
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
        let outcome = unwind(
            &mut machine,
            &gateway,
            &leg1.token_id,
            opp.probe_size,
            leg1_cost,
            risk_state,
            kill_switch,
            trade_id,
            now,
            &mut fills,
        )
        .await;
        return (trade_id, outcome);
    }

    let leg2_fill = gateway
        .submit_order(OrderRequest {
            token_id: leg2.token_id.clone(),
            side: Side::Buy,
            size: opp.probe_size,
            order_type: OrderType::Fok,
        })
        .await;

    let outcome = match leg2_fill {
        OrderOutcome::Filled {
            avg_price,
            filled_size,
            total_cost: leg2_cost,
        } => {
            machine.apply(ExecEvent::Leg2Filled).unwrap();
            machine.apply(ExecEvent::FinalizeRecorded).unwrap();
            fills.push(LegFill {
                token_id: leg2.token_id.clone(),
                side: Side::Buy,
                avg_price,
                size: filled_size,
                total_cost: leg2_cost,
                leg: 2,
            });
            let realized_pnl = opp.settlement_value_total - leg1_cost - leg2_cost - opp.fees;
            risk_state.close_trade(trade_id, realized_pnl, now, 2);
            tracing::info!(
                relationship_id = %relationship.id,
                trade_id = %trade_id,
                realized_pnl = %realized_pnl,
                "trade complete"
            );
            TradeOutcome::Complete {
                fills,
                realized_pnl,
            }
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
                &mut fills,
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
                &mut fills,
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
                &mut fills,
            )
            .await
        }
    };
    (trade_id, outcome)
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
    fills: &mut Vec<LegFill>,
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
            avg_price,
            filled_size,
            total_cost: proceeds,
        } => {
            machine.apply(ExecEvent::UnwindComplete).unwrap();
            fills.push(LegFill {
                token_id: unwind_token.clone(),
                side: Side::Sell,
                avg_price,
                size: filled_size,
                total_cost: proceeds,
                leg: 1,
            });
            let realized_pnl = proceeds - entry_cost;
            risk_state.close_trade(trade_id, realized_pnl, now, 2);
            tracing::warn!(
                trade_id = %trade_id,
                realized_pnl = %realized_pnl,
                "trade unwound"
            );
            TradeOutcome::Unwound {
                fills: std::mem::take(fills),
                realized_pnl,
            }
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
            TradeOutcome::UnwindFailed {
                fills: std::mem::take(fills),
            }
        }
    }
}

/// The main loop: loads the relationship index, starts the live feed,
/// and reacts to every book update by recomputing just the relationships
/// touching the token that changed (see `spreadforge_arb::RelationshipIndex`),
/// running each opportunity found through the risk gate and (if
/// `config.execute_trades`) the execution state machine. Runs until
/// Ctrl-C. The standalone entry point `bin/hotpath` drives - no bus, no
/// dashboard account, exactly as before `run_embedded` existed.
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

                    let (_trade_id, outcome) = {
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
                        TradeOutcome::Complete { realized_pnl, .. } => {
                            trades_complete += 1;
                            total_realized_pnl += realized_pnl;
                        }
                        TradeOutcome::Unwound { realized_pnl, .. } => {
                            trades_unwound += 1;
                            total_realized_pnl += realized_pnl;
                        }
                        TradeOutcome::UnwindFailed { .. } => {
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

/// Live counters `dashboard-bridge` exposes on `GET /state` (see
/// `snapshot.rs`) so an operator can see the embedded loop is actually
/// running without needing to tail `tracing` logs. `total_realized_pnl`
/// is behind a `Mutex` rather than an atomic since `Decimal` isn't
/// lock-free-representable; every other counter only ever increments, so
/// a plain `Relaxed` `AtomicU64` is enough.
#[derive(Default)]
pub struct OrchestratorStats {
    pub running: AtomicBool,
    pub feed_events_processed: AtomicU64,
    pub opportunities_found: AtomicU64,
    pub trades_complete: AtomicU64,
    pub trades_unwound: AtomicU64,
    pub trades_unwind_failed: AtomicU64,
    total_realized_pnl: Mutex<Decimal>,
}

impl OrchestratorStats {
    pub fn total_realized_pnl(&self) -> Decimal {
        *self.total_realized_pnl.lock().unwrap()
    }

    fn add_realized_pnl(&self, delta: Decimal) {
        *self.total_realized_pnl.lock().unwrap() += delta;
    }
}

/// Picks the account `run_embedded` trades this opportunity under, and
/// removes it from `registry` for the duration of that trade - see the
/// module doc comment's note on why (avoiding an `.await` held across a
/// `std::sync::MutexGuard`). "First enabled PAPER account found" is a
/// deliberately simple selection rule: this loop does not yet support
/// running several accounts' trades concurrently or choosing between them
/// by strategy - see `docs/dashboard-extension-plan.md`.
fn checkout_trading_account(registry: &Mutex<AccountRegistry>) -> Option<AccountContext> {
    let mut reg = registry.lock().unwrap();
    let id = reg
        .all()
        .find(|ctx| ctx.account.enabled && ctx.account.mode == AccountMode::Paper)
        .map(|ctx| ctx.account.id)?;
    reg.remove(&id)
}

fn side_str(side: Side) -> &'static str {
    match side {
        Side::Buy => "BUY",
        Side::Sell => "SELL",
    }
}

fn apply_and_publish_fill(
    bus: &EventBus,
    account_id: AccountId,
    balances: &mut AccountBalances,
    trade_id: Uuid,
    fill: &LegFill,
    at: DateTime<Utc>,
) {
    let signed_size = match fill.side {
        Side::Buy => fill.size.raw(),
        Side::Sell => -fill.size.raw(),
    };
    let cash_delta = match fill.side {
        Side::Buy => -fill.total_cost,
        Side::Sell => fill.total_cost,
    };
    balances.apply_fill(fill.token_id.clone(), signed_size, cash_delta);
    bus.publish(Event::Fill {
        trade_id,
        account_id,
        token_id: fill.token_id.clone(),
        side: side_str(fill.side).to_string(),
        price: fill.avg_price.to_string(),
        size: fill.size.to_string(),
        leg: fill.leg,
        at,
    });
}

/// Turns one `TradeOutcome` into the dashboard-visible record of it:
/// applies every fill to `balances` (positions and cash move exactly as
/// they would if this were a real account's ledger) and publishes the
/// `RiskCheck`/`Fill`/`StateTransition`/`OpportunityRejected`/
/// `KillSwitchTriggered` events the frontend's panels already know how to
/// render (see `frontend/src/state/reducer.ts` - built well before this
/// function existed to publish anything to them). One `StateTransition`
/// per trade, summarizing found -> terminal state, rather than mirroring
/// every internal state-machine hop - a simpler, still-honest signal.
fn record_outcome(
    bus: &EventBus,
    account_id: AccountId,
    balances: &mut AccountBalances,
    relationship_id: String,
    trade_id: Uuid,
    outcome: &TradeOutcome,
) {
    let now = Utc::now();
    match outcome {
        TradeOutcome::RejectedPreTrade { reason } => {
            bus.publish(Event::RiskCheck {
                account_id,
                relationship_id: relationship_id.clone(),
                passed: false,
                reason: Some(reason.clone()),
                at: now,
            });
            bus.publish(Event::OpportunityRejected {
                relationship_id,
                reason: reason.clone(),
                at: now,
            });
        }
        TradeOutcome::Complete {
            fills,
            realized_pnl,
        } => {
            bus.publish(Event::RiskCheck {
                account_id,
                relationship_id: relationship_id.clone(),
                passed: true,
                reason: None,
                at: now,
            });
            for fill in fills {
                apply_and_publish_fill(bus, account_id, balances, trade_id, fill, now);
            }
            balances.realized_pnl_today += realized_pnl;
            bus.publish(Event::StateTransition {
                trade_id,
                account_id,
                relationship_id,
                from: "Found".into(),
                to: "Complete".into(),
                event: "trade complete".into(),
                at: now,
            });
        }
        TradeOutcome::Unwound {
            fills,
            realized_pnl,
        } => {
            bus.publish(Event::RiskCheck {
                account_id,
                relationship_id: relationship_id.clone(),
                passed: true,
                reason: None,
                at: now,
            });
            for fill in fills {
                apply_and_publish_fill(bus, account_id, balances, trade_id, fill, now);
            }
            balances.realized_pnl_today += realized_pnl;
            bus.publish(Event::StateTransition {
                trade_id,
                account_id,
                relationship_id,
                from: "Found".into(),
                to: "Unwound".into(),
                event: "unwound after failed hedge".into(),
                at: now,
            });
        }
        TradeOutcome::UnwindFailed { fills } => {
            bus.publish(Event::RiskCheck {
                account_id,
                relationship_id: relationship_id.clone(),
                passed: true,
                reason: None,
                at: now,
            });
            for fill in fills {
                apply_and_publish_fill(bus, account_id, balances, trade_id, fill, now);
            }
            bus.publish(Event::StateTransition {
                trade_id,
                account_id,
                relationship_id: relationship_id.clone(),
                from: "Found".into(),
                to: "UnwindFailed".into(),
                event: "unwind failed - residual exposure".into(),
                at: now,
            });
            bus.publish(Event::KillSwitchTriggered {
                account_id: Some(account_id),
                token_id: None,
                trigger: format!("unwind failed for trade {trade_id}: residual exposure, manual intervention required"),
                scope: "account".into(),
                at: now,
            });
        }
    }
}

/// The loop `dashboard-bridge` drives: same feed/detection core as
/// `run()`, but every opportunity is published as `Event::OpportunityFound`
/// (visible to any dashboard client even before `execute_enabled` allows
/// acting on it), and - when `execute_enabled` is set and an enabled PAPER
/// account exists - executed against that account's own risk state via
/// `checkout_trading_account`, with the outcome recorded through
/// `record_outcome`. Runs until its `mpsc` channel closes (the feed task
/// exits); has no `Ctrl-C` branch of its own since it runs as a background
/// task inside `dashboard-bridge`'s process, whose own lifetime governs
/// this task's.
pub async fn run_embedded(
    config: EmbeddedConfig,
    registry: Arc<Mutex<AccountRegistry>>,
    bus: EventBus,
    execute_enabled: Arc<AtomicBool>,
    stats: Arc<OrchestratorStats>,
) -> Result<()> {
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
        "embedded orchestrator starting"
    );

    let store = Arc::new(RwLock::new(BookStore::new()));
    let feed_cfg = FeedEngineConfig {
        ws_url: config.ws_url.clone(),
        rest_url: config.rest_url.clone(),
        backoff: Default::default(),
    };
    let engine = FeedEngine::new(feed_cfg, store.clone()).with_event_bus(bus.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
    let feed_tokens = token_ids.clone();
    tokio::spawn(async move {
        engine.run(feed_tokens, tx).await;
    });

    stats.running.store(true, Ordering::SeqCst);
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(60));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                tracing::info!(
                    feed_events_processed = stats.feed_events_processed.load(Ordering::Relaxed),
                    opportunities_found = stats.opportunities_found.load(Ordering::Relaxed),
                    trades_complete = stats.trades_complete.load(Ordering::Relaxed),
                    trades_unwound = stats.trades_unwound.load(Ordering::Relaxed),
                    trades_unwind_failed = stats.trades_unwind_failed.load(Ordering::Relaxed),
                    total_realized_pnl = %stats.total_realized_pnl(),
                    "embedded orchestrator heartbeat"
                );
            }
            maybe_event = rx.recv() => {
                let Some(feed_event) = maybe_event else {
                    stats.running.store(false, Ordering::SeqCst);
                    anyhow::bail!("feed engine channel closed unexpectedly");
                };
                stats.feed_events_processed.fetch_add(1, Ordering::Relaxed);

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
                    stats.opportunities_found.fetch_add(1, Ordering::Relaxed);
                    let can_execute = execute_enabled.load(Ordering::SeqCst);
                    let checked_out = if can_execute {
                        checkout_trading_account(&registry)
                    } else {
                        None
                    };

                    bus.publish(Event::OpportunityFound {
                        opportunity_id: format!("{}-{}", relationship.id, Uuid::new_v4()),
                        relationship_id: relationship.id.clone(),
                        account_id: checked_out.as_ref().map(|ctx| ctx.account.id),
                        probe_size: opp.probe_size.to_string(),
                        net_edge: opp.net_edge.to_string(),
                        at: Utc::now(),
                    });

                    let Some(mut ctx) = checked_out else {
                        continue;
                    };
                    let account_id = ctx.account.id;

                    let (trade_id, outcome) = {
                        let store_guard = store.read().await;
                        execute_opportunity(
                            relationship,
                            &opp,
                            &store_guard,
                            &ctx.risk_limits,
                            &config.arb_params,
                            &mut ctx.risk_state,
                            &mut ctx.kill_switch,
                        )
                        .await
                    };

                    record_outcome(
                        &bus,
                        account_id,
                        &mut ctx.balances,
                        relationship.id.clone(),
                        trade_id,
                        &outcome,
                    );

                    match &outcome {
                        TradeOutcome::Complete { realized_pnl, .. } => {
                            stats.trades_complete.fetch_add(1, Ordering::Relaxed);
                            stats.add_realized_pnl(*realized_pnl);
                        }
                        TradeOutcome::Unwound { realized_pnl, .. } => {
                            stats.trades_unwound.fetch_add(1, Ordering::Relaxed);
                            stats.add_realized_pnl(*realized_pnl);
                        }
                        TradeOutcome::UnwindFailed { .. } => {
                            stats.trades_unwind_failed.fetch_add(1, Ordering::Relaxed);
                            tracing::error!(
                                account_id = %account_id,
                                "kill switch tripped after a failed unwind - no new trades for \
                                 this account will be approved until an explicit reset"
                            );
                        }
                        TradeOutcome::RejectedPreTrade { .. } => {}
                    }

                    // Put the account back - `checkout_trading_account`
                    // removed it, so this can only fail if something else
                    // reinserted the same id in the meantime, which never
                    // happens (accounts are only ever added with a freshly
                    // generated id, never re-added under an existing one).
                    registry.lock().unwrap().add(ctx).ok();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use spreadforge_accounts::Account;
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
        let (_trade_id, outcome) = execute_opportunity(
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
            TradeOutcome::Complete {
                realized_pnl,
                fills,
            } => {
                assert_eq!(realized_pnl, dec!(0.5));
                assert_eq!(fills.len(), 2);
            }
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
        let (_trade_id, outcome) = execute_opportunity(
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
        let (_trade_id, outcome) = execute_opportunity(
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
        let (_trade_id, outcome) = execute_opportunity(
            &relationship,
            &opp,
            &store,
            &generous_limits(),
            &params(),
            &mut risk_state,
            &mut kill_switch,
        )
        .await;

        assert!(matches!(outcome, TradeOutcome::UnwindFailed { .. }));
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

    fn test_account(label: &str, mode: AccountMode, enabled: bool) -> AccountContext {
        let account = Account {
            id: AccountId::new_v4(),
            label: label.into(),
            mode,
            enabled,
            capital_allocation: dec!(10000),
            created_at: Utc::now(),
        };
        AccountContext::new(account, generous_limits(), Utc::now())
    }

    #[test]
    fn checkout_trading_account_finds_the_first_enabled_paper_account() {
        let registry = Mutex::new(AccountRegistry::new());
        let disabled = test_account("disabled", AccountMode::Paper, false);
        let live = test_account("live", AccountMode::Live, true);
        let paper_id = {
            let mut reg = registry.lock().unwrap();
            reg.add(disabled).unwrap();
            reg.add(live).unwrap();
            let paper = test_account("paper", AccountMode::Paper, true);
            let id = paper.account.id;
            reg.add(paper).unwrap();
            id
        };

        let ctx = checkout_trading_account(&registry).unwrap();
        assert_eq!(ctx.account.id, paper_id);
        // Checked out - no longer present in the registry until put back.
        assert!(registry.lock().unwrap().get(&paper_id).is_none());
    }

    #[test]
    fn checkout_trading_account_returns_none_with_no_eligible_account() {
        let registry = Mutex::new(AccountRegistry::new());
        registry
            .lock()
            .unwrap()
            .add(test_account("disabled", AccountMode::Paper, false))
            .unwrap();
        registry
            .lock()
            .unwrap()
            .add(test_account("live", AccountMode::Live, true))
            .unwrap();

        assert!(checkout_trading_account(&registry).is_none());
    }

    #[test]
    fn record_outcome_on_rejection_publishes_risk_check_and_opportunity_rejected() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let mut balances = AccountBalances::default();
        let account_id = AccountId::new_v4();

        record_outcome(
            &bus,
            account_id,
            &mut balances,
            "rel_1".into(),
            Uuid::new_v4(),
            &TradeOutcome::RejectedPreTrade {
                reason: "too big".into(),
            },
        );

        let first = rx.try_recv().unwrap();
        assert!(matches!(first, Event::RiskCheck { passed: false, .. }));
        let second = rx.try_recv().unwrap();
        assert!(matches!(second, Event::OpportunityRejected { .. }));
        assert!(rx.try_recv().is_err());
        // No fill occurred - balances must be untouched.
        assert_eq!(balances.cash_balance, Decimal::ZERO);
    }

    #[test]
    fn record_outcome_on_complete_applies_fills_and_realized_pnl_to_balances() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let mut balances = AccountBalances::default();
        let account_id = AccountId::new_v4();
        let trade_id = Uuid::new_v4();

        let fills = vec![
            LegFill {
                token_id: TokenId::from("yes"),
                side: Side::Buy,
                avg_price: Price::new(dec!(0.45)).unwrap(),
                size: Size::new(dec!(10)).unwrap(),
                total_cost: dec!(4.5),
                leg: 1,
            },
            LegFill {
                token_id: TokenId::from("no"),
                side: Side::Buy,
                avg_price: Price::new(dec!(0.50)).unwrap(),
                size: Size::new(dec!(10)).unwrap(),
                total_cost: dec!(5.0),
                leg: 2,
            },
        ];

        record_outcome(
            &bus,
            account_id,
            &mut balances,
            "rel_1".into(),
            trade_id,
            &TradeOutcome::Complete {
                fills,
                realized_pnl: dec!(0.5),
            },
        );

        assert_eq!(balances.cash_balance, dec!(-9.5)); // -4.5 - 5.0
        assert_eq!(balances.position(&TokenId::from("yes")), dec!(10));
        assert_eq!(balances.position(&TokenId::from("no")), dec!(10));
        assert_eq!(balances.realized_pnl_today, dec!(0.5));

        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::RiskCheck { passed: true, .. }
        ));
        assert!(matches!(rx.try_recv().unwrap(), Event::Fill { leg: 1, .. }));
        assert!(matches!(rx.try_recv().unwrap(), Event::Fill { leg: 2, .. }));
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::StateTransition { .. }
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn record_outcome_on_unwind_failed_trips_kill_switch_event() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let mut balances = AccountBalances::default();
        let account_id = AccountId::new_v4();

        record_outcome(
            &bus,
            account_id,
            &mut balances,
            "rel_1".into(),
            Uuid::new_v4(),
            &TradeOutcome::UnwindFailed { fills: vec![] },
        );

        let events: Vec<Event> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            Event::KillSwitchTriggered {
                account_id: Some(_),
                ..
            }
        )));
    }
}
