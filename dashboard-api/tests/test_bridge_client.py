import pytest
import respx
from httpx import Response

from spreadforge_dashboard_api.bridge_client import BridgeClient, BridgeError


@pytest.mark.asyncio
async def test_send_command_returns_bridge_response_verbatim():
    client = BridgeClient("http://127.0.0.1:8100", "ws://127.0.0.1:8100/ws/events")
    try:
        with respx.mock(assert_all_called=True) as mock:
            mock.post("http://127.0.0.1:8100/command").mock(
                return_value=Response(
                    200,
                    json={
                        "command_version": 3,
                        "outcome": {"accepted": False, "reason": "x exceeds ceiling", "account_id": None},
                    },
                )
            )
            result = await client.send_command("operator", {"type": "Pause"})
        assert result["command_version"] == 3
        assert result["outcome"]["accepted"] is False
        assert result["outcome"]["reason"] == "x exceeds ceiling"
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_send_command_raises_bridge_error_when_unreachable():
    client = BridgeClient("http://127.0.0.1:8100", "ws://127.0.0.1:8100/ws/events")
    try:
        with respx.mock(assert_all_called=True) as mock:
            mock.post("http://127.0.0.1:8100/command").mock(return_value=Response(500))
            with pytest.raises(BridgeError):
                await client.send_command("operator", {"type": "Pause"})
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_get_state_returns_bridge_snapshot_verbatim():
    client = BridgeClient("http://127.0.0.1:8100", "ws://127.0.0.1:8100/ws/events")
    try:
        with respx.mock(assert_all_called=True) as mock:
            mock.get("http://127.0.0.1:8100/state").mock(
                return_value=Response(
                    200,
                    json={
                        "trading_status": "PAUSED",
                        "strategy_thresholds": {},
                        "live_mode_unlocked": False,
                        "command_version": 3,
                        "accounts": [],
                    },
                )
            )
            result = await client.get_state()
        assert result["command_version"] == 3
        assert result["accounts"] == []
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_get_state_raises_bridge_error_when_unreachable():
    client = BridgeClient("http://127.0.0.1:8100", "ws://127.0.0.1:8100/ws/events")
    try:
        with respx.mock(assert_all_called=True) as mock:
            mock.get("http://127.0.0.1:8100/state").mock(return_value=Response(500))
            with pytest.raises(BridgeError):
                await client.get_state()
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_health_false_when_unreachable():
    client = BridgeClient("http://127.0.0.1:8100", "ws://127.0.0.1:8100/ws/events")
    try:
        with respx.mock(assert_all_called=True) as mock:
            mock.get("http://127.0.0.1:8100/health").mock(return_value=Response(500))
            assert await client.health() is False
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_health_true_on_200():
    client = BridgeClient("http://127.0.0.1:8100", "ws://127.0.0.1:8100/ws/events")
    try:
        with respx.mock(assert_all_called=True) as mock:
            mock.get("http://127.0.0.1:8100/health").mock(return_value=Response(200))
            assert await client.health() is True
    finally:
        await client.aclose()
