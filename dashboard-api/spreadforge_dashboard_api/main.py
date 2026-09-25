"""The FastAPI app. Two jobs only:

1. Forward dashboard-originated commands to dashboard-bridge (the sole
   validated/atomic/audited mutation path) and relay its live event stream
   and read-only state to browser clients - never a second write path,
   never a local decision about accept/reject.
2. Serve historical analytics by calling python/spreadforge/analytics
   directly against Postgres - read-only, no hot-path/account state touched.

Security: loopback-only (enforced in config.py) *and* guarded against a
browser being turned against it - requests whose Host isn't a loopback
name (DNS rebinding) are refused, and WebSocket connections from a
non-loopback Origin are refused (browsers don't apply CORS to WebSockets,
so without this any website could read the live trading feed).
"""

from __future__ import annotations

import asyncio
import json
import logging
from contextlib import asynccontextmanager
from datetime import datetime, timezone
from typing import Any, AsyncIterator, Callable
from urllib.parse import urlsplit

from fastapi import FastAPI, HTTPException, Query, WebSocket, WebSocketDisconnect
from fastapi.concurrency import run_in_threadpool
from fastapi.middleware.cors import CORSMiddleware
from fastapi.middleware.trustedhost import TrustedHostMiddleware
from sqlalchemy import text
from sqlalchemy.exc import SQLAlchemyError

from spreadforge.common.config import Settings as ColdPathSettings
from spreadforge.common.db import make_engine

from . import analytics
from .bridge_client import BridgeClient, BridgeError, BridgeRequestRejected
from .config import Settings
from .models import CommandRequest, CommandResponse, HealthResponse

logger = logging.getLogger("spreadforge_dashboard_api")

LOOPBACK_HOSTS = ["127.0.0.1", "localhost", "::1", "[::1]"]


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    settings = Settings.from_env()
    app.state.settings = settings
    app.state.bridge = BridgeClient(settings.bridge_url, settings.bridge_ws_url)
    # DATABASE_URL is read by both this service's Settings and the cold
    # path's Settings, so this reuses the same Postgres connection the
    # analytics module already reads from - no separate DB config path.
    app.state.engine = make_engine(ColdPathSettings.from_env())
    try:
        yield
    finally:
        await app.state.bridge.aclose()
        app.state.engine.dispose()


app = FastAPI(title="SpreadForge Dashboard API", lifespan=lifespan)

# Loopback-only per the network-exposure constraint: the frontend dev server
# (also localhost) is the only expected browser origin.
app.add_middleware(
    CORSMiddleware,
    allow_origin_regex=r"http://(127\.0\.0\.1|localhost|\[::1\])(:\d+)?",
    allow_methods=["GET", "POST"],
    allow_headers=["content-type"],
)
app.add_middleware(TrustedHostMiddleware, allowed_hosts=LOOPBACK_HOSTS + Settings.extra_allowed_hosts())


def origin_allowed(origin: str | None) -> bool:
    """No Origin (non-browser client) or a loopback http(s) origin."""
    if origin is None:
        return True
    if origin in Settings.extra_allowed_origins():
        return True
    parts = urlsplit(origin)
    return parts.scheme in ("http", "https") and parts.hostname in ("127.0.0.1", "localhost", "::1")


# ---- health ------------------------------------------------------------------


def _db_ok() -> bool:
    try:
        with app.state.engine.connect() as conn:
            conn.execute(text("SELECT 1"))
        return True
    except SQLAlchemyError:
        return False


@app.get("/health", response_model=HealthResponse)
async def health() -> HealthResponse:
    bridge_ok = await app.state.bridge.health()
    try:
        db_ok = await asyncio.wait_for(run_in_threadpool(_db_ok), timeout=3)
    except asyncio.TimeoutError:
        db_ok = False
    return HealthResponse(api=True, bridge=bridge_ok, database=db_ok)


# ---- commands + bridge reads -------------------------------------------------


@app.post("/api/command", response_model=CommandResponse)
async def post_command(request: CommandRequest) -> CommandResponse:
    """The single mutation route. Validates request *shape* only - hard
    limits and live-state validation are the bridge's job, and its verdict
    is returned verbatim: a rejected command is a normal 200 with
    ``accepted: false``; a command the bridge can't even parse is a 422
    with the bridge's own explanation; only an unreachable/failing bridge
    is a 502."""
    try:
        result = await app.state.bridge.send_command(request.actor, request.command)
    except BridgeRequestRejected as exc:
        raise HTTPException(status_code=422, detail=f"bridge rejected the request: {exc.detail}") from exc
    except BridgeError as exc:
        logger.error("dashboard-bridge unreachable: %s", exc)
        raise HTTPException(status_code=502, detail=str(exc)) from exc
    outcome = result.get("outcome") or {}
    logger.info(
        "command actor=%s type=%s accepted=%s version=%s",
        request.actor,
        request.command.get("type"),
        outcome.get("accepted"),
        result.get("command_version"),
    )
    return CommandResponse(
        command_version=result["command_version"],
        accepted=bool(outcome.get("accepted", False)),
        reason=outcome.get("reason"),
        account_id=outcome.get("account_id"),
    )


