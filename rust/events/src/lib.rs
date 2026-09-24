//! Typed event bus: the *only* channel between the hot path (feed, book,
//! arb, execution, risk, recon) and everything downstream of it (the
//! dashboard bridge, a Postgres writer). Publishing is synchronous,
//! non-blocking, and infallible from the caller's perspective - the hot
//! path must never stall, retry, or fail because nobody happens to be
//! listening. `tokio::sync::broadcast` (already part of the `tokio`
//! dependency's "full" feature - no new crate needed) is the underlying
//! transport; wrapping it here keeps every publisher and subscriber
//! talking the same typed `Event`, and keeps `broadcast` itself out of
//! arb/execution/risk's own signatures.

pub mod account_id;
pub mod event;

pub use account_id::AccountId;
pub use event::{Event, OpportunityDetail, OpportunityLegDetail};

use tokio::sync::broadcast;

/// Bounded ring buffer of recent events. A slow/absent subscriber never
/// blocks a publisher - if a receiver falls behind, `broadcast` reports a
/// `Lagged` error on its next `recv()` (the caller can log and resync) but
/// publishers are never affected.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Event>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Best-effort, non-blocking publish. A `SendError` only means "zero
    /// subscribers right now," which is a normal, silent no-op here - the
    /// hot path's decision logic never depends on whether anyone's
    /// watching.
    pub fn publish(&self, event: Event) {
        let _ = self.tx.send(event);
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(4096)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;

    #[tokio::test]
    async fn publish_with_no_subscribers_does_not_panic_or_block() {
        let bus = EventBus::default();
        bus.publish(Event::KillSwitchTriggered {
            account_id: None,
            token_id: None,
            trigger: "test".into(),
            scope: "global".into(),
            at: chrono::Utc::now(),
        });
        // No assertion needed beyond "this returned" - the point is that a
        // publish with nobody listening is a harmless no-op, not a panic
        // or a hang.
    }

    #[tokio::test]
    async fn a_subscriber_receives_a_published_event() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        bus.publish(Event::KillSwitchTriggered {
            account_id: None,
            token_id: None,
            trigger: "stale_book".into(),
            scope: "token".into(),
            at: chrono::Utc::now(),
        });
        let received = rx.recv().await.unwrap();
        assert!(matches!(received, Event::KillSwitchTriggered { .. }));
    }

    #[tokio::test]
    async fn multiple_subscribers_each_get_their_own_copy() {
        let bus = EventBus::default();
        let mut rx1 = bus.subscribe();
        let mut rx2 = bus.subscribe();
        bus.publish(Event::ReconciliationResult {
            account_id: uuid::Uuid::new_v4(),
            corrections: 0,
            clean: true,
            at: chrono::Utc::now(),
        });
        assert!(rx1.recv().await.is_ok());
        assert!(rx2.recv().await.is_ok());
    }

    #[test]
    fn subscriber_count_reflects_active_subscriptions() {
        let bus = EventBus::default();
        assert_eq!(bus.subscriber_count(), 0);
        let _rx = bus.subscribe();
        assert_eq!(bus.subscriber_count(), 1);
    }
}
