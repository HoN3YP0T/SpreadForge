from datetime import datetime, timedelta, timezone
from decimal import Decimal

from spreadforge.backtest.replay import BacktestRelationship, BookSnapshot, ReplayParams, replay


def D(x):
    return Decimal(str(x))


def t(offset_seconds):
    return datetime(2026, 1, 1, tzinfo=timezone.utc) + timedelta(seconds=offset_seconds)


def base_params():
    return ReplayParams(probe_size=D("10"), fee_rate_bps=0, slippage_bps=0, safety_buffer_bps=0, min_net_edge=D("0"))


def test_no_opportunity_until_both_legs_have_a_book():
    rel = BacktestRelationship(id="r1", leg_token_ids=["yes", "no"], settlement_value=D("1.0"))
    snapshots = [BookSnapshot(token_id="yes", timestamp=t(0), asks=[(D("0.45"), D("100"))])]
    opps = replay(snapshots, [rel], base_params())
    assert opps == []


def test_detects_opportunity_once_both_legs_are_known():
    rel = BacktestRelationship(id="r1", leg_token_ids=["yes", "no"], settlement_value=D("1.0"))
    snapshots = [
        BookSnapshot(token_id="yes", timestamp=t(0), asks=[(D("0.45"), D("100"))]),
        BookSnapshot(token_id="no", timestamp=t(1), asks=[(D("0.50"), D("100"))]),
    ]
    opps = replay(snapshots, [rel], base_params())
    assert len(opps) == 1
    assert opps[0].relationship_id == "r1"
    assert opps[0].result.net_edge == D("0.5")


def test_only_relationship_touching_updated_token_is_recomputed():
    r1 = BacktestRelationship(id="r1", leg_token_ids=["a", "b"], settlement_value=D("1.0"))
    r2 = BacktestRelationship(id="r2", leg_token_ids=["c", "d"], settlement_value=D("1.0"))
    snapshots = [
        BookSnapshot(token_id="a", timestamp=t(0), asks=[(D("0.4"), D("100"))]),
        BookSnapshot(token_id="b", timestamp=t(1), asks=[(D("0.4"), D("100"))]),
        BookSnapshot(token_id="c", timestamp=t(2), asks=[(D("0.4"), D("100"))]),
        # d never arrives, so r2 should never fire
    ]
    opps = replay(snapshots, [r1, r2], base_params())
    assert {o.relationship_id for o in opps} == {"r1"}


def test_price_updates_over_time_can_toggle_profitability():
    rel = BacktestRelationship(id="r1", leg_token_ids=["yes", "no"], settlement_value=D("1.0"))
    snapshots = [
        BookSnapshot(token_id="yes", timestamp=t(0), asks=[(D("0.45"), D("100"))]),
        BookSnapshot(token_id="no", timestamp=t(1), asks=[(D("0.50"), D("100"))]),  # profitable: 0.95
        BookSnapshot(token_id="yes", timestamp=t(2), asks=[(D("0.60"), D("100"))]),  # now unprofitable: 1.10
    ]
    opps = replay(snapshots, [rel], base_params())
    assert len(opps) == 1  # only the middle snapshot produced a profitable opportunity


def test_insufficient_depth_is_skipped_not_raised():
    rel = BacktestRelationship(id="r1", leg_token_ids=["yes", "no"], settlement_value=D("1.0"))
    snapshots = [
        BookSnapshot(token_id="yes", timestamp=t(0), asks=[(D("0.45"), D("2"))]),
        BookSnapshot(token_id="no", timestamp=t(1), asks=[(D("0.50"), D("100"))]),
    ]
    opps = replay(snapshots, [rel], base_params())
    assert opps == []
