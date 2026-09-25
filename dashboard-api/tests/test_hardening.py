"""Error mapping, security guards, and analytics honesty."""

import uuid

import pytest
import respx
from fastapi.testclient import TestClient
from httpx import Response
from sqlalchemy import create_engine, text
from starlette.websockets import WebSocketDisconnect

from spreadforge.common.db import normalize_database_url
from spreadforge_dashboard_api.main import app, origin_allowed


def test_a_command_the_bridge_cannot_parse_is_a_422_with_its_reason_not_a_502():
    with respx.mock(assert_all_called=True) as mock:
        mock.post("http://127.0.0.1:8100/command").mock(
            return_value=Response(422, text="Failed to deserialize the JSON body: unknown variant `Nope`")
        )
        with TestClient(app) as client:
            resp = client.post("/api/command", json={"actor": "ops", "command": {"type": "Nope"}})
    assert resp.status_code == 422
    assert "unknown variant" in resp.json()["detail"]


def test_command_shape_is_validated_before_reaching_the_bridge():
    with TestClient(app) as client:
        no_type = client.post("/api/command", json={"actor": "ops", "command": {"label": "x"}})
        long_actor = client.post("/api/command", json={"actor": "x" * 129, "command": {"type": "Pause"}})
    assert no_type.status_code == 422
    assert long_actor.status_code == 422


def test_a_non_loopback_host_header_is_refused():
    with TestClient(app) as client:
        resp = client.get("/health", headers={"host": "evil.example.com"})
    assert resp.status_code == 400


def test_origin_guard():
    assert origin_allowed(None)
    assert origin_allowed("http://127.0.0.1:5173")
    assert origin_allowed("http://localhost:5173")
    assert not origin_allowed("https://evil.example.com")
    assert not origin_allowed("http://127.0.0.1.evil.example.com")
    assert not origin_allowed("null")


def test_a_cross_origin_websocket_is_refused():
    with TestClient(app) as client:
        with pytest.raises(WebSocketDisconnect):
            with client.websocket_connect(
                "/ws/events", headers={"origin": "https://evil.example.com"}
            ) as ws:
                ws.receive_text()


def test_the_client_is_told_when_the_bridge_stream_is_unavailable(monkeypatch):
    # Point the relay at a port nothing listens on (port 1 is privileged and
    # unused), so a locally running bridge can't make this pass by accident.
    # The relay must tell the client the bridge is unreachable, not just drop.
    monkeypatch.setenv("DASHBOARD_BRIDGE_WS_URL", "ws://127.0.0.1:1/ws/events")
    with TestClient(app) as client:
        with client.websocket_connect("/ws/events") as ws:
            notice = ws.receive_json()
    assert notice["type"] == "StreamError"
    assert "bridge" in notice["message"]


def test_status_and_books_are_proxied():
    with respx.mock(assert_all_called=True) as mock:
        mock.get("http://127.0.0.1:8100/status").mock(return_value=Response(200, json={"trading_status": "PAUSED"}))
        mock.get("http://127.0.0.1:8100/books").mock(return_value=Response(200, json=[]))
        mock.get("http://127.0.0.1:8100/relationships").mock(
            return_value=Response(404, json={"error": "no relationships loaded"})
        )
        with TestClient(app) as client:
            assert client.get("/api/status").json()["trading_status"] == "PAUSED"
            assert client.get("/api/books").json() == []
            assert client.get("/api/relationships").status_code == 404


def test_health_reports_the_database():
    with respx.mock() as mock:
        mock.get("http://127.0.0.1:8100/health").mock(return_value=Response(200, text="ok"))
        with TestClient(app) as client:
            body = client.get("/health").json()
    assert body["bridge"] is True
    assert "database" in body


def test_an_unreachable_database_is_a_503_not_a_500():
    with TestClient(app) as client:
        original = app.state.engine
        app.state.engine = create_engine(
            "postgresql+psycopg2://nobody:nothing@127.0.0.1:1/none",
            connect_args={"connect_timeout": 1},
        )
        try:
            resp = client.get("/api/analytics/summary")
        finally:
            app.state.engine.dispose()
            app.state.engine = original
    assert resp.status_code == 503


def test_postgres_urls_are_pinned_to_the_installed_driver():
    assert normalize_database_url("postgresql://u:p@h/db") == "postgresql+psycopg2://u:p@h/db"
    assert normalize_database_url("postgres://u:p@h/db") == "postgresql+psycopg2://u:p@h/db"
    assert normalize_database_url("postgresql+psycopg://u@h/db") == "postgresql+psycopg://u@h/db"


