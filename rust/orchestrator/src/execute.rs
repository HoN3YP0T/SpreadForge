//! One opportunity's lifecycle, split into three phases so an account's
//! state never has to leave the shared registry while a trade runs:
//!
//! 1. `approve_trade` - synchronous; runs the account's own pre-trade risk
//!    check and records the trade as open in its `RiskState`. The caller
//!    holds the registry lock for exactly this call.
//! 2. `execute_legs` - async; submits both legs (and any unwind) to the
//!    gateway. Touches no account state at all.
//! 3. `settle_trade` - synchronous; closes the trade in `RiskState` with its
//!    realized P&L and trips the account's kill switch on a failed unwind.
//!    Again under the registry lock.
//!
//! Previously the whole account was *removed* from the registry for the
//! trade's duration, so a dashboard command landing in that window saw
//! "account not found", `GET /state` briefly showed the account missing,
//! and - worst - a global kill-switch trip skipped it and was then silently
//! overwritten when the account was put back.
//!
//! P&L is computed from the fills actually produced (per-level prices and
//! per-level taker fees), never from the detection-time estimate.

use chrono::{DateTime, Utc};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use spreadforge_arb::{
    detect_relationship_opportunity, ArbParams, FeeSchedule, Opportunity, Relationship,
};
use spreadforge_book::BookStore;
use spreadforge_common::{ConditionId, FeedTimestamp, Price, Side, Size, TokenId};
use spreadforge_execution::{
    Event as ExecEvent, ExecutionMachine, OrderGateway, OrderOutcome, OrderRequest, OrderType,
    PaperGateway,
};
use spreadforge_risk::{
    pre_trade_check, KillSwitch, KillSwitchTrigger, RiskLimits, RiskState, TradeRequest,
};
use uuid::Uuid;

use crate::paper::walk_levels;

/// One completed order, as observed from the gateway, plus the per-level
/// breakdown and modeled taker fee needed to book it exactly.
#[derive(Debug, Clone, PartialEq)]
pub struct LegFill {
    pub token_id: TokenId,
    pub side: Side,
    pub avg_price: Price,
    pub size: Size,
    /// `sum(price * size)` over `levels` - paid (buy) or received (sell),
    /// before fee.
    pub total_cost: Decimal,
    /// Taker fee, summed per matched level at that level's price.
    pub fee: Decimal,
    /// Every book level this order matched, best price first.
    pub levels: Vec<(Price, Size)>,
    /// Taker fee for each entry of `levels` (sums exactly to `fee`).
    pub level_fees: Vec<Decimal>,
    pub leg: u8,
    pub filled_at: DateTime<Utc>,
}

impl LegFill {
    /// Signed cash effect on the account: buys pay cost + fee, sells receive
    /// proceeds - fee.
    pub fn cash_delta(&self) -> Decimal {
        match self.side {
            Side::Buy => -(self.total_cost + self.fee),
            Side::Sell => self.total_cost - self.fee,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TradeOutcome {
    /// Both legs filled, fully hedged - the spread is locked in.
    /// `realized_pnl = settlement value - total cost - total fees`.
    Complete {
        fills: Vec<LegFill>,
        realized_pnl: Decimal,
    },
    /// Never took on exposure (risk-rejected, or leg1 couldn't fill).
    RejectedPreTrade { reason: String },
    /// Exposure existed briefly but was closed back out.
    /// `realized_pnl = proceeds - cost - fees`.
    Unwound {
        fills: Vec<LegFill>,
        realized_pnl: Decimal,
    },
    /// Exposure could not be closed out - the account's kill switch is
    /// tripped by `settle_trade`; a human must investigate and reset it.
    /// `realized_pnl` books the residual position at zero (conservative).
    UnwindFailed {
        fills: Vec<LegFill>,
        realized_pnl: Decimal,
    },
}

impl TradeOutcome {
    pub fn fills(&self) -> &[LegFill] {
        match self {
            TradeOutcome::Complete { fills, .. }
            | TradeOutcome::Unwound { fills, .. }
            | TradeOutcome::UnwindFailed { fills, .. } => fills,
            TradeOutcome::RejectedPreTrade { .. } => &[],
        }
    }

    pub fn realized_pnl(&self) -> Option<Decimal> {
        match self {
            TradeOutcome::Complete { realized_pnl, .. }
            | TradeOutcome::Unwound { realized_pnl, .. }
            | TradeOutcome::UnwindFailed { realized_pnl, .. } => Some(*realized_pnl),
            TradeOutcome::RejectedPreTrade { .. } => None,
        }
    }

    /// The `trades.final_state` value this outcome is persisted as.
    pub fn final_state(&self) -> &'static str {
        match self {
            TradeOutcome::Complete { .. } => "COMPLETE",
            TradeOutcome::RejectedPreTrade { .. } => "REJECTED_PRE_TRADE",
            TradeOutcome::Unwound { .. } => "UNWOUND",
            TradeOutcome::UnwindFailed { .. } => "UNWIND_FAILED",
        }
    }
}

/// A trade that passed its account's risk check and is recorded as open.
pub struct ApprovedTrade {
    pub trade_id: Uuid,
    pub opened_at: DateTime<Utc>,
    machine: ExecutionMachine,
}

impl std::fmt::Debug for ApprovedTrade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovedTrade")
            .field("trade_id", &self.trade_id)
            .field("opened_at", &self.opened_at)
            .field("state", &self.machine.state())
            .finish()
    }
}

