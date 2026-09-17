//! Shared types used across the SpreadForge hot-path crates.
//! Everything here is RAM-only: no I/O, no DB, no network.

pub mod ids;
pub mod mode;
pub mod money;
pub mod time;

pub use ids::{ConditionId, MarketId, RelationshipId, TokenId};
pub use mode::Mode;
pub use money::{Price, Size};
pub use time::FeedTimestamp;

/// Side of a CLOB order (buy = bid, sell = ask).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn opposite(self) -> Side {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SpreadForgeError {
    #[error("invalid price: {0}")]
    InvalidPrice(String),
    #[error("invalid size: {0}")]
    InvalidSize(String),
    #[error("insufficient depth to fill requested size")]
    InsufficientDepth,
    #[error("sequence gap detected: expected {expected}, got {got}")]
    SequenceGap { expected: u64, got: u64 },
    #[error("stale book: no update in {0:?}")]
    StaleBook(std::time::Duration),
    #[error("feed I/O error: {0}")]
    FeedIo(String),
    #[error("risk check failed: {0}")]
    RiskRejected(String),
    #[error("kill switch tripped: {0}")]
    KillSwitchTripped(String),
}

pub type Result<T> = std::result::Result<T, SpreadForgeError>;