# ---- analytics against real (seeded) Postgres ------------------------------


def _db_reachable() -> bool:
    with TestClient(app) as client:
        try:
            with app.state.engine.connect() as conn:
                conn.execute(text("SELECT 1"))
            return True
        except Exception:  # noqa: BLE001
            return False


needs_db = pytest.mark.skipif(not _db_reachable(), reason="no reachable DATABASE_URL")


@needs_db
def test_empty_windows_report_no_data_instead_of_zero_percent():
    with TestClient(app) as client:
        body = client.get("/api/analytics/summary?days=1").json()
    if body["sample"]["trades_entered"] == 0:
        assert body["paired_execution_rate"] is None
        assert body["leg_loss_rate"] is None
    if body["sample"]["trades_complete"] == 0:
        assert body["avg_captured_edge"] is None
    if body["sample"]["opportunities"] == 0:
        assert body["net_edge"]["mean"] is None


@needs_db
def test_summary_and_daily_pnl_reflect_persisted_trades_exactly():
    version = f"analytics-test-{uuid.uuid4()}"
    account = uuid.uuid4()
    trade_ok, trade_unwound = uuid.uuid4(), uuid.uuid4()
    with TestClient(app) as client:
        engine = app.state.engine
        with engine.begin() as conn:
            conn.execute(text("INSERT INTO accounts (id, label, mode) VALUES (:id, :label, 'PAPER')"),
                         {"id": account, "label": f"acct-{account}"})
            conn.execute(text("INSERT INTO relationships_config_versions VALUES (:v, now(), 1, 1, now())"), {"v": version})
            for tid, state, pnl in [(trade_ok, "COMPLETE", "0.30"), (trade_unwound, "UNWOUND", "-0.10")]:
                conn.execute(
                    text("INSERT INTO trades (id, relationship_id, config_version, mode, final_state, notional, "
                         "realized_pnl, opened_at, closed_at, account_id) VALUES (:id, 'r', :v, 'PAPER', :s, 9.5, "
                         ":pnl, now(), now(), :a)"),
                    {"id": tid, "v": version, "s": state, "pnl": pnl, "a": account},
                )
                conn.execute(
                    text("INSERT INTO orders (id, trade_id, leg, token_id, side, order_type, requested_price, "
                         "requested_size, status, submitted_at) VALUES (:oid, :tid, 1, 't', 'BUY', 'FOK', 0.45, 10, "
                         "'FILLED', now())"),
                    {"oid": f"paper-{tid}", "tid": tid},
                )
                conn.execute(
                    text("INSERT INTO fills (id, order_id, trade_id, token_id, side, price, size, fee, filled_at) "
                         "VALUES (:fid, :oid, :tid, 't', 'BUY', 0.45, 10, 0.05, now())"),
                    {"fid": f"paper-{tid}-0", "oid": f"paper-{tid}", "tid": tid},
                )
        try:
            summary = client.get("/api/analytics/summary?days=1").json()
            daily = client.get("/api/analytics/daily-pnl?days=1").json()
            trades = client.get("/api/analytics/trades?limit=500").json()
        finally:
            with engine.begin() as conn:
                conn.execute(text("DELETE FROM fills WHERE trade_id IN (:a, :b)"), {"a": trade_ok, "b": trade_unwound})
                conn.execute(text("DELETE FROM orders WHERE trade_id IN (:a, :b)"), {"a": trade_ok, "b": trade_unwound})
                conn.execute(text("DELETE FROM trades WHERE id IN (:a, :b)"), {"a": trade_ok, "b": trade_unwound})
                conn.execute(text("DELETE FROM relationships_config_versions WHERE config_version = :v"), {"v": version})
                conn.execute(text("DELETE FROM accounts WHERE id = :id"), {"id": account})

    assert summary["sample"]["trades_entered"] >= 2
    assert summary["paired_execution_rate"] is not None
    assert 0 < summary["paired_execution_rate"] < 1
    today = daily[-1]
    assert today["trade_count"] >= 2
    assert isinstance(today["realized_pnl"], str)  # decimal string, not a float
    ours = [t for t in trades if t["id"] in (str(trade_ok), str(trade_unwound))]
    assert {t["final_state"] for t in ours} == {"COMPLETE", "UNWOUND"}
    assert all(t["account_label"] == f"acct-{account}" for t in ours)
    assert all(t["fees"] == "0.050000" for t in ours)
