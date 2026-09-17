//! Per-trade latency timestamps: feed, detection, risk-check, submit, ack,
//! fill for each leg, plus completion. Every stage is optional until
//! recorded (a trade that never reaches Leg2 simply has `None` there), but
//! nothing here silently overwrites an already-recorded timestamp - each
//! field is set exactly once, matching the state machine's own
//! one-way-forward-or-into-unwind shape.

use spreadforge_common::FeedTimestamp;

#[derive(Debug, Clone, Default)]
pub struct StageTimestamps {
    pub feed_received_at: Option<FeedTimestamp>,
    pub detected_at: Option<FeedTimestamp>,
    pub risk_checked_at: Option<FeedTimestamp>,
    pub leg1_submitted_at: Option<FeedTimestamp>,
    pub leg1_acked_at: Option<FeedTimestamp>,
    pub leg1_filled_at: Option<FeedTimestamp>,
    pub leg2_submitted_at: Option<FeedTimestamp>,
    pub leg2_acked_at: Option<FeedTimestamp>,
    pub leg2_filled_at: Option<FeedTimestamp>,
    pub completed_at: Option<FeedTimestamp>,
}

macro_rules! record_once {
    ($self:ident, $field:ident, $ts:expr) => {
        if $self.$field.is_none() {
            $self.$field = Some($ts);
        }
    };
}

impl StageTimestamps {
    pub fn record_feed_received(&mut self, ts: FeedTimestamp) {
        record_once!(self, feed_received_at, ts);
    }
    pub fn record_detected(&mut self, ts: FeedTimestamp) {
        record_once!(self, detected_at, ts);
    }
    pub fn record_risk_checked(&mut self, ts: FeedTimestamp) {
        record_once!(self, risk_checked_at, ts);
    }
    pub fn record_leg1_submitted(&mut self, ts: FeedTimestamp) {
        record_once!(self, leg1_submitted_at, ts);
    }
    pub fn record_leg1_acked(&mut self, ts: FeedTimestamp) {
        record_once!(self, leg1_acked_at, ts);
    }
    pub fn record_leg1_filled(&mut self, ts: FeedTimestamp) {
        record_once!(self, leg1_filled_at, ts);
    }
    pub fn record_leg2_submitted(&mut self, ts: FeedTimestamp) {
        record_once!(self, leg2_submitted_at, ts);
    }
    pub fn record_leg2_acked(&mut self, ts: FeedTimestamp) {
        record_once!(self, leg2_acked_at, ts);
    }
    pub fn record_leg2_filled(&mut self, ts: FeedTimestamp) {
        record_once!(self, leg2_filled_at, ts);
    }
    pub fn record_completed(&mut self, ts: FeedTimestamp) {
        record_once!(self, completed_at, ts);
    }

    /// Detection latency: how long between the triggering feed message and
    /// arb detection recomputing the opportunity.
    pub fn detection_latency(&self) -> Option<chrono::Duration> {
        Some(self.detected_at?.elapsed_since(self.feed_received_at?))
    }

    pub fn risk_check_latency(&self) -> Option<chrono::Duration> {
        Some(self.risk_checked_at?.elapsed_since(self.detected_at?))
    }

    pub fn leg1_ack_latency(&self) -> Option<chrono::Duration> {
        Some(self.leg1_acked_at?.elapsed_since(self.leg1_submitted_at?))
    }

    pub fn leg1_fill_latency(&self) -> Option<chrono::Duration> {
        Some(self.leg1_filled_at?.elapsed_since(self.leg1_submitted_at?))
    }

    pub fn leg2_fill_latency(&self) -> Option<chrono::Duration> {
        Some(self.leg2_filled_at?.elapsed_since(self.leg2_submitted_at?))
    }

    /// End-to-end: feed receipt to fully hedged/complete.
    pub fn end_to_end_latency(&self) -> Option<chrono::Duration> {
        Some(self.completed_at?.elapsed_since(self.feed_received_at?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use std::thread::sleep;
    use std::time::Duration as StdDuration;

    #[test]
    fn latencies_are_none_until_both_endpoints_recorded() {
        let mut ts = StageTimestamps::default();
        assert!(ts.detection_latency().is_none());
        ts.record_feed_received(FeedTimestamp::now());
        assert!(ts.detection_latency().is_none());
        ts.record_detected(FeedTimestamp::now());
        assert!(ts.detection_latency().is_some());
    }

    #[test]
    fn each_stage_is_recorded_exactly_once() {
        let mut ts = StageTimestamps::default();
        let first = FeedTimestamp::now();
        ts.record_feed_received(first);
        sleep(StdDuration::from_millis(2));
        let second = FeedTimestamp::now();
        ts.record_feed_received(second); // should be ignored
        assert_eq!(ts.feed_received_at, Some(first));
    }

    #[test]
    fn detection_latency_is_non_negative_for_forward_time() {
        let mut ts = StageTimestamps::default();
        ts.record_feed_received(FeedTimestamp::now());
        sleep(StdDuration::from_millis(2));
        ts.record_detected(FeedTimestamp::now());
        assert!(ts.detection_latency().unwrap() >= Duration::zero());
    }

    #[test]
    fn end_to_end_latency_spans_feed_to_completion() {
        let mut ts = StageTimestamps::default();
        ts.record_feed_received(FeedTimestamp::now());
        sleep(StdDuration::from_millis(2));
        ts.record_completed(FeedTimestamp::now());
        assert!(ts.end_to_end_latency().unwrap() > Duration::zero());
    }
}
