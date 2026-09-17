//! Multi-level kill switch: a token-scoped trip blocks new LEG1 entries for
//! relationships touching that token only; a global trip blocks all new
//! LEG1 entries system-wide. Either level requires an explicit, logged
//! manual reset - nothing in this module clears a trip on its own (no
//! timeout, no auto-retry-then-clear).

use serde::{Deserialize, Serialize};
use spreadforge_common::{FeedTimestamp, TokenId};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KillSwitchTrigger {
    StaleBook { token_id: TokenId, age_ms: i64 },
    SequenceDesync { token_id: TokenId, detail: String },
    ApiFailure { context: String },
    ReconciliationMismatch { detail: String },
    AbnormalLatency { stage: String, latency_ms: i64 },
}

impl KillSwitchTrigger {
    /// Default scope for each trigger kind. Stale-book and sequence-desync
    /// are inherently about one token's feed, so they scope to it; the
    /// rest indicate a system-wide problem (API/exchange connectivity,
    /// reconciliation truth mismatch, latency blowing through budget) and
    /// scope globally. Callers may still call `trip_global` directly for
    /// any trigger if they decide a token-scoped issue has become systemic
    /// (e.g. many tokens stale at once).
    pub fn default_scope(&self) -> Scope {
        match self {
            KillSwitchTrigger::StaleBook { token_id, .. } => Scope::Token(token_id.clone()),
            KillSwitchTrigger::SequenceDesync { token_id, .. } => Scope::Token(token_id.clone()),
            KillSwitchTrigger::ApiFailure { .. } => Scope::Global,
            KillSwitchTrigger::ReconciliationMismatch { .. } => Scope::Global,
            KillSwitchTrigger::AbnormalLatency { .. } => Scope::Global,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Token(TokenId),
    Global,
}

#[derive(Debug, Clone)]
struct Trip {
    trigger: KillSwitchTrigger,
    tripped_at: FeedTimestamp,
}

#[derive(Debug, Default)]
pub struct KillSwitch {
    global: Option<Trip>,
    per_token: HashMap<TokenId, Trip>,
}

impl KillSwitch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trip(&mut self, trigger: KillSwitchTrigger, at: FeedTimestamp) {
        match trigger.default_scope() {
            Scope::Global => self.trip_global(trigger, at),
            Scope::Token(token_id) => self.trip_token(token_id, trigger, at),
        }
    }

    pub fn trip_global(&mut self, trigger: KillSwitchTrigger, at: FeedTimestamp) {
        tracing::error!(trigger = ?trigger, "GLOBAL kill switch tripped - blocking all new LEG1 entries");
        self.global = Some(Trip {
            trigger,
            tripped_at: at,
        });
    }

    pub fn trip_token(&mut self, token_id: TokenId, trigger: KillSwitchTrigger, at: FeedTimestamp) {
        tracing::warn!(token_id = %token_id, trigger = ?trigger, "token-scoped kill switch tripped");
        self.per_token.insert(
            token_id,
            Trip {
                trigger,
                tripped_at: at,
            },
        );
    }

    /// True if a new LEG1 entry for a trade touching `token_id` must be
    /// blocked right now.
    pub fn blocks_leg1(&self, token_id: &TokenId) -> bool {
        self.global.is_some() || self.per_token.contains_key(token_id)
    }

    pub fn is_globally_tripped(&self) -> bool {
        self.global.is_some()
    }

    pub fn is_token_tripped(&self, token_id: &TokenId) -> bool {
        self.per_token.contains_key(token_id)
    }

    /// The trigger and time of the current global trip, if any - for
    /// status reporting/logging.
    pub fn global_trip(&self) -> Option<(&KillSwitchTrigger, FeedTimestamp)> {
        self.global.as_ref().map(|t| (&t.trigger, t.tripped_at))
    }

    pub fn token_trip(&self, token_id: &TokenId) -> Option<(&KillSwitchTrigger, FeedTimestamp)> {
        self.per_token
            .get(token_id)
            .map(|t| (&t.trigger, t.tripped_at))
    }

    /// Explicit manual reset of the global trip. Requires an identified
    /// operator and reason so the reset itself is auditable.
    pub fn reset_global(&mut self, operator: &str, reason: &str) {
        tracing::warn!(operator, reason, "GLOBAL kill switch manually reset");
        self.global = None;
    }

    pub fn reset_token(&mut self, token_id: &TokenId, operator: &str, reason: &str) {
        tracing::warn!(operator, reason, token_id = %token_id, "token-scoped kill switch manually reset");
        self.per_token.remove(token_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(s: &str) -> TokenId {
        TokenId::from(s)
    }

    #[test]
    fn stale_book_trips_only_that_token_by_default() {
        let mut ks = KillSwitch::new();
        ks.trip(
            KillSwitchTrigger::StaleBook {
                token_id: tok("a"),
                age_ms: 5000,
            },
            FeedTimestamp::now(),
        );
        assert!(ks.blocks_leg1(&tok("a")));
        assert!(!ks.blocks_leg1(&tok("b")));
        assert!(!ks.is_globally_tripped());
    }

    #[test]
    fn api_failure_trips_globally_and_blocks_every_token() {
        let mut ks = KillSwitch::new();
        ks.trip(
            KillSwitchTrigger::ApiFailure {
                context: "REST 500".into(),
            },
            FeedTimestamp::now(),
        );
        assert!(ks.blocks_leg1(&tok("a")));
        assert!(ks.blocks_leg1(&tok("anything")));
        assert!(ks.is_globally_tripped());
    }

    #[test]
    fn reconciliation_mismatch_trips_globally() {
        let mut ks = KillSwitch::new();
        ks.trip(
            KillSwitchTrigger::ReconciliationMismatch {
                detail: "position mismatch on 0xabc".into(),
            },
            FeedTimestamp::now(),
        );
        assert!(ks.is_globally_tripped());
    }

    #[test]
    fn abnormal_latency_trips_globally() {
        let mut ks = KillSwitch::new();
        ks.trip(
            KillSwitchTrigger::AbnormalLatency {
                stage: "leg1_submit".into(),
                latency_ms: 5000,
            },
            FeedTimestamp::now(),
        );
        assert!(ks.is_globally_tripped());
    }

    #[test]
    fn sequence_desync_trips_only_that_token() {
        let mut ks = KillSwitch::new();
        ks.trip(
            KillSwitchTrigger::SequenceDesync {
                token_id: tok("a"),
                detail: "hash mismatch after resync".into(),
            },
            FeedTimestamp::now(),
        );
        assert!(ks.is_token_tripped(&tok("a")));
        assert!(!ks.is_globally_tripped());
    }

    #[test]
    fn trip_does_not_clear_itself_only_explicit_reset_does() {
        let mut ks = KillSwitch::new();
        ks.trip_global(
            KillSwitchTrigger::ApiFailure {
                context: "x".into(),
            },
            FeedTimestamp::now(),
        );
        assert!(ks.is_globally_tripped());
        // nothing but an explicit reset clears it:
        assert!(ks.is_globally_tripped());
        ks.reset_global(
            "ops@example.com",
            "confirmed API recovered, manual review done",
        );
        assert!(!ks.is_globally_tripped());
    }

    #[test]
    fn token_reset_does_not_affect_global_or_other_tokens() {
        let mut ks = KillSwitch::new();
        ks.trip_token(
            tok("a"),
            KillSwitchTrigger::StaleBook {
                token_id: tok("a"),
                age_ms: 1,
            },
            FeedTimestamp::now(),
        );
        ks.trip_token(
            tok("b"),
            KillSwitchTrigger::StaleBook {
                token_id: tok("b"),
                age_ms: 1,
            },
            FeedTimestamp::now(),
        );
        ks.reset_token(&tok("a"), "ops", "resynced");
        assert!(!ks.blocks_leg1(&tok("a")));
        assert!(ks.blocks_leg1(&tok("b")));
    }
}