fn trade_request(relationship: &Relationship, opp: &Opportunity) -> TradeRequest {
    let leg1 = &relationship.legs[0];
    TradeRequest {
        market_condition_id: leg1.market_condition_id.clone(),
        event_id: relationship.id.clone(),
        order_size: opp.probe_size,
        notional: opp.total_leg_cost,
        tokens_involved: relationship
            .legs
            .iter()
            .map(|l| l.token_id.clone())
            .collect(),
    }
}

/// Phase 1. On rejection returns the trade id the attempt was assigned and
/// the reason; nothing in `risk_state` changes.
pub fn approve_trade(
    relationship: &Relationship,
    opp: &Opportunity,
    limits: &RiskLimits,
    risk_state: &mut RiskState,
    kill_switch: &KillSwitch,
    now: DateTime<Utc>,
) -> Result<ApprovedTrade, (Uuid, String)> {
    debug_assert_eq!(
        relationship.legs.len(),
        2,
        "only 2-leg relationships are executable"
    );
    let mut machine = ExecutionMachine::new(relationship.id.clone());
    let trade_id = machine.id;
    machine.apply(ExecEvent::BeginValidation).unwrap();
    machine.apply(ExecEvent::ValidationPassed).unwrap();

    let request = trade_request(relationship, opp);
    if let Err(rejection) = pre_trade_check(limits, risk_state, kill_switch, now, &request) {
        let reason = rejection.to_string();
        machine
            .apply(ExecEvent::RiskRejected {
                reason: reason.clone(),
            })
            .unwrap();
        tracing::info!(relationship_id = %relationship.id, reason = %reason, "opportunity rejected by risk gate");
        return Err((trade_id, reason));
    }
    machine.apply(ExecEvent::RiskApproved).unwrap();
    risk_state.open_trade(
        trade_id,
        request.market_condition_id,
        request.event_id,
        request.notional,
        FeedTimestamp::now(),
        2,
    );
    Ok(ApprovedTrade {
        trade_id,
        opened_at: now,
        machine,
    })
}

