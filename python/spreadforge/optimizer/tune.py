"""Adaptive parameter tuning.

This is a deliberately simple, bounded, rule-based controller - not a
trained ML model (no ML runs in the hot path per the project's
constraints, and a from-scratch ML pipeline is out of scope here). Each
rule reacts to one analytics signal, moves the parameter by at most one
clamped step per run, and stays within a hard floor/ceiling. The output is
a new versioned parameter file (see param_writer.py) - this function never
touches Rust's runtime state directly.
"""

from __future__ import annotations

from dataclasses import dataclass

from spreadforge.optimizer.params import ArbParams

# Bounds and step sizes are deliberately conservative - this tunes toward
# observed reality slowly, rather than chasing noise in a small sample.
SLIPPAGE_BPS_BOUNDS = (0, 200)
SAFETY_BUFFER_BPS_BOUNDS = (0, 200)
MIN_NET_EDGE_BOUNDS = (0.0, 5.0)
MAX_STEP_BPS = 10
MAX_STEP_NET_EDGE = 0.05

# A tuning run needs at least this many trades to act on - otherwise the
# signal is too noisy to trust.
MIN_SAMPLE_SIZE = 20


@dataclass(frozen=True)
class TuningInputs:
    trade_count: int
    mean_slippage: float  # USDC, realized - modeled leg cost, mean across trades
    mean_leg_cost: float  # USDC, average total leg cost per trade, for normalizing slippage
    leg_loss_rate: float  # fraction of entered trades that had to unwind
    profit_factor: float  # sum(wins) / abs(sum(losses)), 0.0 if no data


def _clamp(value: float, bounds: tuple[float, float]) -> float:
    return max(bounds[0], min(bounds[1], value))


def _step_toward(current: float, target: float, max_step: float) -> float:
    delta = target - current
    step = max(-max_step, min(max_step, delta))
    return current + step


def tune(current: ArbParams, inputs: TuningInputs) -> ArbParams:
    if inputs.trade_count < MIN_SAMPLE_SIZE:
        return current

    # 1. Slippage buffer should track realized slippage as a fraction of
    #    leg cost, expressed in bps.
    if inputs.mean_leg_cost > 0:
        realized_slippage_bps = (inputs.mean_slippage / inputs.mean_leg_cost) * 10_000
    else:
        realized_slippage_bps = current.slippage_bps
    new_slippage_bps = _clamp(
        _step_toward(current.slippage_bps, realized_slippage_bps, MAX_STEP_BPS),
        SLIPPAGE_BPS_BOUNDS,
    )

    # 2. Safety buffer widens when too many trades are getting unwound
    #    (edges evaporating before execution), narrows when losses are rare.
    if inputs.leg_loss_rate > 0.15:
        target_safety_bps = current.safety_buffer_bps + MAX_STEP_BPS
    elif inputs.leg_loss_rate < 0.02:
        target_safety_bps = current.safety_buffer_bps - MAX_STEP_BPS
    else:
        target_safety_bps = current.safety_buffer_bps
    new_safety_bps = _clamp(
        _step_toward(current.safety_buffer_bps, target_safety_bps, MAX_STEP_BPS),
        SAFETY_BUFFER_BPS_BOUNDS,
    )

    # 3. Minimum net edge rises when realized trades are unprofitable after
    #    costs (profit_factor < 1), falls (toward the floor) when the
    #    strategy is comfortably profitable and could afford more volume.
    current_min_edge = float(current.min_net_edge)
    if inputs.profit_factor < 1.0:
        target_min_edge = current_min_edge + MAX_STEP_NET_EDGE
    elif inputs.profit_factor > 2.0:
        target_min_edge = current_min_edge - MAX_STEP_NET_EDGE
    else:
        target_min_edge = current_min_edge
    new_min_edge = _clamp(
        _step_toward(current_min_edge, target_min_edge, MAX_STEP_NET_EDGE),
        MIN_NET_EDGE_BOUNDS,
    )

    return ArbParams(
        fee_rate_bps=current.fee_rate_bps,  # not adaptively tuned - comes from the exchange's own schedule
        slippage_bps=int(round(new_slippage_bps)),
        safety_buffer_bps=int(round(new_safety_bps)),
        min_net_edge=f"{new_min_edge:.4f}",
    )
