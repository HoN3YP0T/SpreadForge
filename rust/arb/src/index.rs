use crate::relationship::{Relationship, RelationshipConfig};
use spreadforge_common::TokenId;
use std::collections::HashMap;

/// Only TRADABLE relationships are indexed - arb detection must never
/// evaluate a NEEDS_REVIEW or REJECTED relationship, however profitable it
/// might look on paper.
#[derive(Debug)]
pub struct RelationshipIndex {
    config_version: String,
    relationships: Vec<Relationship>,
    by_token: HashMap<TokenId, Vec<usize>>,
}

impl RelationshipIndex {
    pub fn from_config(config: RelationshipConfig) -> Self {
        let relationships: Vec<Relationship> = config
            .relationships
            .into_iter()
            .filter(|r| r.is_tradable())
            .collect();

        let mut by_token: HashMap<TokenId, Vec<usize>> = HashMap::new();
        for (idx, rel) in relationships.iter().enumerate() {
            for leg in &rel.legs {
                by_token.entry(leg.token_id.clone()).or_default().push(idx);
            }
        }

        Self {
            config_version: config.version,
            relationships,
            by_token,
        }
    }

    pub fn config_version(&self) -> &str {
        &self.config_version
    }

    pub fn len(&self) -> usize {
        self.relationships.len()
    }

    pub fn is_empty(&self) -> bool {
        self.relationships.is_empty()
    }

    /// Only the relationships whose legs include `token_id` - this is what
    /// makes "recompute only relationships touching that token" possible on
    /// every book delta instead of rescanning the whole relationship set.
    pub fn relationships_for_token(
        &self,
        token_id: &TokenId,
    ) -> impl Iterator<Item = &Relationship> {
        self.by_token
            .get(token_id)
            .into_iter()
            .flatten()
            .map(move |&idx| &self.relationships[idx])
    }

    pub fn all(&self) -> impl Iterator<Item = &Relationship> {
        self.relationships.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relationship::{Leg, RelationshipStatus, RelationshipType};

    fn rel(id: &str, status: RelationshipStatus, token_ids: &[&str]) -> Relationship {
        Relationship {
            id: id.to_string(),
            kind: RelationshipType::YesNoComplement,
            status,
            legs: token_ids
                .iter()
                .map(|t| Leg {
                    token_id: TokenId::from(*t),
                    outcome: "YES".to_string(),
                    market_condition_id: spreadforge_common::ConditionId::from("0xabc"),
                    market_slug: None,
                })
                .collect(),
            settlement_value: "1.0".to_string(),
        }
    }

    #[test]
    fn excludes_non_tradable_relationships() {
        let config = RelationshipConfig {
            version: "v1".into(),
            relationships: vec![
                rel("r1", RelationshipStatus::Tradable, &["a", "b"]),
                rel("r2", RelationshipStatus::NeedsReview, &["c", "d"]),
                rel("r3", RelationshipStatus::Rejected, &["e", "f"]),
            ],
        };
        let index = RelationshipIndex::from_config(config);
        assert_eq!(index.len(), 1);
        assert_eq!(index.all().next().unwrap().id, "r1");
    }

    #[test]
    fn token_index_only_returns_relationships_containing_that_token() {
        let config = RelationshipConfig {
            version: "v1".into(),
            relationships: vec![
                rel("r1", RelationshipStatus::Tradable, &["a", "b"]),
                rel("r2", RelationshipStatus::Tradable, &["c", "d"]),
            ],
        };
        let index = RelationshipIndex::from_config(config);

        let touching_a: Vec<_> = index.relationships_for_token(&TokenId::from("a")).collect();
        assert_eq!(touching_a.len(), 1);
        assert_eq!(touching_a[0].id, "r1");

        let touching_c: Vec<_> = index.relationships_for_token(&TokenId::from("c")).collect();
        assert_eq!(touching_c.len(), 1);
        assert_eq!(touching_c[0].id, "r2");

        let touching_unknown: Vec<_> = index
            .relationships_for_token(&TokenId::from("zzz"))
            .collect();
        assert!(touching_unknown.is_empty());
    }

    #[test]
    fn a_token_shared_by_multiple_relationships_maps_to_all_of_them() {
        let config = RelationshipConfig {
            version: "v1".into(),
            relationships: vec![
                rel("r1", RelationshipStatus::Tradable, &["shared", "b"]),
                rel("r2", RelationshipStatus::Tradable, &["shared", "d"]),
            ],
        };
        let index = RelationshipIndex::from_config(config);
        let touching: Vec<_> = index
            .relationships_for_token(&TokenId::from("shared"))
            .collect();
        assert_eq!(touching.len(), 2);
    }
}
