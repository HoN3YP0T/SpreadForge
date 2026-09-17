"""Historical analytics for the dashboard, computed by calling
python/spreadforge/analytics/metrics.py directly against Postgres - the
same functions the existing backtest/optimizer cold path uses, so the
dashboard's expectancy/net-edge/fill-rate figures can never drift from
what the rest of the system already computes.
"""

from __future__ import annotations

import pandas as pd
from sqlalchemy import text
from sqlalchemy.engine import Engine

from spreadforge.analytics import metrics


def _read_sql(engine: Engine, query: str) -> pd.DataFrame:
    with engine.connect() as conn:
        return pd.read_sql(text(query), conn)


def summary(engine: Engine) -> dict:
    opportunities = _read_sql(engine, "SELECT * FROM opportunities")
    trades = _read_sql(engine, "SELECT * FROM trades")
    orders_with_fills = _read_sql(
        engine,
        """
        SELECT o.*, COALESCE(f.filled_size, 0) AS filled_size
        FROM orders o
        LEFT JOIN (
            SELECT order_id, SUM(size) AS filled_size FROM fills GROUP BY order_id
        ) f ON f.order_id = o.id
        """,
    )

    return {
        "net_edge": metrics.net_edge_stats(opportunities),
        "paired_execution_rate": metrics.paired_execution_rate(trades),
        "partial_fill_rate": metrics.partial_fill_rate(orders_with_fills),
        "avg_captured_edge": metrics.avg_captured_edge(trades),
        "leg_loss_rate": metrics.leg_loss_rate(trades),
    }


def daily_pnl(engine: Engine, days: int = 30) -> list[dict]:
    df = _read_sql(
        engine,
        f"SELECT * FROM daily_pnl ORDER BY trade_date DESC LIMIT {int(days)}",
    )
    if df.empty:
        return []
    df = df.sort_values("trade_date")
    df["trade_date"] = df["trade_date"].astype(str)
    return df.to_dict(orient="records")


def recent_trades(engine: Engine, limit: int = 50) -> list[dict]:
    df = _read_sql(
        engine,
        f"""
        SELECT id, relationship_id, mode, final_state, notional, realized_pnl,
               opened_at, closed_at, account_id
        FROM trades
        ORDER BY opened_at DESC
        LIMIT {int(limit)}
        """,
    )
    if df.empty:
        return []
    for col in ("opened_at", "closed_at"):
        df[col] = df[col].astype(str)
    return df.to_dict(orient="records")
