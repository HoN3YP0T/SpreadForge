import json

from spreadforge.optimizer.param_writer import write_arb_params, write_risk_limits
from spreadforge.optimizer.params import ArbParams, RiskLimits
from spreadforge.optimizer.tune import TuningInputs, tune


def base_params():
    return ArbParams(fee_rate_bps=700, slippage_bps=20, safety_buffer_bps=20, min_net_edge="0.10")


def test_tune_ignores_small_samples():
    inputs = TuningInputs(trade_count=5, mean_slippage=1.0, mean_leg_cost=10.0, leg_loss_rate=0.5, profit_factor=0.1)
    result = tune(base_params(), inputs)
    assert result == base_params()


def test_tune_raises_min_net_edge_when_unprofitable():
    inputs = TuningInputs(trade_count=50, mean_slippage=0.0, mean_leg_cost=10.0, leg_loss_rate=0.05, profit_factor=0.5)
    result = tune(base_params(), inputs)
    assert float(result.min_net_edge) > float(base_params().min_net_edge)


def test_tune_lowers_min_net_edge_when_very_profitable():
    inputs = TuningInputs(trade_count=50, mean_slippage=0.0, mean_leg_cost=10.0, leg_loss_rate=0.05, profit_factor=3.0)
    result = tune(base_params(), inputs)
    assert float(result.min_net_edge) < float(base_params().min_net_edge)


def test_tune_widens_safety_buffer_on_high_leg_loss_rate():
    inputs = TuningInputs(trade_count=50, mean_slippage=0.0, mean_leg_cost=10.0, leg_loss_rate=0.3, profit_factor=1.5)
    result = tune(base_params(), inputs)
    assert result.safety_buffer_bps > base_params().safety_buffer_bps


def test_tune_narrows_safety_buffer_on_low_leg_loss_rate():
    inputs = TuningInputs(trade_count=50, mean_slippage=0.0, mean_leg_cost=10.0, leg_loss_rate=0.0, profit_factor=1.5)
    result = tune(base_params(), inputs)
    assert result.safety_buffer_bps < base_params().safety_buffer_bps


def test_tune_tracks_realized_slippage():
    # realized slippage of 0.5 on avg leg cost 10 -> 500bps, way above
    # current 20bps, but a single run only steps by MAX_STEP_BPS.
    inputs = TuningInputs(trade_count=50, mean_slippage=0.5, mean_leg_cost=10.0, leg_loss_rate=0.05, profit_factor=1.5)
    result = tune(base_params(), inputs)
    assert result.slippage_bps > base_params().slippage_bps
    assert result.slippage_bps - base_params().slippage_bps <= 10


def test_tune_respects_bounds_even_with_many_runs():
    inputs = TuningInputs(trade_count=50, mean_slippage=100.0, mean_leg_cost=1.0, leg_loss_rate=0.9, profit_factor=0.0)
    params = base_params()
    for _ in range(100):
        params = tune(params, inputs)
    assert 0 <= params.slippage_bps <= 200
    assert 0 <= params.safety_buffer_bps <= 200
    assert 0.0 <= float(params.min_net_edge) <= 5.0


def test_fee_rate_is_never_adaptively_tuned():
    inputs = TuningInputs(trade_count=50, mean_slippage=1.0, mean_leg_cost=10.0, leg_loss_rate=0.3, profit_factor=0.1)
    result = tune(base_params(), inputs)
    assert result.fee_rate_bps == base_params().fee_rate_bps


def test_write_arb_params_produces_versioned_and_latest_files(tmp_path):
    out_path = write_arb_params(base_params(), tmp_path)
    assert out_path.exists()
    latest = tmp_path / "arb_params-latest.json"
    assert latest.exists()
    data = json.loads(latest.read_text())
    assert data["slippage_bps"] == 20


def test_write_risk_limits_produces_versioned_and_latest_files(tmp_path):
    limits = RiskLimits(
        max_order_size="1000", max_per_market_exposure="5000", max_per_event_exposure="15000",
        max_unhedged_notional="10000", max_unhedged_seconds=30, max_concurrent_arb_trades=5,
        max_open_orders=20, daily_loss_limit="2000",
    )
    out_path = write_risk_limits(limits, tmp_path)
    assert out_path.exists()
    latest = tmp_path / "risk_limits-latest.json"
    data = json.loads(latest.read_text())
    assert data["daily_loss_limit"] == "2000"
