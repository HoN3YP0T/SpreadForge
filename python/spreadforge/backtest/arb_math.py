"""Research/backtest copy of the depth-walked VWAP + net-edge math.

IMPORTANT: this deliberately mirrors `rust/book/src/vwap.rs` and
`rust/arb/src/detect.rs` so the cold path can run fast parameter sweeps in
pandas/numpy without shelling out to the Rust binary for every candidate
parameter set. It is NOT the execution authority - the Rust implementation
is. If you change the pricing/edge formula here, change it in Rust too (and
vice versa), or backtest results will silently diverge from what the hot
path would actually have done. Never never uses a midpoint or best-price
shortcut - it always walks price levels to the required depth, exactly
like the Rust version.
"""

from __future__ import annotations

from dataclasses import dataclass
from decimal import Decimal


class InsufficientDepthError(Exception):
    """Raised when a level walk can't fill the requested size - mirrors
    spreadforge_common::SpreadForgeError::InsufficientDepth in Rust."""


@dataclass(frozen=True)
class VwapFill:
    filled_size: Decimal
    total_cost: Decimal
    avg_price: Decimal
    levels_walked: int


def vwap_cost(levels: list[tuple[Decimal, Decimal]], size: Decimal) -> VwapFill:
    """Walks `levels` (price, size) in the order given - callers pass asks
    ascending for a buy, bids descending for a sell - accumulating cost
    until `size` is filled or the book is exhausted.
    """
    if size <= 0:
        raise ValueError("size must be > 0")

    remaining = size
    total_cost = Decimal(0)
    levels_walked = 0

    for price, level_size in levels:
        if remaining <= 0:
            break
        take = min(remaining, level_size)
        total_cost += take * price
        remaining -= take
        levels_walked += 1

    if remaining > 0:
        raise InsufficientDepthError(f"could not fill {size}, {remaining} unfilled")

    filled = size - remaining
    avg_price = total_cost / filled
    return VwapFill(filled_size=filled, total_cost=total_cost, avg_price=avg_price, levels_walked=levels_walked)


@dataclass(frozen=True)
class NetEdgeResult:
    total_leg_cost: Decimal
    fees: Decimal
    slippage_buffer: Decimal
    safety_buffer: Decimal
    settlement_value_total: Decimal
    net_edge: Decimal
    leg_fills: list[VwapFill]


def taker_fee(fee_rate_bps: int, price: Decimal, size: Decimal) -> Decimal:
    """Mirrors rust/arb/src/fees.rs - flagged provisional there too."""
    rate = Decimal(fee_rate_bps) / Decimal(10_000)
    return (size * rate * price * (Decimal(1) - price)).quantize(Decimal("0.00001"))


def net_edge(
    leg_ask_books: list[list[tuple[Decimal, Decimal]]],
    settlement_value: Decimal,
    probe_size: Decimal,
    fee_rate_bps: int,
    slippage_bps: int,
    safety_buffer_bps: int,
) -> NetEdgeResult:
    """Mirrors rust/arb/src/detect.rs::detect_relationship_opportunity's
    math exactly (buy-every-leg direction only - see that module's scope
    note on why the mint-and-sell direction isn't modeled)."""
    leg_fills = [vwap_cost(book, probe_size) for book in leg_ask_books]
    total_leg_cost = sum((f.total_cost for f in leg_fills), Decimal(0))
    fees = sum((taker_fee(fee_rate_bps, f.avg_price, f.filled_size) for f in leg_fills), Decimal(0))

    slippage_buffer = total_leg_cost * Decimal(slippage_bps) / Decimal(10_000)
    safety_buffer = total_leg_cost * Decimal(safety_buffer_bps) / Decimal(10_000)
    settlement_value_total = settlement_value * probe_size
    edge = settlement_value_total - total_leg_cost - fees - slippage_buffer - safety_buffer

    return NetEdgeResult(
        total_leg_cost=total_leg_cost,
        fees=fees,
        slippage_buffer=slippage_buffer,
        safety_buffer=safety_buffer,
        settlement_value_total=settlement_value_total,
        net_edge=edge,
        leg_fills=leg_fills,
    )