async def _bridge_get(path: str) -> Any:
    try:
        return await app.state.bridge.get_json(path)
    except BridgeRequestRejected as exc:
        raise HTTPException(status_code=exc.status_code, detail=exc.detail) from exc
    except BridgeError as exc:
        raise HTTPException(status_code=502, detail=str(exc)) from exc


@app.get("/api/state")
async def get_state() -> dict:
    """Snapshot for first paint and for re-sync after the event stream
    reconnects or reports lag; everything else arrives on /ws/events."""
    try:
        return await app.state.bridge.get_state()
    except (BridgeError, BridgeRequestRejected) as exc:
        raise HTTPException(status_code=502, detail=str(exc)) from exc


@app.get("/api/status")
async def get_status() -> dict:
    return await _bridge_get("/status")


@app.get("/api/books")
async def get_books() -> list:
    return await _bridge_get("/books")


@app.get("/api/relationships")
async def get_relationships() -> dict:
    return await _bridge_get("/relationships")


# ---- live event relay --------------------------------------------------------


def _stream_notice(kind: str, message: str) -> str:
    return json.dumps({"type": kind, "message": message, "at": datetime.now(timezone.utc).isoformat()})


@app.websocket("/ws/events")
async def ws_events(websocket: WebSocket) -> None:
    """Relays the bridge's live event stream to this browser client - no
    polling, no state held here beyond the open sockets. If the bridge
    connection fails, the client is told why (a ``StreamError`` frame)
    before the socket closes, so the UI can show the cause rather than a
    bare "reconnecting". A client that goes away is noticed immediately
    (not only on the next relayed event), releasing its bridge connection.
    """
    if not origin_allowed(websocket.headers.get("origin")):
        logger.warning("refused /ws/events from origin %r", websocket.headers.get("origin"))
        await websocket.close(code=1008)
        return
    await websocket.accept()

    async def pump() -> None:
        async for message in app.state.bridge.stream_events():
            await websocket.send_text(message)

    async def watch_client() -> None:
        while True:
            msg = await websocket.receive()
            if msg["type"] == "websocket.disconnect":
                return

    relay = asyncio.create_task(pump())
    watcher = asyncio.create_task(watch_client())
    done, pending = await asyncio.wait({relay, watcher}, return_when=asyncio.FIRST_COMPLETED)
    for task in pending:
        task.cancel()
    if watcher in done:
        return  # client left; relay cancelled
    exc = relay.exception() if not relay.cancelled() else None
    reason = f"bridge event stream ended: {exc}" if exc else "bridge event stream closed"
    if exc and not isinstance(exc, WebSocketDisconnect):
        logger.warning("event relay stopped: %s", exc)
    try:
        await websocket.send_text(_stream_notice("StreamError", reason))
        await websocket.close(code=1011)
    except Exception:  # noqa: BLE001 - client already gone
        pass


# ---- analytics (synchronous DB work, run off the event loop) ------------------


async def _analytics(fn: Callable[..., Any], *args: Any) -> Any:
    """pandas/SQLAlchemy calls block; running them inline in an async route
    would stall every WebSocket relay on this process for the duration of
    the query. A database failure is a 503 with the reason, not a 500."""
    try:
        return await run_in_threadpool(fn, app.state.engine, *args)
    except SQLAlchemyError as exc:
        logger.error("analytics query failed: %s", exc)
        raise HTTPException(
            status_code=503, detail=f"analytics database unavailable: {exc.__class__.__name__}"
        ) from exc


@app.get("/api/analytics/summary")
async def analytics_summary(days: int = Query(30, ge=1, le=365)) -> dict:
    return await _analytics(analytics.summary, days)


@app.get("/api/analytics/daily-pnl")
async def analytics_daily_pnl(days: int = Query(30, ge=1, le=365)) -> list[dict]:
    return await _analytics(analytics.daily_pnl, days)


@app.get("/api/analytics/trades")
async def analytics_trades(limit: int = Query(50, ge=1, le=500)) -> list[dict]:
    return await _analytics(analytics.recent_trades, limit)
