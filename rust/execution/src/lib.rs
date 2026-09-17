//! Execution state machine: FOUND -> VALIDATE -> APPROVE -> LEG1 -> LEG2 ->
//! HEDGED -> COMPLETE, with an explicit, tested transition for every
//! partial-fill/reject/timeout/disappearing-liquidity failure mode. See
//! `state.rs` for the full transition table and its rationale.

pub mod emit;
pub mod gateway;
pub mod latency;
pub mod machine;
pub mod state;

pub use emit::apply_with_events;
pub use gateway::{OrderGateway, OrderOutcome, OrderRequest, OrderType, PaperGateway};
pub use latency::StageTimestamps;
pub use machine::{ExecutionMachine, TransitionRecord};
pub use state::{transition, Event, State, TransitionError};
