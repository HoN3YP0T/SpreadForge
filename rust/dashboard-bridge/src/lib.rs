//! dashboard-bridge: localhost-only Rust service that is the sole gateway
//! between the hot path's in-process event bus / account state and
//! everything outside it (dashboard-api, and the best-effort Postgres
//! audit writer in `audit.rs`). Exposes a WebSocket event relay and the
//! one validated, atomic command-application path
//! (`command::validate_and_apply`) - no other route or function in this
//! crate mutates account state.

pub mod audit;
pub mod command;
pub mod server;
pub mod snapshot;
pub mod state;

pub use command::{validate_and_apply, CommandOutcome, DashboardCommand};
pub use snapshot::{build_snapshot, AccountSnapshot, OrchestratorSnapshot, StateSnapshot};
pub use state::{BridgeState, PlatformCeilings, StrategyThresholds, TradingStatus};
