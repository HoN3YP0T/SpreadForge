"""Human-curated relationship overrides.

VERIFIED_EQUIVALENT (two separately-listed markets that resolve on the exact
same real-world event) and VERIFIED_CONDITIONAL (one market's YES implies
another's, e.g. "X wins the nomination" implies "a Republican wins the
nomination") cannot be established from Polymarket's metadata alone - they
require a human to read both markets' actual resolution criteria/UMA
question text and sign off. This module only ever *loads* that sign-off; it
never generates one. An entry not present here is NEEDS_REVIEW, full stop,
however similar the market text looks.
"""

from __future__ import annotations

import json
from pathlib import Path

from pydantic import BaseModel, Field

from spreadforge.validation.models import RelationshipType


class CuratedLeg(BaseModel):
    condition_id: str
    outcome: str  # "YES" or "NO", or an outcome label for multi-outcome markets


class CuratedEntry(BaseModel):
    type: RelationshipType
    legs: list[CuratedLeg]
    settlement_value: str = "1.0"
    verified_by: str
    verified_at: str
    resolution_source: str
    notes: str = ""

    def key(self) -> tuple[str, tuple[str, ...]]:
        return (self.type.value, tuple(sorted(leg.condition_id for leg in self.legs)))


class CuratedStore(BaseModel):
    entries: list[CuratedEntry] = Field(default_factory=list)

    def index(self) -> dict[tuple[str, tuple[str, ...]], CuratedEntry]:
        return {entry.key(): entry for entry in self.entries}


def load_curated_store(path: str | Path) -> CuratedStore:
    p = Path(path)
    if not p.exists():
        return CuratedStore(entries=[])
    data = json.loads(p.read_text())
    return CuratedStore.model_validate(data)
