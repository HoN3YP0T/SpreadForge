//! Event-emitting wrapper around `ExecutionMachine::apply`. Calls the
//! unchanged `apply` method and only adds a `bus.publish(...)` based on
//! the state it observes before/after - `state.rs` (the pure transition
//! table) and `machine.rs`'s own `apply` logic are both untouched by the
//! dashboard extension.
//!
//! Fill events (with price/size) aren't published from here: the state
//! machine's `Leg1Filled`/`Leg2Filled` events carry no fill details by
//! design (see `state.rs`) - the natural place to publish
//! `spreadforge_events::Event::Fill` is wherever the caller receives an
//! `OrderOutcome::Filled` from the gateway, since that's where price/size
//! actually live. That's a plain `bus.publish(Event::Fill { .. })` call,
//! not a wrapper - nothing to add here for it.

use crate::machine::ExecutionMachine;
use crate::state::{Event as SmEvent, State, TransitionError};
use spreadforge_events::{AccountId, Event, EventBus};

pub fn apply_with_events(
    machine: &mut ExecutionMachine,
    event: SmEvent,
    account_id: AccountId,
    bus: &EventBus,
) -> Result<State, TransitionError> {
    let from = machine.state();
    let event_desc = format!("{event:?}");
    let result = machine.apply(event)?;

    bus.publish(Event::StateTransition {
        trade_id: machine.id,
        account_id,
        relationship_id: machine.relationship_id.clone(),
        from: format!("{from:?}"),
        to: format!("{result:?}"),
        event: event_desc,
        realized_pnl: None,
        at: spreadforge_common::FeedTimestamp::now().inner(),
    });

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Event::*;

    #[test]
    fn apply_with_events_advances_state_exactly_like_apply_and_publishes_a_transition() {
        let mut machine = ExecutionMachine::new("rel_1");
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let account_id = AccountId::new_v4();

        let result = apply_with_events(&mut machine, BeginValidation, account_id, &bus).unwrap();
        assert_eq!(result, State::Validate);
        assert_eq!(machine.state(), State::Validate);

        match rx.try_recv().unwrap() {
            Event::StateTransition {
                account_id: aid,
                from,
                to,
                ..
            } => {
                assert_eq!(aid, account_id);
                assert_eq!(from, "Found");
                assert_eq!(to, "Validate");
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn apply_with_events_does_not_publish_on_illegal_transition() {
        let mut machine = ExecutionMachine::new("rel_1");
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let result = apply_with_events(&mut machine, RiskApproved, AccountId::new_v4(), &bus);
        assert!(result.is_err());
        assert_eq!(machine.state(), State::Found); // unchanged, same as bare apply()
        assert!(rx.try_recv().is_err()); // no event for a rejected transition attempt
    }

    #[test]
    fn full_happy_path_publishes_one_transition_event_per_step() {
        let mut machine = ExecutionMachine::new("rel_1");
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let account_id = AccountId::new_v4();

        for event in [
            BeginValidation,
            ValidationPassed,
            RiskApproved,
            Leg1Filled,
            Leg2Filled,
            FinalizeRecorded,
        ] {
            apply_with_events(&mut machine, event, account_id, &bus).unwrap();
        }
        assert_eq!(machine.state(), State::Complete);

        let mut count = 0;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 6);
    }
}
