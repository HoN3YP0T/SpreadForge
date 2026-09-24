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

/// Per-leg provenance of a detected opportunity: exactly which book level
/// data the edge was computed from, so a dashboard can show *why* an
/// opportunity was reported instead of a bare number.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpportunityLegDetail {
    pub token_id: TokenId,
    pub outcome: String,
    pub market_slug: Option<String>,
    /// Depth-walked average fill price for `size` shares.
    pub avg_price: String,
    /// Best ask at detection time (the first level walked).
    pub best_ask: Option<String>,
    pub size: String,
    pub cost: String,
    pub fee: String,
    pub fee_rate_bps: u32,
    /// Local age of this leg's book when the opportunity was evaluated.
    pub book_age_ms: i64,
}

/// The full cost breakdown behind an `OpportunityFound`'s `net_edge`:
/// `net_edge = settlement_value_total - total_cost - fees - slippage_buffer
/// - safety_buffer`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpportunityDetail {
    pub config_version: String,
    pub relationship_type: String,
    pub settlement_value_total: String,
    pub total_cost: String,
    pub fees: String,
    pub slippage_buffer: String,
    pub safety_buffer: String,
    pub gross_edge: String,
    pub legs: Vec<OpportunityLegDetail>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    BookUpdate {
        token_id: TokenId,
        best_bid: Option<String>,
        best_ask: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        best_bid_size: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        best_ask_size: Option<String>,
        at: DateTime<Utc>,
    },
    OpportunityFound {
        opportunity_id: String,
        relationship_id: String,
        account_id: Option<AccountId>,
        probe_size: String,
        net_edge: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<OpportunityDetail>,
        at: DateTime<Utc>,
    },
    OpportunityRejected {
        relationship_id: String,
        reason: String,
        /// Which gate rejected it: `"data"` (stale/crossed/unhealthy
        /// feed), `"strategy"` (a threshold like participation or order
        /// size), `"capacity"` (no eligible account / insufficient cash),
        /// `"risk"` (the account's pre-trade risk check), or `"execution"`
        /// (leg1 could not fill).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<AccountId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        net_edge: Option<String>,
        at: DateTime<Utc>,
    },
    StateTransition {
        trade_id: Uuid,
        account_id: AccountId,
        relationship_id: String,
        from: String,
        to: String,
        event: String,
        /// Set on terminal transitions of a trade that took on exposure.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        realized_pnl: Option<String>,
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
        /// Modeled taker fee charged on this fill (USDC).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fee: Option<String>,
        /// `price * size` actually paid (buy) or received (sell), before fee.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notional: Option<String>,
        /// True for simulated (PAPER) fills - never a real exchange fill.
        #[serde(default)]
        simulated: bool,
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
    /// Periodic heartbeat carrying live system health (feed connection,
    /// orchestrator counters, trading status, persistence) - pushed on the
    /// same stream as every other event so a dashboard never needs to poll
    /// for it, and can treat its absence as "the stream itself is stale".
    /// `status` is the same JSON object `GET /state` returns as `system`.
    SystemStatus {
        status: serde_json::Value,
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
            | Event::ReconciliationResult { at, .. }
            | Event::SystemStatus { at, .. } => *at,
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
            fee: None,
            notional: None,
            simulated: true,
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
            detail: None,
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(event.at(), back.at());
    }

    #[test]
    fn events_without_the_newer_optional_fields_still_deserialize() {
        // The shape every consumer saw before the optional provenance
        // fields existed must keep parsing.
        let json = r#"{"type":"Fill","trade_id":"00000000-0000-0000-0000-000000000001",
            "account_id":"00000000-0000-0000-0000-000000000002","token_id":"t","side":"BUY",
            "price":"0.4","size":"1","leg":1,"at":"2026-01-01T00:00:00Z"}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert!(matches!(
            event,
            Event::Fill {
                fee: None,
                simulated: false,
                ..
            }
        ));
    }
}