fn fees_for_levels(
    schedule: &FeeSchedule,
    condition: &ConditionId,
    levels: &[(Price, Size)],
) -> Vec<Decimal> {
    levels
        .iter()
        .map(|(price, size)| schedule.taker_fee(Some(condition), *price, *size))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn leg_fill(
    store: &BookStore,
    schedule: &FeeSchedule,
    condition: &ConditionId,
    token: &TokenId,
    side: Side,
    avg_price: Price,
    size: Size,
    total_cost: Decimal,
    leg: u8,
) -> LegFill {
    let levels = store
        .get(token)
        .map(|book| walk_levels(book, side, size))
        .unwrap_or_default();
    let level_fees = fees_for_levels(schedule, condition, &levels);
    LegFill {
        token_id: token.clone(),
        side,
        avg_price,
        size,
        total_cost,
        fee: level_fees.iter().copied().sum(),
        levels,
        level_fees,
        leg,
        filled_at: Utc::now(),
    }
}

fn bps_filled(filled: Size, target: Size) -> u32 {
    if target.raw().is_zero() {
        return 0;
    }
    ((filled.raw() / target.raw()) * Decimal::from(10_000))
        .to_u32()
        .unwrap_or(0)
}

fn total_fees(fills: &[LegFill]) -> Decimal {
    fills.iter().map(|f| f.fee).sum()
}

fn net_cash(fills: &[LegFill]) -> Decimal {
    fills.iter().map(|f| f.cash_delta()).sum()
}

/// Phase 2: both legs (and any unwind) against `store` through a paper
/// gateway. Precondition: `relationship.legs.len() == 2`.
pub async fn execute_legs(
    approved: &mut ApprovedTrade,
    relationship: &Relationship,
    opp: &Opportunity,
    store: &BookStore,
    params: &ArbParams,
) -> TradeOutcome {
    let gateway = PaperGateway::new(store);
    execute_legs_with(approved, relationship, opp, store, params, &gateway).await
}

async fn execute_legs_with<G: OrderGateway>(
    approved: &mut ApprovedTrade,
    relationship: &Relationship,
    opp: &Opportunity,
    store: &BookStore,
    params: &ArbParams,
    gateway: &G,
) -> TradeOutcome {
    let machine = &mut approved.machine;
    let leg1 = &relationship.legs[0];
    let leg2 = &relationship.legs[1];
    let schedule = &params.fee_schedule;
    let mut fills: Vec<LegFill> = Vec::new();

    let leg1_outcome = gateway
        .submit_order(OrderRequest {
            token_id: leg1.token_id.clone(),
            side: Side::Buy,
            size: opp.probe_size,
            order_type: OrderType::Fok,
        })
        .await;

    let leg1_size = match leg1_outcome {
        OrderOutcome::Filled {
            avg_price,
            filled_size,
            total_cost,
        } => {
            machine.apply(ExecEvent::Leg1Filled).unwrap();
            fills.push(leg_fill(
                store,
                schedule,
                &leg1.market_condition_id,
                &leg1.token_id,
                Side::Buy,
                avg_price,
                filled_size,
                total_cost,
                1,
            ));
            filled_size
        }
        OrderOutcome::Rejected { reason } => {
            machine
                .apply(ExecEvent::Leg1Rejected {
                    reason: reason.clone(),
                })
                .unwrap();
            tracing::info!(relationship_id = %relationship.id, reason, "leg1 rejected, zero exposure");
            return TradeOutcome::RejectedPreTrade {
                reason: format!("leg1 not filled: {reason}"),
            };
        }
        OrderOutcome::TimedOut => {
            // Not reachable via FOK (PaperGateway only times out GTC).
            machine.apply(ExecEvent::Leg1TimedOut).unwrap();
            return TradeOutcome::RejectedPreTrade {
                reason: "leg1 timed out".into(),
            };
        }
        OrderOutcome::PartiallyFilled {
            avg_price,
            total_cost,
            filled_size,
            ..
        } => {
            // Not reachable via FOK either - handled for exhaustiveness.
            machine
                .apply(ExecEvent::Leg1PartiallyFilled {
                    filled_bps_of_target: bps_filled(filled_size, opp.probe_size),
                })
                .unwrap();
            fills.push(leg_fill(
                store,
                schedule,
                &leg1.market_condition_id,
                &leg1.token_id,
                Side::Buy,
                avg_price,
                filled_size,
                total_cost,
                1,
            ));
            return unwind(
                machine,
                gateway,
                store,
                schedule,
                &leg1.market_condition_id,
                &leg1.token_id,
                filled_size,
                fills,
            )
            .await;
        }
    };

    // Pre-submit re-check before firing leg2: is the relationship still
    // profitable on the book as it stands now?
    if detect_relationship_opportunity(relationship, store, params, opp.probe_size).is_none() {
        machine.apply(ExecEvent::LiquidityDisappeared).unwrap();
        return unwind(
            machine,
            gateway,
            store,
            schedule,
            &leg1.market_condition_id,
            &leg1.token_id,
            leg1_size,
            fills,
        )
        .await;
    }

    let leg2_outcome = gateway
        .submit_order(OrderRequest {
            token_id: leg2.token_id.clone(),
            side: Side::Buy,
            size: opp.probe_size,
            order_type: OrderType::Fok,
        })
        .await;

    match leg2_outcome {
        OrderOutcome::Filled {
            avg_price,
            filled_size,
            total_cost,
        } => {
            machine.apply(ExecEvent::Leg2Filled).unwrap();
            machine.apply(ExecEvent::FinalizeRecorded).unwrap();
            fills.push(leg_fill(
                store,
                schedule,
                &leg2.market_condition_id,
                &leg2.token_id,
                Side::Buy,
                avg_price,
                filled_size,
                total_cost,
                2,
            ));
            let realized_pnl = opp.settlement_value_total + net_cash(&fills);
            tracing::info!(
                relationship_id = %relationship.id,
                trade_id = %approved.trade_id,
                realized_pnl = %realized_pnl,
                fees = %total_fees(&fills),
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
                machine,
                gateway,
                store,
                schedule,
                &leg1.market_condition_id,
                &leg1.token_id,
                leg1_size,
                fills,
            )
            .await
        }
        OrderOutcome::TimedOut => {
            machine.apply(ExecEvent::Leg2TimedOut).unwrap();
            unwind(
                machine,
                gateway,
                store,
                schedule,
                &leg1.market_condition_id,
                &leg1.token_id,
                leg1_size,
                fills,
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
                machine,
                gateway,
                store,
                schedule,
                &leg1.market_condition_id,
                &leg1.token_id,
                leg1_size,
                fills,
            )
            .await
        }
    }
}

/// Every recovery path funnels through here (`ForceUnwind` is legal from
/// every exposed intermediate state): sell the exposed leg1 position back
/// into the book. If that fails too, the outcome is `UnwindFailed`, which
/// `settle_trade` turns into a kill-switch trip - never a silent terminal
/// state.
#[allow(clippy::too_many_arguments)]
async fn unwind<G: OrderGateway>(
    machine: &mut ExecutionMachine,
    gateway: &G,
    store: &BookStore,
    schedule: &FeeSchedule,
    condition: &ConditionId,
    unwind_token: &TokenId,
    unwind_size: Size,
    mut fills: Vec<LegFill>,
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
            fills.push(leg_fill(
                store,
                schedule,
                condition,
                unwind_token,
                Side::Sell,
                avg_price,
                filled_size,
                proceeds,
                1,
            ));
            let realized_pnl = net_cash(&fills);
            tracing::warn!(realized_pnl = %realized_pnl, "trade unwound");
            TradeOutcome::Unwound {
                fills,
                realized_pnl,
            }
        }
        _ => {
            machine
                .apply(ExecEvent::UnwindFailed {
                    reason: "could not sell back the exposed position".into(),
                })
                .unwrap();
            let realized_pnl = net_cash(&fills);
            tracing::error!(
                token = %unwind_token,
                booked_loss = %realized_pnl,
                "UNWIND FAILED - residual exposure, kill switch will be tripped"
            );
            TradeOutcome::UnwindFailed {
                fills,
                realized_pnl,
            }
        }
    }
}

