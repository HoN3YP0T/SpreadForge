"""Historical analytics for the dashboard, computed by calling
python/spreadforge/analytics/metrics.py directly against Postgres - the
same functions the backtest/optimizer cold path uses, so the dashboard's
figures can never drift from what the rest of the system computes.

Honesty rules for everything returned here:
- A rate with no denominator (no trades, no orders) is ``None``, never
  ``0.0`` - "0% paired execution" and "no trades yet" are different facts.
- Every summary carries its sample sizes and time window, so a figure can
  always be judged by how much data is behind it.
- Money stays a decimal string end to end (never a binary float).

The data comes from the paper-trade history dashboard-bridge writes
(``opportunities``/``trades``/``orders``/``fills``); daily P&L is aggregated
from ``trades`` directly (the ``daily_pnl`` rollup table in migration 0001
is not populated by anything).
"""

from __future__ import annotations

from datetime import date, datetime
from decimal import Decimal
from typing import Any

import pandas as pd
from sqlalchemy import text
from sqlalchemy.engine import Engine

from spreadforge.analytics import metrics


def _read_sql(engine: Engine, query: str, params: dict[str, Any] | None = None) -> pd.DataFrame:
    with engine.connect() as conn:
        return pd.read_sql(text(query), conn, params=params or {})


def _json_value(v: Any) -> Any:
    if v is None:
        return None
    if isinstance(v, Decimal):
        return str(v)
    if isinstance(v, (datetime, date)):
        return v.isoformat()
    if isinstance(v, float) and (v != v or v in (float("inf"), float("-inf"))):
        return None  # NaN/inf are not valid JSON
    return v


def summary(engine: Engine, days: int = 30) -> dict:
    window = {"days": int(days)}
    opportunities = _read_sql(
        engine,
        "SELECT id, net_edge, total_leg_cost, detected_at FROM opportunities "
        "WHERE detected_at >= now() - make_interval(days => :days)",
        window,
    )
    trades = _read_sql(
        engine,
        "SELECT id, final_state, realized_pnl, notional, opened_at, closed_at "
        "FROM trades WHERE opened_at >= now() - make_interval(days => :days)",
        window,
    )
    orders_with_fills = _read_sql(
        engine,
        """
        SELECT o.id, o.requested_size, COALESCE(f.filled_size, 0) AS filled_size
        FROM orders o
        JOIN trades t ON t.id = o.trade_id
        LEFT JOIN (
            SELECT order_id, SUM(size) AS filled_size FROM fills GROUP BY order_id
        ) f ON f.order_id = o.id
        WHERE t.opened_at >= now() - make_interval(days => :days)
        """,
        window,
    )
    fees = _read_sql(
        engine,
        "SELECT COALESCE(SUM(f.fee), 0) AS fees FROM fills f JOIN trades t ON t.id = f.trade_id "
        "WHERE t.opened_at >= now() - make_interval(days => :days)",
        window,
    )

    entered = trades[trades["final_state"].isin(metrics.ENTERED_STATES)] if not trades.empty else trades
    completed = trades[trades["final_state"] == "COMPLETE"] if not trades.empty else trades
    n_entered, n_completed = len(entered), len(completed)

    edge = metrics.net_edge_stats(opportunities)
    if edge["count"] == 0:
        edge = {"count": 0, "mean": None, "median": None, "total": None}

    realized = trades["realized_pnl"].dropna() if not trades.empty else pd.Series(dtype=object)
    return {
        "window_days": int(days),
        "sample": {
            "opportunities": int(len(opportunities)),
            "trades": int(len(trades)),
            "trades_entered": int(n_entered),
            "trades_complete": int(n_completed),
            "orders": int(len(orders_with_fills)),
        },
        "net_edge": edge,
        "paired_execution_rate": metrics.paired_execution_rate(trades) if n_entered else None,
        "partial_fill_rate": (
            metrics.partial_fill_rate(orders_with_fills) if len(orders_with_fills) else None
        ),
        "avg_captured_edge": metrics.avg_captured_edge(trades) if n_completed else None,
        "leg_loss_rate": metrics.leg_loss_rate(trades) if n_entered else None,
        "total_realized_pnl": str(sum((Decimal(str(v)) for v in realized), Decimal(0))),
        "fees_total": str(Decimal(str(fees["fees"].iloc[0])) if not fees.empty else Decimal(0)),
    }


def daily_pnl(engine: Engine, days: int = 30) -> list[dict]:
    """Realized P&L per UTC day, aggregated from trades."""
    with engine.connect() as conn:
        rows = conn.execute(
            text(
                """
                SELECT (closed_at AT TIME ZONE 'UTC')::date AS trade_date,
                       SUM(realized_pnl) AS realized_pnl,
                       COUNT(*) AS trade_count,
                       COUNT(*) FILTER (WHERE realized_pnl > 0) AS win_count,
                       COUNT(*) FILTER (WHERE realized_pnl < 0) AS loss_count
                FROM trades
                WHERE realized_pnl IS NOT NULL
                  AND closed_at IS NOT NULL
                  AND closed_at >= (now() AT TIME ZONE 'UTC')::date - (:days - 1)
                GROUP BY 1
                ORDER BY 1
                """
            ),
            {"days": int(days)},
        ).mappings().all()
    return [{k: _json_value(v) for k, v in row.items()} for row in rows]


def recent_trades(engine: Engine, limit: int = 50) -> list[dict]:
    with engine.connect() as conn:
        rows = conn.execute(
            text(
                """
                SELECT t.id, t.relationship_id, t.mode, t.final_state, t.notional,
                       t.realized_pnl, t.opened_at, t.closed_at, t.account_id,
                       a.label AS account_label,
                       (SELECT COALESCE(SUM(f.fee), 0) FROM fills f WHERE f.trade_id = t.id) AS fees
                FROM trades t
                LEFT JOIN accounts a ON a.id = t.account_id
                ORDER BY t.opened_at DESC
                LIMIT :limit
                """
            ),
            {"limit": int(limit)},
        ).mappings().all()
    return [{k: _json_value(v) for k, v in row.items()} for row in rows]
