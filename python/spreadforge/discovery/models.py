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


def _to_bps(rate: Any) -> int | None:
    try:
        value = float(rate)
    except (TypeError, ValueError):
        return None
    if not 0 <= value <= 1:
        return None
    return int(round(value * 10_000))


class EventRef(BaseModel):
    """The (partial) event object Gamma embeds in each market's ``events``."""

    id: str
    slug: str | None = None
    title: str | None = None
    neg_risk_augmented: bool = Field(default=False, alias="negRiskAugmented")
    cumulative_markets: bool = Field(default=False, alias="cumulativeMarkets")

    model_config = {"populate_by_name": True}

    @field_validator("id", mode="before")
    @classmethod
    def _id_str(cls, v: Any) -> str:
        return str(v)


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
    # Verified against live Gamma data (2026-09-24): every active market
    # carries these. `acceptingOrders: false` means the CLOB will not take
    # orders, so its book can't be traded against even if it looks live.
    accepting_orders: bool = Field(default=True, alias="acceptingOrders")
    neg_risk_other: bool = Field(default=False, alias="negRiskOther")
    fees_enabled: bool | None = Field(default=None, alias="feesEnabled")
    # e.g. {"exponent": 1, "rate": 0.04, "takerOnly": true, "rebateRate": 0.25}
    fee_schedule: dict[str, Any] | None = Field(default=None, alias="feeSchedule")
    events: list[EventRef] = Field(default_factory=list)
    liquidity_num: float | None = Field(default=None, alias="liquidityNum")
    volume_24hr: float | None = Field(default=None, alias="volume24hr")
    end_date: str | None = Field(default=None, alias="endDate")

    model_config = {"populate_by_name": True}

    @field_validator("outcomes", "outcome_prices", "clob_token_ids", mode="before")
    @classmethod
    def _parse_json_list(cls, v: Any) -> list[str]:
        return _parse_json_list_field(v)

    @field_validator("events", mode="before")
    @classmethod
    def _events_list(cls, v: Any) -> list[Any]:
        return v if isinstance(v, list) else []

    @property
    def event_ids(self) -> list[str]:
        return [e.id for e in self.events]

    def is_tradable_now(self) -> bool:
        """Active, open, order book enabled, and accepting orders."""
        return (
            self.active
            and not self.closed
            and not self.archived
            and self.enable_order_book
            and self.accepting_orders
        )

    def taker_fee_rate_bps(self) -> int | None:
        """This market's taker fee rate in bps, or None if it can't be
        determined with confidence.

        Polymarket's documented taker fee is ``shares * rate * p * (1 - p)``
        (docs.polymarket.com/trading/fees); ``feeSchedule.rate`` is that
        ``rate``. Only the documented shape (exponent 1, taker-only) is
        trusted - anything else returns None so the hot path falls back to
        its conservative default instead of an optimistic guess.
        """
        if self.fees_enabled is False:
            return 0
        fs = self.fee_schedule
        if not fs:
            return None
        if fs.get("exponent", 1) not in (1, 1.0) or fs.get("takerOnly") is False:
            return None
        return _to_bps(fs.get("rate"))

    def resolved_yes_price(self) -> str | None:
        """The YES outcome price of a binary market (for a closed market,
        "0"/"1" once resolved)."""
        if not self.is_binary_yes_no() or len(self.outcome_prices) != 2:
            return None
        idx = [o.strip().lower() for o in self.outcomes].index("yes")
        return self.outcome_prices[idx]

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
    neg_risk_market_id: str | None = Field(default=None, alias="negRiskMarketID")
    # Augmented negRisk events can gain outcomes after listing and carry
    # placeholder/"Other" markets, so their listed markets are never known
    # to be exhaustive.
    neg_risk_augmented: bool = Field(default=False, alias="negRiskAugmented")
    active: bool = True
    closed: bool = False
    archived: bool = False
    tags: list[Tag] = Field(default_factory=list)
    markets: list[Market] = Field(default_factory=list)

    model_config = {"populate_by_name": True}

    @field_validator("id", mode="before")
    @classmethod
    def _id_str(cls, v: Any) -> str:
        return str(v)
