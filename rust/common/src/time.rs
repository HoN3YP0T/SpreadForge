use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Timestamp captured at the moment a feed message was received locally,
/// distinct from any exchange-reported timestamp in the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FeedTimestamp(DateTime<Utc>);

impl FeedTimestamp {
    pub fn now() -> Self {
        Self(Utc::now())
    }

    pub fn inner(self) -> DateTime<Utc> {
        self.0
    }

    pub fn elapsed_since(self, earlier: FeedTimestamp) -> chrono::Duration {
        self.0 - earlier.0
    }
}
