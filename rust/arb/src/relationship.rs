//! Mirrors the JSON schema written by the Python cold path
//! (python/spreadforge/validation/models.py + config_writer.py). Any field
//! not needed for detection is left undeclared and silently ignored by
//! serde rather than duplicated here.

use serde::Deserialize;
use spreadforge_common::{ConditionId, TokenId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RelationshipType {
    YesNoComplement,
    MultiOutcomeExhaustive,
    VerifiedEquivalent,
    VerifiedConditional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RelationshipStatus {
    Tradable,
    NeedsReview,
    Rejected,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Leg {
    pub token_id: TokenId,
    pub outcome: String,
    pub market_condition_id: ConditionId,
    #[serde(default)]
    pub market_slug: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Relationship {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: RelationshipType,
    pub status: RelationshipStatus,
    pub legs: Vec<Leg>,
    pub settlement_value: String,
}

impl Relationship {
    pub fn settlement_value_decimal(&self) -> Option<rust_decimal::Decimal> {
        self.settlement_value.parse().ok()
    }

    pub fn is_tradable(&self) -> bool {
        matches!(self.status, RelationshipStatus::Tradable)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RelationshipConfig {
    pub version: String,
    pub relationships: Vec<Relationship>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_python_written_config() {
        let json = r#"{
            "version": "20260101T000000Z-abc123",
            "generated_at": "2026-01-01T00:00:00Z",
            "relationships": [
                {
                    "id": "rel_abc",
                    "type": "YES_NO_COMPLEMENT",
                    "status": "TRADABLE",
                    "legs": [
                        {"token_id": "1111", "outcome": "YES", "market_condition_id": "0xabc"},
                        {"token_id": "2222", "outcome": "NO", "market_condition_id": "0xabc"}
                    ],
                    "settlement_value": "1.0",
                    "resolution_source": "some text",
                    "verification_notes": "structural",
                    "text_similarity_score": null,
                    "verified_at": "2026-01-01T00:00:00Z"
                },
                {
                    "id": "rel_needs_review",
                    "type": "VERIFIED_EQUIVALENT",
                    "status": "NEEDS_REVIEW",
                    "legs": [
                        {"token_id": "3333", "outcome": "YES", "market_condition_id": "0xdef"},
                        {"token_id": "4444", "outcome": "YES", "market_condition_id": "0xghi"}
                    ],
                    "settlement_value": "1.0",
                    "resolution_source": null,
                    "verification_notes": "candidate only",
                    "text_similarity_score": 0.7,
                    "verified_at": "2026-01-01T00:00:00Z"
                }
            ]
        }"#;
        let config: RelationshipConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.relationships.len(), 2);
        assert!(config.relationships[0].is_tradable());
        assert!(!config.relationships[1].is_tradable());
        assert_eq!(config.relationships[0].legs.len(), 2);
    }
}