/// Phase 3: closes the trade opened by `approve_trade`.
pub fn settle_trade(
    trade_id: Uuid,
    outcome: &TradeOutcome,
    risk_state: &mut RiskState,
    kill_switch: &mut KillSwitch,
    now: DateTime<Utc>,
) {
    match outcome {
        TradeOutcome::RejectedPreTrade { .. } => {
            risk_state.close_trade(trade_id, Decimal::ZERO, now, 2)
        }
        TradeOutcome::Complete { realized_pnl, .. }
        | TradeOutcome::Unwound { realized_pnl, .. } => {
            risk_state.close_trade(trade_id, *realized_pnl, now, 2)
        }
        TradeOutcome::UnwindFailed { realized_pnl, .. } => {
            kill_switch.trip_global(
                KillSwitchTrigger::ApiFailure {
                    context: unwind_failed_context(trade_id),
                },
                FeedTimestamp::now(),
            );
            risk_state.close_trade(trade_id, *realized_pnl, now, 2);
        }
    }
}

pub fn unwind_failed_context(trade_id: Uuid) -> String {
    format!("unwind failed for trade {trade_id}: residual exposure, manual intervention required")
}

/// All three phases in sequence against a single `RiskState`/`KillSwitch`,
/// the shape callers without a shared registry (and the unit tests) use.
///
/// Precondition: `relationship.legs.len() == 2`.
pub async fn execute_opportunity(
    relationship: &Relationship,
    opp: &Opportunity,
    store: &BookStore,
    limits: &RiskLimits,
    params: &ArbParams,
    risk_state: &mut RiskState,
    kill_switch: &mut KillSwitch,
) -> (Uuid, TradeOutcome) {
    let now = Utc::now();
    let mut approved = match approve_trade(relationship, opp, limits, risk_state, kill_switch, now)
    {
        Ok(a) => a,
        Err((trade_id, reason)) => return (trade_id, TradeOutcome::RejectedPreTrade { reason }),
    };
    let outcome = execute_legs(&mut approved, relationship, opp, store, params).await;
    settle_trade(
        approved.trade_id,
        &outcome,
        risk_state,
        kill_switch,
        Utc::now(),
    );
    (approved.trade_id, outcome)
}
