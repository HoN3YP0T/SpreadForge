"""Adaptive parameter optimizer job.

Usage:
    python -m spreadforge.optimizer [--out-dir DIR] [--current-params PATH]

Reads recent trade/fill history from Postgres, computes the analytics
signals tune() reacts to, and writes a new versioned arb-params file. Never
writes into Rust's runtime state directly - see param_writer.py.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import pandas as pd
from sqlalchemy import text

from spreadforge.analytics.metrics import leg_loss_rate, profit_factor, slippage_stats
from spreadforge.common.db import make_engine
from spreadforge.optimizer.param_writer import write_arb_params
from spreadforge.optimizer.params import ArbParams
from spreadforge.optimizer.tune import TuningInputs, tune


def load_current_params(path: str) -> ArbParams:
    p = Path(path)
    if not p.exists():
        # Sensible defaults for a cold start - matches rust/arb tests' style.
        return ArbParams(fee_rate_bps=700, slippage_bps=20, safety_buffer_bps=20, min_net_edge="0.10")
    return ArbParams.model_validate(json.loads(p.read_text()))


def run(out_dir: str, current_params_path: str) -> int:
    engine = make_engine()
    with engine.connect() as conn:
        trades = pd.read_sql(text("SELECT * FROM trades WHERE opened_at > now() - interval '30 days'"), conn)
        opportunities = pd.read_sql(text("SELECT * FROM opportunities"), conn)
        fills = pd.read_sql(text("SELECT * FROM fills"), conn)

    if not fills.empty:
        fills = fills.assign(cost=fills["price"].astype(float) * fills["size"].astype(float))
        actual_leg_cost_by_trade = fills.groupby("trade_id")["cost"].sum()
        trades = trades.assign(actual_leg_cost=trades["id"].map(actual_leg_cost_by_trade).fillna(0.0))
    else:
        trades = trades.assign(actual_leg_cost=0.0)

    slip = slippage_stats(trades, opportunities) if not trades.empty else {"count": 0, "mean_slippage": 0.0}
    mean_leg_cost = float(opportunities["total_leg_cost"].astype(float).mean()) if not opportunities.empty else 0.0

    inputs = TuningInputs(
        trade_count=int(len(trades)),
        mean_slippage=slip["mean_slippage"],
        mean_leg_cost=mean_leg_cost,
        leg_loss_rate=leg_loss_rate(trades) if not trades.empty else 0.0,
        profit_factor=profit_factor(trades) if not trades.empty else 0.0,
    )

    current = load_current_params(current_params_path)
    new_params = tune(current, inputs)
    out_path = write_arb_params(new_params, out_dir)

    print(f"tuned on {inputs.trade_count} trades -> wrote {out_path}", file=sys.stderr)
    return 0


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", default="config/params")
    parser.add_argument("--current-params", default="config/params/arb_params-latest.json")
    args = parser.parse_args()
    raise SystemExit(run(args.out_dir, args.current_params))


if __name__ == "__main__":
    main()
