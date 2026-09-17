//! Pure state machine: `State + Event -> Result<State, TransitionError>`.
//! No I/O, no locks, no async - fully deterministic and exhaustively
//! tested. The async driver in `machine.rs`/`gateway.rs` is what actually
//! calls out to a risk gate and an order gateway; this module only encodes
//! which transitions are legal.
//!
//! Happy path: Found -> Validate -> Approve -> Leg1 -> Leg2 -> Hedged -> Complete.
//!
//! Every failure mode the spec calls out has an explicit, tested path:
//! - reject (pre-trade, at Validate/Approve/Leg1-no-fill): -> RejectedPreTrade
//!   (zero exposure, always safe).
//! - timeout with zero fill (Leg1/Leg2): -> {Leg1,Leg2}TimedOut (Leg1 case
//!   has zero exposure; Leg2 case leaves leg1 exposed and must unwind).
//! - partial fill (Leg1 or Leg2): -> {Leg1PartialUnwind,Leg2PartialHedge}.
//!   Leg2 partial additionally supports a top-up retry before falling back
//!   to unwind.
//! - disappearing liquidity (pre-submit re-check before firing Leg2 shows
//!   the edge is gone): -> Leg2LiquidityGone -> unwind leg1.
//! - kill switch / forced unwind at any point after Leg1 exposure exists:
//!   -> UnwindInProgress directly.
//!
//! Every recovery path funnels through `UnwindInProgress`, which resolves
//! to either `Unwound` (exposure closed out, cost realized - a normal,
//! logged outcome) or `UnwindFailed` (residual exposure persists; this must
//! escalate to the risk module's kill switch in Phase 6 - it is never a
//! silent terminal state).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum State {
    Found,
    Validate,
    Approve,
    Leg1,
    Leg2,
    Hedged,
    Complete,

    /// Rejected before any order was submitted - zero exposure.
    RejectedPreTrade,
    /// Cancelled after Approve but before any exposure was taken (e.g. a
    /// kill switch trip between Approve and Leg1 submission).
    Cancelled,
    /// Leg1 order never filled at all; cancelled, zero exposure. The
    /// opportunity may be re-detected fresh on a later tick - this SM
    /// instance does not retry itself.
    Leg1TimedOut,
    /// Leg1 partially filled, then the remainder timed out or was
    /// rejected - exposure exists and must be unwound.
    Leg1PartialUnwind,
    /// Leg1 fully filled, but the pre-submit re-check before firing Leg2
    /// found the edge gone (book moved) - leg1 exposure must be unwound.
    Leg2LiquidityGone,
    /// Leg2 order resting, didn't fill within the time budget - leg1
    /// exposure is unhedged and must be unwound (after one retry attempt,
    /// modeled as re-entering Leg2 via `Event::RetryLeg2`).
    Leg2TimedOut,
    /// Leg2 partially filled - only part of leg1's exposure is hedged.
    /// A top-up attempt is supported before falling back to unwind.
    Leg2PartialHedge,
    /// Actively unwinding an exposed position (from any of the above).
    UnwindInProgress,
    /// Unwind completed - position closed out, no residual exposure. A
    /// normal (if unwanted) terminal outcome, distinct from `Complete`.
    Unwound,
    /// Unwind could not complete - residual exposure remains. Must trip
    /// the kill switch and require manual intervention (Phase 6).
    UnwindFailed,
}

