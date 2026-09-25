//! Live health of the market-data feed, shared (via `Arc`) between the
//! `FeedEngine` that updates it and anything that needs to know whether the
//! book it's about to trade against can be trusted - the orchestrator's
//! pre-trade data gate, and `dashboard-bridge`'s status reporting.
//!
//! Every field is a plain atomic (or a small mutex for the last error
//! string), so updating it from the feed's hot path never blocks on a
//! reader. Timestamps are unix milliseconds, `0` meaning "never".

use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

const NO_LATENCY: i64 = i64::MIN;

#[derive(Debug)]
pub struct FeedStatus {
    connected: AtomicBool,
    connected_since_ms: AtomicI64,
    /// Any frame from the exchange, including `PONG` replies to our pings -
    /// the liveness signal for the connection itself.
    last_message_ms: AtomicI64,
    /// Last applied market-data message (book snapshot or price change).
    last_market_data_ms: AtomicI64,
    /// Most recent observed exchange-timestamp -> local-receipt delay.
    /// Signed: a negative value means the exchange clock is ahead of ours
    /// (clock skew), which is itself worth seeing. `NO_LATENCY` = never set.
    last_exchange_latency_ms: AtomicI64,
    messages_received: AtomicU64,
    parse_errors: AtomicU64,
    reconnects: AtomicU64,
    resyncs_ok: AtomicU64,
    resync_failures: AtomicU64,
    last_resync_ok_ms: AtomicI64,
    /// Books found inconsistent with the exchange-reported best bid/ask
    /// after applying a `price_change` - each one triggers a REST resync.
    desyncs_detected: AtomicU64,
    subscribed_tokens: AtomicU64,
    last_error: Mutex<Option<String>>,
}

/// Serializable point-in-time copy of `FeedStatus`, plus derived ages so a
/// consumer never has to guess what "stale" means.
#[derive(Debug, Clone, Serialize)]
pub struct FeedStatusSnapshot {
    pub connected: bool,
    pub connected_since_ms: Option<i64>,
    pub last_message_ms: Option<i64>,
    pub last_message_age_ms: Option<i64>,
    pub last_market_data_ms: Option<i64>,
    pub last_market_data_age_ms: Option<i64>,
    pub last_exchange_latency_ms: Option<i64>,
    pub messages_received: u64,
    pub parse_errors: u64,
    pub reconnects: u64,
    pub resyncs_ok: u64,
    pub resync_failures: u64,
    pub last_resync_ok_ms: Option<i64>,
    pub desyncs_detected: u64,
    pub subscribed_tokens: u64,
    pub last_error: Option<String>,
    /// `connected` and a frame received within `FEED_SILENCE_LIMIT_MS` -
    /// the same rule `FeedStatus::is_healthy` applies.
    pub healthy: bool,
}

/// With a 10s client ping cadence and the server answering every ping, a
/// healthy connection never goes this long without a frame.
pub const FEED_SILENCE_LIMIT_MS: i64 = 30_000;

fn opt(ms: i64) -> Option<i64> {
    (ms > 0).then_some(ms)
}

impl Default for FeedStatus {
    fn default() -> Self {
        Self {
            connected: AtomicBool::new(false),
            connected_since_ms: AtomicI64::new(0),
            last_message_ms: AtomicI64::new(0),
            last_market_data_ms: AtomicI64::new(0),
            last_exchange_latency_ms: AtomicI64::new(NO_LATENCY),
            messages_received: AtomicU64::new(0),
            parse_errors: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            resyncs_ok: AtomicU64::new(0),
            resync_failures: AtomicU64::new(0),
            last_resync_ok_ms: AtomicI64::new(0),
            desyncs_detected: AtomicU64::new(0),
            subscribed_tokens: AtomicU64::new(0),
            last_error: Mutex::new(None),
        }
    }
}

