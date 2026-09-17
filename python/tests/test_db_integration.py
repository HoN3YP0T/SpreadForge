"""Integration test against a real Postgres instance running the actual
0001_initial_schema.sql migration. Skips gracefully if no DB is reachable
(e.g. in an environment without a local Postgres) rather than failing the
whole suite - the schema itself is verified separately by applying the
migration directly with psql (see the phase report).
"""

from __future__ import annotations

import os

import pandas as pd
import pytest
from sqlalchemy import text

from spreadforge.analytics.metrics import fees_total, paired_execution_rate
from spreadforge.common.db import make_engine, session_scope
from spreadforge.common.config import Settings

TEST_DATABASE_URL = os.environ.get(
    "SPREADFORGE_TEST_DATABASE_URL",
    "postgresql://postgres:postgres@127.0.0.1:5432/spreadforge_test",
)


@pytest.fixture(scope="module")
def engine():
    settings = Settings(
        polymarket_gamma_api_url="",
        polymarket_clob_api_url="",
        polymarket_clob_ws_url="",
        polymarket_api_key=None,
        polymarket_api_secret=None,
        polymarket_api_passphrase=None,
        polygon_rpc_url=None,
        polymarket_funder_address=None,
        database_url=TEST_DATABASE_URL,
    )
    eng = make_engine(settings)
    try:
        with eng.connect() as conn:
            conn.execute(text("SELECT 1"))
    except Exception as exc:  # pragma: no cover - environment dependent
        pytest.skip(f"no reachable test Postgres instance: {exc}")
    yield eng
    eng.dispose()


@pytest.fixture(autouse=True)
def clean_tables(engine):
    with session_scope(engine) as session:
        for table in ["fills", "orders", "latency_stages", "reconciliation_corrections", "trades", "opportunities", "relationships_config_versions"]:
            session.execute(text(f"DELETE FROM {table}"))
    yield


def test_full_trade_lifecycle_round_trips_through_postgres(engine):
    with session_scope(engine) as session:
        session.execute(
            text(
                "INSERT INTO relationships_config_versions "
                "(config_version, generated_at, relationship_count, tradable_count) "
                "VALUES ('v1', now(), 1, 1)"
            )
        )
        opp_id = session.execute(
            text(
                "INSERT INTO opportunities "
                "(relationship_id, config_version, detected_at, probe_size, total_leg_cost, "
                " fees, slippage_buffer, safety_buffer, settlement_value_total, net_edge) "
                "VALUES ('rel_1', 'v1', now(), 10, 9.5, 0.1, 0.05, 0.05, 10, 0.3) RETURNING id"
            )
        ).scalar()

        trade_id = "11111111-1111-1111-1111-111111111111"
        session.execute(
            text(
                "INSERT INTO trades (id, relationship_id, config_version, opportunity_id, mode, "
                "final_state, notional, realized_pnl, opened_at, closed_at) "
                "VALUES (:id, 'rel_1', 'v1', :opp_id, 'PAPER', 'COMPLETE', 950.0, 30.0, now(), now())"
            ),
            {"id": trade_id, "opp_id": opp_id},
        )

        session.execute(
            text(
                "INSERT INTO orders (id, trade_id, leg, token_id, side, order_type, "
                "requested_price, requested_size, status, submitted_at, acked_at) "
                "VALUES ('order-1', :trade_id, 1, 'tok-yes', 'BUY', 'GTC', 0.45, 10, 'FILLED', now(), now())"
            ),
            {"trade_id": trade_id},
        )
        session.execute(
            text(
                "INSERT INTO fills (id, order_id, trade_id, token_id, side, price, size, fee, filled_at) "
                "VALUES ('fill-1', 'order-1', :trade_id, 'tok-yes', 'BUY', 0.45, 10, 0.05, now())"
            ),
            {"trade_id": trade_id},
        )

    trades_df = pd.read_sql("SELECT * FROM trades", engine)
    fills_df = pd.read_sql("SELECT * FROM fills", engine)

    assert len(trades_df) == 1
    assert paired_execution_rate(trades_df) == 1.0
    assert fees_total(fills_df) == pytest.approx(0.05)


def test_reconciliation_correction_is_durably_logged(engine):
    with session_scope(engine) as session:
        session.execute(
            text(
                "INSERT INTO reconciliation_corrections "
                "(checked_at, correction_type, token_id, local_was, corrected_to) "
                "VALUES (now(), 'POSITION_CORRECTED', 'tok-yes', 15, 10)"
            )
        )
    df = pd.read_sql("SELECT * FROM reconciliation_corrections", engine)
    assert len(df) == 1
    assert df.loc[0, "correction_type"] == "POSITION_CORRECTED"
