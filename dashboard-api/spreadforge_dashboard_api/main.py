"""The FastAPI app. Two jobs only:

1. Forward dashboard-originated commands to dashboard-bridge (the sole
   validated/atomic/audited mutation path) and relay its live event stream
   to browser clients - never a second write path, never a local decision
   about accept/reject.
2. Serve historical analytics by calling python/spreadforge/analytics
   directly against Postgres - read-only, no hot-path/account state touched.
"""

from __future__ import annotations

import logging
from contextlib import asynccontextmanager
from typing import AsyncIterator

from fastapi import FastAPI, HTTPException, Query, WebSocket, WebSocketDisconnect
from fastapi.middleware.cors import CORSMiddleware

from spreadforge.common.db import make_engine
from spreadforge.common.config import Settings as ColdPathSettings

from . import analytics
from .bridge_client import BridgeClient, BridgeError
from .config import Settings
from .models import CommandRequest, CommandResponse, HealthResponse

logger = logging.getLogger("spreadforge_dashboard_api")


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


app = FastAPI(title="SpreadForge Dashboard API", lifespan=lifespan)

# Loopback-only per the network-exposure constraint: the frontend dev server
# (also localhost) is the only expected browser origin.
app.add_middleware(
    CORSMiddleware,
    allow_origin_regex=r"http://(127\.0\.0\.1|localhost)(:\d+)?",
    allow_methods=["*"],
    allow_headers=["*"],
)


@app.get("/health", response_model=HealthResponse)
async def health() -> HealthResponse:
    bridge_ok = await app.state.bridge.health()
    return HealthResponse(api=True, bridge=bridge_ok)


@app.post("/api/command", response_model=CommandResponse)
async def post_command(request: CommandRequest) -> CommandResponse:
    """The single mutation route. Validates request *shape* only (pydantic,
    above) - actor/hard-limit/schema validation against live state is the
    bridge's job, and this handler forwards its response verbatim, accepted
    or rejected, without editorializing."""
    try:
        result = await app.state.bridge.send_command(request.actor, request.command)
    except BridgeError as exc:
        logger.error("dashboard-bridge unreachable: %s", exc)
        raise HTTPException(status_code=502, detail=str(exc)) from exc
    logger.info(
        "command actor=%s type=%s accepted=%s version=%s",
        request.actor,
        request.command.get("type"),
        result.get("outcome", {}).get("accepted"),
        result.get("command_version"),
    )
    outcome = result.get("outcome", {})
    return CommandResponse(
        command_version=result["command_version"],
        accepted=outcome.get("accepted", False),
        reason=outcome.get("reason"),
        account_id=outcome.get("account_id"),
    )


@app.get("/api/state")
async def get_state() -> dict:
    """First-paint snapshot; the frontend calls this once on load then
    switches entirely to /ws/events for live updates."""
    try:
        return await app.state.bridge.get_state()
    except BridgeError as exc:
        raise HTTPException(status_code=502, detail=str(exc)) from exc


@app.websocket("/ws/events")
async def ws_events(websocket: WebSocket) -> None:
    """Relays the bridge's live event stream to this browser client -
    no polling, and no state held here beyond the open sockets: this
    process is a pass-through, not a second copy of hot-path state."""
    await websocket.accept()
    try:
        async for message in app.state.bridge.stream_events():
            await websocket.send_text(message)
    except WebSocketDisconnect:
        return
    except Exception as exc:  # bridge connection dropped, socket error, etc.
        logger.warning("event relay stopped: %s", exc)
        try:
            await websocket.close()
        except Exception:
            pass


@app.get("/api/analytics/summary")
async def analytics_summary() -> dict:
    return analytics.summary(app.state.engine)


@app.get("/api/analytics/daily-pnl")
async def analytics_daily_pnl(days: int = Query(30, ge=1, le=365)) -> list[dict]:
    return analytics.daily_pnl(app.state.engine, days=days)


@app.get("/api/analytics/trades")
async def analytics_trades(limit: int = Query(50, ge=1, le=500)) -> list[dict]:
    return analytics.recent_trades(app.state.engine, limit=limit)
