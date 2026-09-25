"""Relationship model: the unit of output consumed by the Rust arb detector.

A relationship is a set of legs (tokens) whose prices are logically linked by
a settlement identity (e.g. YES + NO = 1, or exactly one of N outcomes = 1).
It only becomes TRADABLE after resolution-rule verification; text similarity
alone can only ever produce NEEDS_REVIEW.
"""

from __future__ import annotations

import enum
from datetime import datetime, timezone

from pydantic import BaseModel, Field


class RelationshipType(str, enum.Enum):
    YES_NO_COMPLEMENT = "YES_NO_COMPLEMENT"
    MULTI_OUTCOME_EXHAUSTIVE = "MULTI_OUTCOME_EXHAUSTIVE"
    VERIFIED_EQUIVALENT = "VERIFIED_EQUIVALENT"
    VERIFIED_CONDITIONAL = "VERIFIED_CONDITIONAL"


class RelationshipStatus(str, enum.Enum):
    TRADABLE = "TRADABLE"
    NEEDS_REVIEW = "NEEDS_REVIEW"
    REJECTED = "REJECTED"


class Leg(BaseModel):
    token_id: str
    outcome: str
    market_condition_id: str
    market_slug: str | None = None
    # The market's own taker fee rate in bps as reported by Gamma, or None
    # when it couldn't be determined (the hot path then assumes its
    # conservative default rather than zero).
    fee_rate_bps: int | None = None


class Relationship(BaseModel):
    id: str
    type: RelationshipType
    status: RelationshipStatus
    legs: list[Leg]
    # Settlement value: sum of leg prices at resolution (1.0 for both
    # YES/NO complement and multi-outcome exhaustive sets on Polymarket).
    settlement_value: str = "1.0"
    resolution_source: str | None = None
    verification_notes: str = ""
    text_similarity_score: float | None = None
    verified_at: datetime = Field(default_factory=lambda: datetime.now(timezone.utc))

    def is_tradable(self) -> bool:
        return self.status is RelationshipStatus.TRADABLE


class RelationshipConfig(BaseModel):
    """Versioned, Rust-consumable output of the discovery+validation pipeline."""

    version: str
    generated_at: datetime = Field(default_factory=lambda: datetime.now(timezone.utc))
    relationships: list[Relationship] = Field(default_factory=list)

    def tradable(self) -> list[Relationship]:
        return [r for r in self.relationships if r.is_tradable()]
