use serde::{Deserialize, Serialize};

/// Operating mode, selected by explicit config flag (never inferred).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Mode {
    /// Cold-path only: pull markets, classify relationships. No book/feed/execution.
    Discovery,
    /// Hot-path feed + arb detection running, opportunities logged, nothing submitted.
    Monitor,
    /// Full state machine runs against simulated fills, no exchange orders placed.
    Paper,
    /// Full state machine runs, real orders would be submitted but are instead
    /// dry-run validated against the live exchange (e.g. via order-check endpoints)
    /// without resting on the book.
    Shadow,
    /// Real orders placed against the live Polymarket CLOB with real funds.
    Live,
}

impl Mode {
    pub fn is_live(self) -> bool {
        matches!(self, Mode::Live)
    }

    pub fn places_real_orders(self) -> bool {
        matches!(self, Mode::Live)
    }
}