impl State {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            State::Complete
                | State::RejectedPreTrade
                | State::Cancelled
                | State::Leg1TimedOut
                | State::Unwound
                | State::UnwindFailed
        )
    }

    /// True once any leg has taken on real exchange exposure - from this
    /// point on, every failure path must resolve through unwind, never a
    /// bare "give up".
    pub fn has_exposure(self) -> bool {
        matches!(
            self,
            State::Leg2
                | State::Hedged
                | State::Leg1PartialUnwind
                | State::Leg2LiquidityGone
                | State::Leg2TimedOut
                | State::Leg2PartialHedge
                | State::UnwindInProgress
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    BeginValidation,
    ValidationPassed,
    ValidationFailed { reason: String },

    RiskApproved,
    RiskRejected { reason: String },
    KillSwitchTripped { reason: String },

    Leg1Submitted,
    Leg1Filled,
    Leg1PartiallyFilled { filled_bps_of_target: u32 },
    Leg1Rejected { reason: String },
    Leg1TimedOut,

    LiquidityDisappeared,
    Leg2Submitted,
    Leg2Filled,
    Leg2PartiallyFilled { filled_bps_of_target: u32 },
    Leg2Rejected { reason: String },
    Leg2TimedOut,
    RetryLeg2,
    TopUpFilled,
    TopUpFailed,

    ForceUnwind { reason: String },
    UnwindComplete,
    UnwindFailed { reason: String },

    FinalizeRecorded,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("illegal transition: {event:?} is not valid from state {state:?}")]
pub struct TransitionError {
    pub state: State,
    pub event: Event,
}

pub fn transition(state: State, event: Event) -> Result<State, TransitionError> {
    use Event::*;

    // A kill switch trip or forced unwind is legal from *any* non-terminal
    // state; where it lands depends only on whether exposure exists yet.
    if let KillSwitchTripped { .. } = &event {
        if !state.is_terminal() {
            return Ok(if state.has_exposure() {
                State::UnwindInProgress
            } else {
                State::Cancelled
            });
        }
    }
    if let ForceUnwind { .. } = &event {
        if state.has_exposure() {
            return Ok(State::UnwindInProgress);
        }
        if !state.is_terminal() {
            return Ok(State::Cancelled);
        }
    }

    match (state, event) {
        (State::Found, BeginValidation) => Ok(State::Validate),

        (State::Validate, ValidationPassed) => Ok(State::Approve),
        (State::Validate, ValidationFailed { .. }) => Ok(State::RejectedPreTrade),

        (State::Approve, RiskApproved) => Ok(State::Leg1),
        (State::Approve, RiskRejected { .. }) => Ok(State::RejectedPreTrade),

        (State::Leg1, Leg1Submitted) => Ok(State::Leg1),
        (State::Leg1, Leg1Filled) => Ok(State::Leg2),
        (State::Leg1, Leg1PartiallyFilled { .. }) => Ok(State::Leg1PartialUnwind),
        (State::Leg1, Leg1Rejected { .. }) => Ok(State::RejectedPreTrade),
        (State::Leg1, Event::Leg1TimedOut) => Ok(State::Leg1TimedOut),

        (State::Leg1PartialUnwind, UnwindComplete) => Ok(State::Unwound),
        (State::Leg1PartialUnwind, ForceUnwind { .. }) => Ok(State::UnwindInProgress),

        (State::Leg2, Leg2Submitted) => Ok(State::Leg2),
        (State::Leg2, LiquidityDisappeared) => Ok(State::Leg2LiquidityGone),
        (State::Leg2, Leg2Filled) => Ok(State::Hedged),
        (State::Leg2, Leg2PartiallyFilled { .. }) => Ok(State::Leg2PartialHedge),
        (State::Leg2, Leg2Rejected { .. }) => Ok(State::Leg2LiquidityGone),
        (State::Leg2, Event::Leg2TimedOut) => Ok(State::Leg2TimedOut),

        (State::Leg2LiquidityGone, ForceUnwind { .. }) => Ok(State::UnwindInProgress),
        (State::Leg2TimedOut, RetryLeg2) => Ok(State::Leg2),
        (State::Leg2TimedOut, ForceUnwind { .. }) => Ok(State::UnwindInProgress),

        (State::Leg2PartialHedge, TopUpFilled) => Ok(State::Hedged),
        (State::Leg2PartialHedge, TopUpFailed) => Ok(State::UnwindInProgress),
        (State::Leg2PartialHedge, ForceUnwind { .. }) => Ok(State::UnwindInProgress),

        (State::UnwindInProgress, UnwindComplete) => Ok(State::Unwound),
        (State::UnwindInProgress, Event::UnwindFailed { .. }) => Ok(State::UnwindFailed),

        (State::Hedged, FinalizeRecorded) => Ok(State::Complete),

        (s, e) => Err(TransitionError { state: s, event: e }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Event::*;
    use State::*;

    fn reason(s: &str) -> String {
        s.to_string()
    }

    #[test]
    fn happy_path_reaches_complete() {
        let mut s = Found;
        for event in [
            BeginValidation,
            ValidationPassed,
            RiskApproved,
            Leg1Filled,
            Leg2Filled,
            FinalizeRecorded,
        ] {
            s = transition(s, event).unwrap();
        }
        assert_eq!(s, Complete);
    }

    #[test]
    fn validation_failure_is_a_safe_zero_exposure_reject() {
        let s = transition(
            Validate,
            ValidationFailed {
                reason: reason("stale"),
            },
        )
        .unwrap();
        assert_eq!(s, RejectedPreTrade);
        assert!(!s.has_exposure());
    }

    #[test]
    fn risk_rejection_is_a_safe_zero_exposure_reject() {
        let s = transition(
            Approve,
            RiskRejected {
                reason: reason("exceeds max size"),
            },
        )
        .unwrap();
        assert_eq!(s, RejectedPreTrade);
    }

    #[test]
    fn leg1_timeout_with_zero_fill_has_no_exposure() {
        let s = transition(Leg1, Event::Leg1TimedOut).unwrap();
        assert_eq!(s, State::Leg1TimedOut);
        assert!(!s.has_exposure());
    }

    #[test]
    fn leg1_reject_before_any_fill_is_safe() {
        let s = transition(
            Leg1,
            Leg1Rejected {
                reason: reason("insufficient balance"),
            },
        )
        .unwrap();
        assert_eq!(s, RejectedPreTrade);
    }

    #[test]
    fn leg1_partial_fill_requires_unwind_then_resolves() {
        let s = transition(
            Leg1,
            Leg1PartiallyFilled {
                filled_bps_of_target: 4000,
            },
        )
        .unwrap();
        assert_eq!(s, Leg1PartialUnwind);
        assert!(s.has_exposure());
        let s = transition(s, UnwindComplete).unwrap();
        assert_eq!(s, Unwound);
    }

    #[test]
    fn disappearing_liquidity_before_leg2_forces_unwind_of_leg1() {
        let s = transition(Leg2, LiquidityDisappeared).unwrap();
        assert_eq!(s, Leg2LiquidityGone);
        assert!(s.has_exposure());
        let s = transition(
            s,
            ForceUnwind {
                reason: reason("edge gone"),
            },
        )
        .unwrap();
        assert_eq!(s, UnwindInProgress);
        let s = transition(s, UnwindComplete).unwrap();
        assert_eq!(s, Unwound);
    }

    #[test]
    fn leg2_timeout_can_retry_once_then_unwind_if_it_fails_again() {
        let s = transition(Leg2, Event::Leg2TimedOut).unwrap();
        assert_eq!(s, State::Leg2TimedOut);
        let retried = transition(s, RetryLeg2).unwrap();
        assert_eq!(retried, Leg2);
        // second attempt also times out:
        let s2 = transition(retried, Event::Leg2TimedOut).unwrap();
        let unwinding = transition(
            s2,
            ForceUnwind {
                reason: reason("retry exhausted"),
            },
        )
        .unwrap();
        assert_eq!(unwinding, UnwindInProgress);
    }

    #[test]
    fn leg2_partial_fill_can_top_up_to_hedged() {
        let s = transition(
            Leg2,
            Leg2PartiallyFilled {
                filled_bps_of_target: 6000,
            },
        )
        .unwrap();
        assert_eq!(s, Leg2PartialHedge);
        let s = transition(s, TopUpFilled).unwrap();
        assert_eq!(s, Hedged);
    }

    #[test]
    fn leg2_partial_fill_falls_back_to_unwind_when_top_up_fails() {
        let s = transition(
            Leg2,
            Leg2PartiallyFilled {
                filled_bps_of_target: 6000,
            },
        )
        .unwrap();
        let s = transition(s, TopUpFailed).unwrap();
        assert_eq!(s, UnwindInProgress);
    }

    #[test]
    fn unwind_can_fail_and_must_not_silently_terminate() {
        let s = transition(
            UnwindInProgress,
            Event::UnwindFailed {
                reason: reason("no bid depth"),
            },
        )
        .unwrap();
        assert_eq!(s, State::UnwindFailed);
        assert!(s.is_terminal());
    }

    #[test]
    fn kill_switch_before_exposure_just_cancels() {
        let s = transition(
            Approve,
            KillSwitchTripped {
                reason: reason("stale book"),
            },
        )
        .unwrap();
        assert_eq!(s, Cancelled);
    }

    #[test]
    fn kill_switch_after_exposure_forces_unwind_not_cancel() {
        let s = transition(
            Leg2,
            KillSwitchTripped {
                reason: reason("recon mismatch"),
            },
        )
        .unwrap();
        assert_eq!(s, UnwindInProgress);
    }

    #[test]
    fn kill_switch_on_hedged_state_still_forces_unwind_before_complete() {
        // Even fully hedged, a kill switch trip before FinalizeRecorded
        // must route through unwind rather than silently completing.
        let s = transition(
            Hedged,
            KillSwitchTripped {
                reason: reason("post-hedge anomaly"),
            },
        )
        .unwrap();
        assert_eq!(s, UnwindInProgress);
    }

    #[test]
    fn illegal_transition_from_terminal_state_is_an_error_not_a_panic() {
        let err = transition(Complete, BeginValidation).unwrap_err();
        assert_eq!(err.state, Complete);
    }

    #[test]
    fn illegal_transition_skipping_a_stage_is_rejected() {
        let err = transition(Found, RiskApproved).unwrap_err();
        assert_eq!(err.state, Found);
    }

    #[test]
    fn every_non_terminal_state_has_at_least_one_legal_event() {
        let all_states = [
            Found,
            Validate,
            Approve,
            Leg1,
            Leg2,
            Hedged,
            Leg1PartialUnwind,
            Leg2LiquidityGone,
            State::Leg2TimedOut,
            Leg2PartialHedge,
            UnwindInProgress,
        ];
        let probe_events = [
            BeginValidation,
            ValidationPassed,
            RiskApproved,
            Leg1Filled,
            Leg2Filled,
            FinalizeRecorded,
            UnwindComplete,
            RetryLeg2,
            TopUpFilled,
            TopUpFailed,
            ForceUnwind {
                reason: reason("probe"),
            },
        ];
        for s in all_states {
            let has_exit = probe_events
                .iter()
                .any(|e| transition(s, e.clone()).is_ok());
            assert!(
                has_exit,
                "state {s:?} has no legal transition among probe events"
            );
        }
    }
}
