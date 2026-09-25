"""The only way this service talks to Rust state: HTTP to dashboard-bridge's
POST /command (the single validated/atomic/audited command path) and read
routes, plus a WebSocket subscription to its GET /ws/events relay. Nothing
here bypasses the bridge - there is no direct Postgres write or in-process
call into any Rust crate from this service.
"""

from __future__ import annotations

from typing import Any, AsyncIterator

import httpx
import websockets


class BridgeError(Exception):
    """The bridge itself is unreachable or failed (5xx, network error, bad
    JSON) - distinct from a command being validly rejected (a normal
    `accepted: false` response, not an exception)."""


class BridgeRequestRejected(Exception):
    """The bridge refused the request itself (4xx) - e.g. a command whose
    JSON doesn't match any `DashboardCommand` shape. The bridge's own
    message is kept so the operator sees what was wrong with the input,
    instead of a misleading "bridge unreachable"."""

    def __init__(self, status_code: int, detail: str) -> None:
        super().__init__(detail)
        self.status_code = status_code
        self.detail = detail


class BridgeClient:
    def __init__(self, bridge_url: str, bridge_ws_url: str, timeout: float = 10.0) -> None:
        self._bridge_url = bridge_url.rstrip("/")
        self._bridge_ws_url = bridge_ws_url
        self._http = httpx.AsyncClient(timeout=timeout)

    async def aclose(self) -> None:
        await self._http.aclose()

    async def _request(self, method: str, path: str, **kwargs: Any) -> Any:
        try:
            resp = await self._http.request(method, f"{self._bridge_url}{path}", **kwargs)
        except httpx.HTTPError as exc:
            raise BridgeError(f"dashboard-bridge unreachable: {exc}") from exc
        if 400 <= resp.status_code < 500:
            raise BridgeRequestRejected(resp.status_code, resp.text.strip() or resp.reason_phrase)
        if resp.status_code >= 500:
            raise BridgeError(f"dashboard-bridge returned {resp.status_code}: {resp.text.strip()[:500]}")
        try:
            return resp.json()
        except ValueError as exc:
            raise BridgeError(f"dashboard-bridge returned invalid JSON for {path}") from exc

    async def send_command(self, actor: str, command: dict[str, Any]) -> dict[str, Any]:
        """POSTs to the bridge and returns its JSON response verbatim - the
        bridge is the sole source of truth for accepted/rejected+reason,
        this method never second-guesses it."""
        result = await self._request("POST", "/command", json={"actor": actor, "command": command})
        if not isinstance(result, dict) or "command_version" not in result or "outcome" not in result:
            raise BridgeError("dashboard-bridge returned an unexpected /command response shape")
        return result

    async def get_state(self) -> dict[str, Any]:
        """A full, secrets-free snapshot of current bridge state for a
        dashboard client's first paint (and re-sync after a reconnect)."""
        return await self._request("GET", "/state")

    async def get_json(self, path: str) -> Any:
        """Read-only passthrough for the bridge's other GET routes
        (/status, /books, /relationships)."""
        return await self._request("GET", path)

    async def health(self) -> bool:
        try:
            resp = await self._http.get(f"{self._bridge_url}/health")
            return resp.status_code == 200
        except httpx.HTTPError:
            return False

    async def stream_events(self) -> AsyncIterator[str]:
        """Yields raw JSON text frames from the bridge's event relay until
        the bridge closes the connection or it fails (the caller decides
        what to tell its own client)."""
        async with websockets.connect(
            self._bridge_ws_url, open_timeout=10, ping_interval=20, ping_timeout=20
        ) as ws:
            async for message in ws:
                yield message if isinstance(message, str) else message.decode()