impl FeedStatus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// Connected, and the connection has produced a frame recently enough
    /// that its books can be trusted to reflect current exchange state.
    pub fn is_healthy(&self, now_ms: i64) -> bool {
        self.is_connected() && {
            let last = self.last_message_ms.load(Ordering::Relaxed);
            last > 0 && now_ms - last <= FEED_SILENCE_LIMIT_MS
        }
    }

    pub fn connected_since_ms(&self) -> Option<i64> {
        opt(self.connected_since_ms.load(Ordering::Relaxed))
    }

    pub fn set_subscribed_tokens(&self, n: usize) {
        self.subscribed_tokens.store(n as u64, Ordering::Relaxed);
    }

    pub fn mark_connected(&self) {
        let now = now_ms();
        self.connected_since_ms.store(now, Ordering::Relaxed);
        self.last_message_ms.store(now, Ordering::Relaxed);
        self.connected.store(true, Ordering::SeqCst);
    }

    pub fn mark_disconnected(&self, error: Option<String>) {
        self.connected.store(false, Ordering::SeqCst);
        if let Some(e) = error {
            self.set_error(e);
        }
    }

    pub fn mark_reconnect(&self) {
        self.reconnects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn mark_message(&self) {
        self.last_message_ms.store(now_ms(), Ordering::Relaxed);
        self.messages_received.fetch_add(1, Ordering::Relaxed);
    }

    pub fn mark_market_data(&self, exchange_ts_ms: Option<i64>) {
        let now = now_ms();
        self.last_market_data_ms.store(now, Ordering::Relaxed);
        if let Some(ts) = exchange_ts_ms {
            self.last_exchange_latency_ms
                .store(now - ts, Ordering::Relaxed);
        }
    }

    pub fn mark_parse_error(&self) {
        self.parse_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn mark_resync_ok(&self) {
        self.resyncs_ok.fetch_add(1, Ordering::Relaxed);
        self.last_resync_ok_ms.store(now_ms(), Ordering::Relaxed);
    }

    pub fn mark_resync_failure(&self, error: String) {
        self.resync_failures.fetch_add(1, Ordering::Relaxed);
        self.set_error(error);
    }

    pub fn mark_desync(&self) {
        self.desyncs_detected.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_error(&self, error: String) {
        *self.last_error.lock().unwrap() = Some(error);
    }

    pub fn snapshot(&self) -> FeedStatusSnapshot {
        let now = now_ms();
        let last_message = opt(self.last_message_ms.load(Ordering::Relaxed));
        let last_market_data = opt(self.last_market_data_ms.load(Ordering::Relaxed));
        FeedStatusSnapshot {
            connected: self.is_connected(),
            connected_since_ms: self.connected_since_ms(),
            last_message_ms: last_message,
            last_message_age_ms: last_message.map(|t| now - t),
            last_market_data_ms: last_market_data,
            last_market_data_age_ms: last_market_data.map(|t| now - t),
            last_exchange_latency_ms: match self.last_exchange_latency_ms.load(Ordering::Relaxed) {
                NO_LATENCY => None,
                v => Some(v),
            },
            messages_received: self.messages_received.load(Ordering::Relaxed),
            parse_errors: self.parse_errors.load(Ordering::Relaxed),
            reconnects: self.reconnects.load(Ordering::Relaxed),
            resyncs_ok: self.resyncs_ok.load(Ordering::Relaxed),
            resync_failures: self.resync_failures.load(Ordering::Relaxed),
            last_resync_ok_ms: opt(self.last_resync_ok_ms.load(Ordering::Relaxed)),
            desyncs_detected: self.desyncs_detected.load(Ordering::Relaxed),
            subscribed_tokens: self.subscribed_tokens.load(Ordering::Relaxed),
            last_error: self.last_error.lock().unwrap().clone(),
            healthy: self.is_healthy(now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_status_is_not_healthy() {
        let s = FeedStatus::new();
        assert!(!s.is_healthy(now_ms()));
        let snap = s.snapshot();
        assert!(!snap.healthy);
        assert_eq!(snap.last_message_ms, None);
    }

    #[test]
    fn connected_with_a_recent_frame_is_healthy_until_silence_exceeds_the_limit() {
        let s = FeedStatus::new();
        s.mark_connected();
        s.mark_message();
        let now = now_ms();
        assert!(s.is_healthy(now));
        assert!(!s.is_healthy(now + FEED_SILENCE_LIMIT_MS + 1));
    }

    #[test]
    fn exchange_latency_is_reported_even_when_the_exchange_clock_is_ahead() {
        let s = FeedStatus::new();
        assert_eq!(s.snapshot().last_exchange_latency_ms, None);
        s.mark_market_data(Some(now_ms() + 5_000));
        let latency = s.snapshot().last_exchange_latency_ms.unwrap();
        assert!(latency < 0, "clock skew must be visible, got {latency}");
    }

    #[test]
    fn disconnect_is_unhealthy_and_records_the_error() {
        let s = FeedStatus::new();
        s.mark_connected();
        s.mark_disconnected(Some("read: reset".into()));
        assert!(!s.is_healthy(now_ms()));
        assert_eq!(s.snapshot().last_error.as_deref(), Some("read: reset"));
    }
}
