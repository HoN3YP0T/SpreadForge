"""Pydantic models mirroring the Polymarket Gamma API market/event objects.

Field names verified against docs.polymarket.com/api-reference/markets/list-markets
and the official Polymarket/agents reference client
(github.com/Polymarket/agents/blob/main/agents/polymarket/gamma.py) on 2026-09-17.
`clobTokenIds` and `outcomes` are returned by the API as JSON-encoded strings,
not native arrays - the validators below parse them.
"""

from __future__ import annotations

import json
from typing import Any

from pydantic import BaseModel, Field, field_validator


def _parse_json_list_field(v: Any) -> list[str]:
    if v is None:
        return []
    if isinstance(v, list):
        return [str(x) for x in v]
    if isinstance(v, str):
        if not v.strip():
            return []
        try:
            parsed = json.loads(v)
        except json.JSONDecodeError:
            return [v]
        return [str(x) for x in parsed]
    raise TypeError(f"cannot parse list field from {type(v)}")


class Tag(BaseModel):
    id: str | None = None
    label: str | None = None
    slug: str | None = None


class Market(BaseModel):
    """A single Polymarket CLOB market (one condition, N outcome tokens)."""

    id: str
    condition_id: str = Field(alias="conditionId")
    question: str | None = None
    description: str | None = None
    slug: str | None = None
    outcomes: list[str] = Field(default_factory=list)
    outcome_prices: list[str] = Field(default_factory=list, alias="outcomePrices")
    clob_token_ids: list[str] = Field(default_factory=list, alias="clobTokenIds")
    uma_resolution_status: str | None = Field(default=None, alias="umaResolutionStatus")
    neg_risk: bool = Field(default=False, alias="negRisk")
    neg_risk_market_id: str | None = Field(default=None, alias="negRiskMarketID")
    active: bool = True
    closed: bool = False
    archived: bool = False
    enable_order_book: bool = Field(default=False, alias="enableOrderBook")
    group_item_title: str | None = Field(default=None, alias="groupItemTitle")
    event_ids: list[str] = Field(default_factory=list)

    model_config = {"populate_by_name": True}

    @field_validator("outcomes", "outcome_prices", "clob_token_ids", mode="before")
    @classmethod
    def _parse_json_list(cls, v: Any) -> list[str]:
        return _parse_json_list_field(v)

    def is_binary_yes_no(self) -> bool:
        return len(self.outcomes) == 2 and {o.strip().lower() for o in self.outcomes} == {
            "yes",
            "no",
        }

    def yes_token_id(self) -> str | None:
        if not self.is_binary_yes_no() or len(self.clob_token_ids) != 2:
            return None
        idx = [o.strip().lower() for o in self.outcomes].index("yes")
        return self.clob_token_ids[idx]

    def no_token_id(self) -> str | None:
        if not self.is_binary_yes_no() or len(self.clob_token_ids) != 2:
            return None
        idx = [o.strip().lower() for o in self.outcomes].index("no")
        return self.clob_token_ids[idx]

    def resolution_text(self) -> str:
        """Best-effort resolution criteria text used for relationship verification."""
        return (self.description or self.question or "").strip()


class Event(BaseModel):
    """A Polymarket event: a group of related markets (e.g. all negRisk outcomes)."""

    id: str
    slug: str | None = None
    title: str | None = None
    description: str | None = None
    neg_risk: bool = Field(default=False, alias="negRisk")
    active: bool = True
    closed: bool = False
    archived: bool = False
    tags: list[Tag] = Field(default_factory=list)
    markets: list[Market] = Field(default_factory=list)

    model_config = {"populate_by_name": True}
