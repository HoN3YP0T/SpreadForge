"""Analytics over trades/fills/opportunities/latency data.

Every function is a pure transform on pandas DataFrames with the column
names produced by sql/migrations/0001_initial_schema.sql (see
spreadforge/common/db.py for how those get loaded). None of these functions
touch the network or the hot path's runtime state - they only read
historical data, matching the cold-path/hot-path separation.
"""

from __future__ import annotations

import numpy as np
import pandas as pd

LOSS_STATES = {"UNWOUND", "UNWIND_FAILED", "LEG1_TIMED_OUT"}
ENTERED_STATES = {"COMPLETE", "UNWOUND", "UNWIND_FAILED", "LEG1_TIMED_OUT"}  # reached at least LEG1


def net_edge_stats(opportunities: pd.DataFrame) -> dict:
    if opportunities.empty:
        return {"count": 0, "mean": 0.0, "median": 0.0, "total": 0.0}
    edge = opportunities["net_edge"].astype(float)
    return {
        "count": int(len(edge)),
        "mean": float(edge.mean()),
        "median": float(edge.median()),
        "total": float(edge.sum()),
    }


def paired_execution_rate(trades: pd.DataFrame) -> float:
    """Fraction of trades that entered LEG1 (took on exposure) and reached
    COMPLETE (both legs successfully paired/hedged)."""
    entered = trades[trades["final_state"].isin(ENTERED_STATES)]
    if entered.empty:
        return 0.0
    completed = entered[entered["final_state"] == "COMPLETE"]
    return float(len(completed)) / float(len(entered))


def partial_fill_rate(orders: pd.DataFrame) -> float:
    """Fraction of orders whose recorded fills sum to less than requested_size.
    `orders` must have a `filled_size` column (pre-joined from fills)."""
    if orders.empty:
        return 0.0
    partial = orders["filled_size"].astype(float) < orders["requested_size"].astype(float)
    return float(partial.sum()) / float(len(orders))


def avg_captured_edge(trades: pd.DataFrame) -> float:
    """Average realized P&L across trades that reached COMPLETE - what was
    actually captured, as opposed to net_edge_stats' modeled edge at
    detection time."""
    completed = trades[trades["final_state"] == "COMPLETE"]
    if completed.empty:
        return 0.0
    return float(completed["realized_pnl"].astype(float).mean())


def leg_loss_rate(trades: pd.DataFrame) -> float:
    """Fraction of trades that took on exposure and did NOT cleanly
    complete (had to unwind, or leg1 never filled)."""
    entered = trades[trades["final_state"].isin(ENTERED_STATES)]
    if entered.empty:
        return 0.0
    losses = entered[entered["final_state"].isin(LOSS_STATES)]
    return float(len(losses)) / float(len(entered))


def slippage_stats(trades: pd.DataFrame, opportunities: pd.DataFrame) -> dict:
    """Realized cost vs modeled cost at detection, joined on opportunity_id.
    `trades` must have `opportunity_id` and `actual_leg_cost` columns."""
    joined = trades.merge(
        opportunities[["id", "total_leg_cost"]].rename(columns={"id": "opportunity_id", "total_leg_cost": "modeled_leg_cost"}),
        on="opportunity_id",
        how="inner",
    )
    if joined.empty:
        return {"count": 0, "mean_slippage": 0.0}
    slippage = joined["actual_leg_cost"].astype(float) - joined["modeled_leg_cost"].astype(float)
    return {"count": int(len(slippage)), "mean_slippage": float(slippage.mean())}


def fees_total(fills: pd.DataFrame) -> float:
    if fills.empty:
        return 0.0
    return float(fills["fee"].astype(float).sum())


def profit_factor(trades: pd.DataFrame) -> float:
    """Sum of winning trade P&L / abs(sum of losing trade P&L), over every
    trade that entered LEG1 (COMPLETE and unwound/timed-out alike) - a
    losing unwind must count against profit factor just as much as a
    losing COMPLETE trade would. inf if there are no losses and at least
    one win; 0.0 if there's no data."""
    entered = trades[trades["final_state"].isin(ENTERED_STATES)]
    pnl = entered["realized_pnl"].astype(float)
    if pnl.empty:
        return 0.0
    wins = pnl[pnl > 0].sum()
    losses = pnl[pnl < 0].sum()
    if losses == 0:
        return float("inf") if wins > 0 else 0.0
    return float(wins / abs(losses))


def max_drawdown(daily_pnl: pd.Series) -> float:
    """`daily_pnl` indexed by date, values = realized P&L for that day.
    Returns the largest peak-to-trough drop in cumulative equity (a
    positive number representing the worst drawdown magnitude)."""
    if daily_pnl.empty:
        return 0.0
    equity = daily_pnl.astype(float).cumsum()
    running_max = equity.cummax()
    drawdown = running_max - equity
    return float(drawdown.max())


def capital_utilization(trades: pd.DataFrame, available_capital: float) -> float:
    """Peak concurrent notional (sum of notional for trades open at the
    same instant) divided by available capital. O(n log n) sweep-line over
    open/close events."""
    if trades.empty or available_capital <= 0:
        return 0.0
    entered = trades[trades["final_state"].isin(ENTERED_STATES)].copy()
    if entered.empty:
        return 0.0
    events = []
    for _, row in entered.iterrows():
        events.append((row["opened_at"], float(row["notional"])))
        closed_at = row["closed_at"] if pd.notna(row["closed_at"]) else row["opened_at"]
        events.append((closed_at, -float(row["notional"])))
    events.sort(key=lambda e: e[0])
    running = 0.0
    peak = 0.0
    for _, delta in events:
        running += delta
        peak = max(peak, running)
    return float(peak / available_capital)


def latency_percentiles(latency: pd.DataFrame, percentiles: tuple[float, ...] = (0.5, 0.95, 0.99)) -> pd.DataFrame:
    """Per-stage latency percentiles (ms since feed receipt)."""
    if latency.empty:
        return pd.DataFrame(columns=["stage", *[f"p{int(p*100)}" for p in percentiles]])
    grouped = latency.groupby("stage")["latency_ms_since_feed"].apply(
        lambda s: pd.Series(np.percentile(s.dropna().astype(float), [p * 100 for p in percentiles]))
    )
    result = grouped.unstack()
    result.columns = [f"p{int(p*100)}" for p in percentiles]
    return result.reset_index()


def throughput_per_day(opportunities: pd.DataFrame) -> pd.Series:
    """Opportunities detected per calendar day."""
    if opportunities.empty:
        return pd.Series(dtype=int)
    dates = pd.to_datetime(opportunities["detected_at"]).dt.date
    return dates.value_counts().sort_index()
