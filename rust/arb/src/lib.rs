//! Relationship-aware arb detection. Consumes the versioned relationship
//! config written by the Python cold path (Phase 2) and the in-memory book
//! state from `spreadforge-book` (Phase 3). RAM-only, no I/O, no DB.

pub mod detect;
pub mod dispatch;
pub mod emit;
pub mod fees;
pub mod index;
pub mod params;
pub mod relationship;

pub use detect::{detect_relationship_opportunity, LegFill, Opportunity};
pub use dispatch::recompute_for_token;
pub use emit::{detect_relationship_opportunity_emit, recompute_for_token_emit};
pub use fees::FeeSchedule;
pub use index::RelationshipIndex;
pub use params::ArbParams;
pub use relationship::{Relationship, RelationshipConfig, RelationshipStatus, RelationshipType};
