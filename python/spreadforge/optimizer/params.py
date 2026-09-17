"""Parameter models mirroring the Rust structs they configure
(rust/arb/src/params.rs::ArbParams, rust/risk/src/limits.rs::RiskLimits),
so the optimizer's output JSON deserializes directly on the Rust side.
"""

from __future__ import annotations

from pydantic import BaseModel


class ArbParams(BaseModel):
    fee_rate_bps: int
    slippage_bps: int
    safety_buffer_bps: int
    min_net_edge: str  # decimal-as-string, matching Rust's rust_decimal serde convention


class RiskLimits(BaseModel):
    max_order_size: str
    max_per_market_exposure: str
    max_per_event_exposure: str
    max_unhedged_notional: str
    max_unhedged_seconds: int
    max_concurrent_arb_trades: int
    max_open_orders: int
    daily_loss_limit: str
