//! The typed events published onto the bus. Field types are deliberately
//! simple/serializable (strings for decimals, following the same
//! Rust<->Python wire convention already used for the relationship config
//! and parameter files) rather than importing arb/execution/risk's own
//! rich types - this is a stable, independent wire format, not a mirror of
//! internal representations that would couple the bus to internal
//! refactors.

use crate::account_id::AccountId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use spreadforge_common::TokenId;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    BookUpdate {
        token_id: TokenId,
        best_bid: Option<String>,
        best_ask: Option<String>,
        at: DateTime<Utc>,
    },
    OpportunityFound {
        opportunity_id: String,
        relationship_id: String,
        account_id: Option<AccountId>,
        probe_size: String,
        net_edge: String,
        at: DateTime<Utc>,
    },
    OpportunityRejected {
        relationship_id: String,
        reason: String,
        at: DateTime<Utc>,
    },
    StateTransition {
        trade_id: Uuid,
        account_id: AccountId,
        relationship_id: String,
        from: String,
        to: String,
        event: String,
        at: DateTime<Utc>,
    },
    Fill {
        trade_id: Uuid,
        account_id: AccountId,
        token_id: TokenId,
        side: String,
        price: String,
        size: String,
        leg: u8,
        at: DateTime<Utc>,
    },
    RiskCheck {
        account_id: AccountId,
        relationship_id: String,
        passed: bool,
        reason: Option<String>,
        at: DateTime<Utc>,
    },
    KillSwitchTriggered {
        account_id: Option<AccountId>,
        token_id: Option<TokenId>,
        trigger: String,
        scope: String,
        at: DateTime<Utc>,
    },
    KillSwitchReset {
        account_id: Option<AccountId>,
        token_id: Option<TokenId>,
        operator: String,
        reason: String,
        at: DateTime<Utc>,
    },
    ReconciliationResult {
        account_id: AccountId,
        corrections: usize,
        clean: bool,
        at: DateTime<Utc>,
    },
}

impl Event {
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Event::BookUpdate { at, .. }
            | Event::OpportunityFound { at, .. }
            | Event::OpportunityRejected { at, .. }
            | Event::StateTransition { at, .. }
            | Event::Fill { at, .. }
            | Event::RiskCheck { at, .. }
            | Event::KillSwitchTriggered { at, .. }
            | Event::KillSwitchReset { at, .. }
            | Event::ReconciliationResult { at, .. } => *at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_a_type_tag_for_frontend_discrimination() {
        let event = Event::Fill {
            trade_id: Uuid::new_v4(),
            account_id: Uuid::new_v4(),
            token_id: TokenId::from("tok"),
            side: "BUY".into(),
            price: "0.45".into(),
            size: "10".into(),
            leg: 1,
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"Fill\""));
    }

    #[test]
    fn round_trips_through_json() {
        let event = Event::OpportunityFound {
            opportunity_id: "opp_1".into(),
            relationship_id: "rel_1".into(),
            account_id: Some(Uuid::new_v4()),
            probe_size: "10".into(),
            net_edge: "0.5".into(),
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(event.at(), back.at());
    }
}
