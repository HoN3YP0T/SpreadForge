//! Risk module: hard pre-trade checks (never post-hoc alerts) and a
//! multi-level kill switch. RAM-only, no I/O, no DB.

pub mod checks;
pub mod kill_switch;
pub mod limits;
pub mod live_gate;
pub mod sizing;
pub mod state;

pub use checks::{pre_trade_check, RiskRejection, TradeRequest};
pub use kill_switch::{KillSwitch, KillSwitchTrigger, Scope};
pub use limits::RiskLimits;
pub use live_gate::{
    gate_startup, sign_risk_limits, verify_signed_risk_limits, SignedRiskLimits, StartupError,
};
pub use sizing::position_size;
pub use state::RiskState;
