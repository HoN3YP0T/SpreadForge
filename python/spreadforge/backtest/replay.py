"""Replays recorded order-book snapshots through the arb_math research copy
to reconstruct what opportunities would have been detected historically.

Mirrors the Rust hot path's "recompute only relationships touching the
token that changed" dispatch pattern (rust/arb/src/dispatch.rs) so replay
throughput scales the same way live detection does.
"""

from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass
from datetime import datetime
from decimal import Decimal

from spreadforge.backtest.arb_math import InsufficientDepthError, NetEdgeResult, net_edge


@dataclass(frozen=True)
class BookSnapshot:
    """One token's ask book at a point in time. Bids aren't needed for the
    buy-every-leg direction this replays (see arb_math's scope note)."""

    token_id: str
    timestamp: datetime
    asks: list[tuple[Decimal, Decimal]]  # ascending price


@dataclass(frozen=True)
class BacktestRelationship:
    id: str
    leg_token_ids: list[str]
    settlement_value: Decimal


@dataclass(frozen=True)
class ReplayParams:
    probe_size: Decimal
    fee_rate_bps: int
    slippage_bps: int
    safety_buffer_bps: int
    min_net_edge: Decimal


@dataclass(frozen=True)
class HistoricalOpportunity:
    relationship_id: str
    detected_at: datetime
    result: NetEdgeResult


def _index_by_token(relationships: list[BacktestRelationship]) -> dict[str, list[BacktestRelationship]]:
    index: dict[str, list[BacktestRelationship]] = defaultdict(list)
    for rel in relationships:
        for token_id in rel.leg_token_ids:
            index[token_id].append(rel)
    return index


def replay(
    snapshots: list[BookSnapshot],
    relationships: list[BacktestRelationship],
    params: ReplayParams,
) -> list[HistoricalOpportunity]:
    """`snapshots` must be given in chronological order."""
    books: dict[str, list[tuple[Decimal, Decimal]]] = {}
    by_token = _index_by_token(relationships)
    opportunities: list[HistoricalOpportunity] = []

    for snap in snapshots:
        books[snap.token_id] = snap.asks

        for rel in by_token.get(snap.token_id, []):
            leg_books = [books.get(t) for t in rel.leg_token_ids]
            if any(b is None for b in leg_books):
                continue  # not every leg has a book yet

            try:
                result = net_edge(
                    leg_ask_books=leg_books,  # type: ignore[arg-type]
                    settlement_value=rel.settlement_value,
                    probe_size=params.probe_size,
                    fee_rate_bps=params.fee_rate_bps,
                    slippage_bps=params.slippage_bps,
                    safety_buffer_bps=params.safety_buffer_bps,
                )
            except InsufficientDepthError:
                continue

            if result.net_edge >= params.min_net_edge:
                opportunities.append(
                    HistoricalOpportunity(relationship_id=rel.id, detected_at=snap.timestamp, result=result)
                )

    return opportunities
