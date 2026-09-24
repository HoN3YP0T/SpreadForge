//! dashboard-bridge: localhost-only Rust service that is the sole gateway
//! between the hot path's in-process event bus / account state and
//! everything outside it (dashboard-api, and the best-effort Postgres
//! audit writer in `audit.rs`). Exposes a WebSocket event relay and the
//! one validated, atomic command-application path
//! (`command::validate_and_apply`) - no other route or function in this
//! crate mutates account state.

pub mod audit;
pub mod command;
pub mod credentials;
pub mod persist;
pub mod reload;
pub mod server;
pub mod snapshot;
pub mod state;

pub use command::{validate_and_apply, CommandOutcome, DashboardCommand};
pub use credentials::apply_account_set_credentials;
pub use persist::spawn_trade_writer;
pub use reload::load_accounts_from_db;
pub use snapshot::{
    build_snapshot, build_system_status, AccountSnapshot, OrchestratorSnapshot, StateSnapshot,
    SystemStatus,
};
pub use state::{BridgeState, PlatformCeilings, StrategyThresholds, TradingStatus};
