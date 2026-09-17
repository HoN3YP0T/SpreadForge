import respx
from fastapi.testclient import TestClient
from httpx import Response

from spreadforge_dashboard_api.main import app


def test_health_reports_bridge_down_when_unreachable():
    with respx.mock(assert_all_called=True) as mock:
        mock.get("http://127.0.0.1:8100/health").mock(return_value=Response(500))
        with TestClient(app) as client:
            resp = client.get("/health")
    assert resp.status_code == 200
    body = resp.json()
    assert body["api"] is True
    assert body["bridge"] is False


def test_command_forwards_to_bridge_and_returns_its_outcome_verbatim():
    with respx.mock(assert_all_called=True) as mock:
        mock.post("http://127.0.0.1:8100/command").mock(
            return_value=Response(
                200,
                json={
                    "command_version": 7,
                    "outcome": {"accepted": True, "reason": None, "account_id": None},
                },
            )
        )
        with TestClient(app) as client:
            resp = client.post(
                "/api/command",
                json={"actor": "operator@example.com", "command": {"type": "Pause"}},
            )
    assert resp.status_code == 200
    body = resp.json()
    assert body == {
        "command_version": 7,
        "accepted": True,
        "reason": None,
        "account_id": None,
    }


def test_command_rejection_is_not_an_http_error():
    """A validly rejected command (bad limits, LIVE lock, etc.) is a normal
    200 with accepted: false - only bridge unreachability is a 5xx."""
    with respx.mock(assert_all_called=True) as mock:
        mock.post("http://127.0.0.1:8100/command").mock(
            return_value=Response(
                200,
                json={
                    "command_version": 8,
                    "outcome": {
                        "accepted": False,
                        "reason": "max_position_notional 5000 exceeds platform ceiling 1000",
                        "account_id": None,
                    },
                },
            )
        )
        with TestClient(app) as client:
            resp = client.post(
                "/api/command",
                json={
                    "actor": "operator@example.com",
                    "command": {"type": "AccountSetLimits", "account_id": "not-checked-here", "limits": {}},
                },
            )
    assert resp.status_code == 200
    assert resp.json()["accepted"] is False
    assert "exceeds platform ceiling" in resp.json()["reason"]


def test_command_returns_502_when_bridge_unreachable():
    with respx.mock(assert_all_called=True) as mock:
        mock.post("http://127.0.0.1:8100/command").mock(return_value=Response(500))
        with TestClient(app) as client:
            resp = client.post(
                "/api/command",
                json={"actor": "operator@example.com", "command": {"type": "Pause"}},
            )
    assert resp.status_code == 502


def test_state_forwards_bridge_snapshot():
    with respx.mock(assert_all_called=True) as mock:
        mock.get("http://127.0.0.1:8100/state").mock(
            return_value=Response(
                200,
                json={
                    "trading_status": "RUNNING",
                    "strategy_thresholds": {},
                    "live_mode_unlocked": False,
                    "command_version": 5,
                    "accounts": [],
                },
            )
        )
        with TestClient(app) as client:
            resp = client.get("/api/state")
    assert resp.status_code == 200
    assert resp.json()["command_version"] == 5
    assert resp.json()["trading_status"] == "RUNNING"


def test_state_returns_502_when_bridge_unreachable():
    with respx.mock(assert_all_called=True) as mock:
        mock.get("http://127.0.0.1:8100/state").mock(return_value=Response(500))
        with TestClient(app) as client:
            resp = client.get("/api/state")
    assert resp.status_code == 502


def test_analytics_summary_returns_shape_even_with_empty_tables():
    with TestClient(app) as client:
        resp = client.get("/api/analytics/summary")
    assert resp.status_code == 200
    body = resp.json()
    assert "net_edge" in body
    assert "paired_execution_rate" in body
    assert "partial_fill_rate" in body


def test_analytics_daily_pnl_returns_list():
    with TestClient(app) as client:
        resp = client.get("/api/analytics/daily-pnl")
    assert resp.status_code == 200
    assert isinstance(resp.json(), list)


def test_analytics_trades_returns_list():
    with TestClient(app) as client:
        resp = client.get("/api/analytics/trades")
    assert resp.status_code == 200
    assert isinstance(resp.json(), list)
