//! Stateful wrapper around the pure `state::transition` function: tracks
//! current state, per-stage latency timestamps, and an append-only
//! transition history, logging every transition (and every terminal state)
//! with `tracing`.

use crate::latency::StageTimestamps;
use crate::state::{transition, Event, State, TransitionError};
use spreadforge_common::FeedTimestamp;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct TransitionRecord {
    pub from: State,
    pub event: Event,
    pub to: State,
    pub at: FeedTimestamp,
}

pub struct ExecutionMachine {
    pub id: Uuid,
    pub relationship_id: String,
    state: State,
    pub timestamps: StageTimestamps,
    history: Vec<TransitionRecord>,
}

impl ExecutionMachine {
    pub fn new(relationship_id: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            relationship_id: relationship_id.into(),
            state: State::Found,
            timestamps: StageTimestamps::default(),
            history: Vec::new(),
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn history(&self) -> &[TransitionRecord] {
        &self.history
    }

    /// Applies `event`, logging the transition with `tracing`. Returns the
    /// new state, or a `TransitionError` if `event` isn't legal from the
    /// current state - the machine's state is left unchanged on error, so a
    /// caller can safely retry with a different event.
    pub fn apply(&mut self, event: Event) -> Result<State, TransitionError> {
        let from = self.state;
        let to = transition(from, event.clone())?;
        let now = FeedTimestamp::now();

        if to.is_terminal() {
            tracing::info!(
                trade_id = %self.id,
                relationship_id = %self.relationship_id,
                from = ?from,
                event = ?event,
                to = ?to,
                terminal = true,
                end_to_end_latency_ms = ?self.timestamps.end_to_end_latency().map(|d| d.num_milliseconds()),
                "execution state machine reached terminal state"
            );
        } else {
            tracing::info!(
                trade_id = %self.id,
                relationship_id = %self.relationship_id,
                from = ?from,
                event = ?event,
                to = ?to,
                "execution state machine transition"
            );
        }

        self.history.push(TransitionRecord {
            from,
            event,
            to,
            at: now,
        });
        self.state = to;
        Ok(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Event::*;

    #[test]
    fn apply_advances_state_and_records_history() {
        let mut m = ExecutionMachine::new("rel_1");
        m.apply(BeginValidation).unwrap();
        m.apply(ValidationPassed).unwrap();
        assert_eq!(m.state(), State::Approve);
        assert_eq!(m.history().len(), 2);
        assert_eq!(m.history()[0].from, State::Found);
        assert_eq!(m.history()[1].to, State::Approve);
    }

    #[test]
    fn apply_leaves_state_unchanged_on_illegal_transition() {
        let mut m = ExecutionMachine::new("rel_1");
        let err = m.apply(RiskApproved).unwrap_err();
        assert_eq!(err.state, State::Found);
        assert_eq!(m.state(), State::Found);
        assert!(m.history().is_empty());
    }

    #[test]
    fn full_happy_path_records_every_stage() {
        let mut m = ExecutionMachine::new("rel_1");
        m.timestamps.record_feed_received(FeedTimestamp::now());
        m.timestamps.record_detected(FeedTimestamp::now());

        for event in [
            BeginValidation,
            ValidationPassed,
            RiskApproved,
            Leg1Filled,
            Leg2Filled,
            FinalizeRecorded,
        ] {
            m.apply(event).unwrap();
        }
        m.timestamps.record_completed(FeedTimestamp::now());

        assert_eq!(m.state(), State::Complete);
        assert!(m.state().is_terminal());
        assert_eq!(m.history().len(), 6);
        assert!(m.timestamps.end_to_end_latency().is_some());
    }

    #[test]
    fn unwind_path_is_fully_recorded_in_history() {
        let mut m = ExecutionMachine::new("rel_1");
        m.apply(BeginValidation).unwrap();
        m.apply(ValidationPassed).unwrap();
        m.apply(RiskApproved).unwrap();
        m.apply(Leg1PartiallyFilled {
            filled_bps_of_target: 5000,
        })
        .unwrap();
        assert_eq!(m.state(), State::Leg1PartialUnwind);
        m.apply(UnwindComplete).unwrap();
        assert_eq!(m.state(), State::Unwound);
        assert!(m.state().is_terminal());
        assert_eq!(m.history().len(), 5);
    }
}
