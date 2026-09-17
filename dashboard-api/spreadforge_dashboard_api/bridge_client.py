"""The only way this service talks to Rust state: HTTP to dashboard-bridge's
POST /command (the single validated/atomic/audited command path) and a
WebSocket subscription to its GET /ws/events relay. Nothing here bypasses
the bridge - there is no direct Postgres write or in-process call into any
Rust crate from this service.
"""

from __future__ import annotations

from typing import Any, AsyncIterator

import httpx
import websockets


class BridgeError(Exception):
    """Raised when the bridge itself is unreachable - distinct from a
    command being validly rejected (that's a normal `accepted: false`
    response, not an exception)."""


class BridgeClient:
    def __init__(self, bridge_url: str, bridge_ws_url: str, timeout: float = 10.0) -> None:
        self._bridge_url = bridge_url.rstrip("/")
        self._bridge_ws_url = bridge_ws_url
        self._http = httpx.AsyncClient(timeout=timeout)

    async def aclose(self) -> None:
        await self._http.aclose()

    async def send_command(self, actor: str, command: dict[str, Any]) -> dict[str, Any]:
        """POSTs to the bridge and returns its JSON response verbatim - the
        bridge is the sole source of truth for accepted/rejected+reason,
        this method never second-guesses it."""
        try:
            resp = await self._http.post(
                f"{self._bridge_url}/command",
                json={"actor": actor, "command": command},
            )
            resp.raise_for_status()
        except httpx.HTTPError as exc:
            raise BridgeError(f"dashboard-bridge unreachable or errored: {exc}") from exc
        return resp.json()

    async def get_state(self) -> dict[str, Any]:
        """A full, secrets-free snapshot of current bridge state (trading
        status, thresholds, accounts) for a dashboard client's first paint -
        the "fetch once" half of live state push; `stream_events` below is
        the "then subscribe to deltas, never poll" half."""
        try:
            resp = await self._http.get(f"{self._bridge_url}/state")
            resp.raise_for_status()
        except httpx.HTTPError as exc:
            raise BridgeError(f"dashboard-bridge unreachable or errored: {exc}") from exc
        return resp.json()

    async def health(self) -> bool:
        try:
            resp = await self._http.get(f"{self._bridge_url}/health")
            return resp.status_code == 200
        except httpx.HTTPError:
            return False

    async def stream_events(self) -> AsyncIterator[str]:
        """Yields raw JSON text frames from the bridge's event relay,
        forever (reconnecting is the caller's responsibility per
        connection attempt - see routes_ws.py)."""
        async with websockets.connect(self._bridge_ws_url) as ws:
            async for message in ws:
                yield message
