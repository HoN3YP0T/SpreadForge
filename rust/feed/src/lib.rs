//! Feed: persistent WebSocket client + REST snapshot bootstrap/resync for
//! the Polymarket CLOB market channel, feeding an in-memory `BookStore`
//! (from `spreadforge-book`). RAM-only downstream of the raw network I/O.

pub mod backoff;
pub mod convert;
pub mod rest;
pub mod wire;
pub mod ws;

pub use rest::RestSnapshotClient;
pub use ws::{FeedEngine, FeedEngineConfig, FeedEvent, FeedEventKind};
