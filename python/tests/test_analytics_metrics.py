from datetime import datetime, timedelta

import pandas as pd
import pytest

from spreadforge.analytics.metrics import (
    avg_captured_edge,
    capital_utilization,
    fees_total,
    latency_percentiles,
    leg_loss_rate,
    max_drawdown,
    net_edge_stats,
    paired_execution_rate,
    partial_fill_rate,
    profit_factor,
    slippage_stats,
    throughput_per_day,
)


def test_net_edge_stats_empty():
    assert net_edge_stats(pd.DataFrame(columns=["net_edge"]))["count"] == 0


def test_net_edge_stats_basic():
    df = pd.DataFrame({"net_edge": [0.1, 0.3, 0.5]})
    stats = net_edge_stats(df)
    assert stats["count"] == 3
    assert stats["mean"] == pytest.approx(0.3)
    assert stats["total"] == pytest.approx(0.9)


def test_paired_execution_rate():
    trades = pd.DataFrame(
        {"final_state": ["COMPLETE", "COMPLETE", "UNWOUND", "REJECTED_PRE_TRADE"]}
    )
    # 4 trades total, but REJECTED_PRE_TRADE never entered LEG1, so it's
    # excluded from the denominator: 2 complete / 3 entered = 0.666...
    assert paired_execution_rate(trades) == pytest.approx(2 / 3)


def test_paired_execution_rate_no_entered_trades():
    trades = pd.DataFrame({"final_state": ["REJECTED_PRE_TRADE", "CANCELLED"]})
    assert paired_execution_rate(trades) == 0.0


def test_partial_fill_rate():
    orders = pd.DataFrame(
        {"filled_size": [10, 5, 10], "requested_size": [10, 10, 10]}
    )
    assert partial_fill_rate(orders) == pytest.approx(1 / 3)


def test_avg_captured_edge():
    trades = pd.DataFrame(
        {"final_state": ["COMPLETE", "COMPLETE", "UNWOUND"], "realized_pnl": [1.0, 3.0, -5.0]}
    )
    assert avg_captured_edge(trades) == pytest.approx(2.0)


def test_leg_loss_rate():
    trades = pd.DataFrame(
        {"final_state": ["COMPLETE", "UNWOUND", "UNWIND_FAILED", "LEG1_TIMED_OUT", "REJECTED_PRE_TRADE"]}
    )
    # 4 entered (excludes rejected), 3 losses -> 0.75
    assert leg_loss_rate(trades) == pytest.approx(0.75)


def test_slippage_stats():
    trades = pd.DataFrame({"opportunity_id": ["o1", "o2"], "actual_leg_cost": [9.6, 9.4]})
    opportunities = pd.DataFrame({"id": ["o1", "o2"], "total_leg_cost": [9.5, 9.5]})
    stats = slippage_stats(trades, opportunities)
    assert stats["count"] == 2
    assert stats["mean_slippage"] == pytest.approx(0.0)


def test_fees_total():
    fills = pd.DataFrame({"fee": [0.1, 0.2, 0.05]})
    assert fees_total(fills) == pytest.approx(0.35)


def test_profit_factor():
    trades = pd.DataFrame(
        {"final_state": ["COMPLETE", "COMPLETE", "COMPLETE"], "realized_pnl": [10.0, -5.0, -5.0]}
    )
    assert profit_factor(trades) == pytest.approx(1.0)


def test_profit_factor_no_losses():
    trades = pd.DataFrame({"final_state": ["COMPLETE"], "realized_pnl": [10.0]})
    assert profit_factor(trades) == float("inf")


def test_profit_factor_counts_losses_from_unwound_trades_not_just_complete():
    # Regression: unwound trades carry real realized losses and must count
    # against profit factor exactly like a losing COMPLETE trade would.
    trades = pd.DataFrame(
        {
            "final_state": ["COMPLETE", "COMPLETE", "UNWOUND", "REJECTED_PRE_TRADE"],
            "realized_pnl": [5.0, 5.0, -10.0, None],
        }
    )
    # wins = 10, losses = 10 -> profit factor 1.0, not inf.
    assert profit_factor(trades) == pytest.approx(1.0)


def test_max_drawdown():
    daily = pd.Series([10, -5, -20, 30], index=pd.date_range("2026-01-01", periods=4))
    # equity: 10, 5, -15, 15. running max: 10,10,10,15. drawdown: 0,5,25,0
    assert max_drawdown(daily) == pytest.approx(25.0)


def test_capital_utilization():
    now = datetime(2026, 1, 1)
    trades = pd.DataFrame(
        {
            "final_state": ["COMPLETE", "COMPLETE"],
            "notional": [100.0, 200.0],
            "opened_at": [now, now + timedelta(seconds=1)],
            "closed_at": [now + timedelta(seconds=10), now + timedelta(seconds=10)],
        }
    )
    # both open simultaneously at some point -> peak = 300
    assert capital_utilization(trades, available_capital=1000.0) == pytest.approx(0.3)


def test_latency_percentiles():
    latency = pd.DataFrame(
        {
            "stage": ["detection"] * 5,
            "latency_ms_since_feed": [10, 20, 30, 40, 50],
        }
    )
    result = latency_percentiles(latency, percentiles=(0.5,))
    assert result.loc[0, "p50"] == pytest.approx(30.0)


def test_throughput_per_day():
    opps = pd.DataFrame({"detected_at": pd.to_datetime(["2026-01-01", "2026-01-01", "2026-01-02"])})
    result = throughput_per_day(opps)
    assert result.sum() == 3
