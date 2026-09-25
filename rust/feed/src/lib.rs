//! Feed: persistent WebSocket client + REST snapshot bootstrap/resync for
//! the Polymarket CLOB market channel, feeding an in-memory `BookStore`
//! (from `spreadforge-book`). RAM-only downstream of the raw network I/O.

pub mod backoff;
pub mod convert;
pub mod rest;
pub mod status;
pub mod wire;
pub mod ws;

pub use rest::RestSnapshotClient;
pub use status::{FeedStatus, FeedStatusSnapshot, FEED_SILENCE_LIMIT_MS};
pub use ws::{
    apply_book_event, apply_snapshot_summary, book_matches_reported_top, parse_message_envelope,
    try_parse_message_envelope, FeedEngine, FeedEngineConfig, FeedEvent, FeedEventKind,
    LevelRemovalSink,
};
