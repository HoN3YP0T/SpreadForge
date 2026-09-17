from decimal import Decimal

import pytest

from spreadforge.backtest.arb_math import InsufficientDepthError, net_edge, taker_fee, vwap_cost


def D(x):
    return Decimal(str(x))


def test_vwap_walks_multiple_levels():
    levels = [(D("0.50"), D("10")), (D("0.55"), D("10"))]
    fill = vwap_cost(levels, D("15"))
    assert fill.total_cost == D("7.75")
    assert fill.levels_walked == 2


def test_vwap_diverges_from_midpoint_on_thin_book():
    levels = [(D("0.60"), D("5")), (D("0.90"), D("20"))]
    fill = vwap_cost(levels, D("10"))
    midpoint = D("0.50")  # hypothetical midpoint if best bid were 0.40
    assert fill.avg_price != midpoint
    assert fill.avg_price == D("0.75")


def test_insufficient_depth_raises_not_partial():
    with pytest.raises(InsufficientDepthError):
        vwap_cost([(D("0.5"), D("5"))], D("100"))


def test_taker_fee_matches_documented_example():
    fee = taker_fee(700, D("0.5"), D("100"))
    assert fee == D("1.75")


def test_net_edge_detects_profitable_complement():
    result = net_edge(
        leg_ask_books=[[(D("0.45"), D("100"))], [(D("0.50"), D("100"))]],
        settlement_value=D("1.0"),
        probe_size=D("10"),
        fee_rate_bps=0,
        slippage_bps=0,
        safety_buffer_bps=0,
    )
    assert result.total_leg_cost == D("9.5")
    assert result.net_edge == D("0.5")


def test_net_edge_rejects_unprofitable_complement():
    result = net_edge(
        leg_ask_books=[[(D("0.55"), D("100"))], [(D("0.50"), D("100"))]],
        settlement_value=D("1.0"),
        probe_size=D("10"),
        fee_rate_bps=0,
        slippage_bps=0,
        safety_buffer_bps=0,
    )
    assert result.net_edge < 0


def test_net_edge_insufficient_depth_propagates():
    with pytest.raises(InsufficientDepthError):
        net_edge(
            leg_ask_books=[[(D("0.45"), D("2"))], [(D("0.50"), D("100"))]],
            settlement_value=D("1.0"),
            probe_size=D("10"),
            fee_rate_bps=0,
            slippage_bps=0,
            safety_buffer_bps=0,
        )
