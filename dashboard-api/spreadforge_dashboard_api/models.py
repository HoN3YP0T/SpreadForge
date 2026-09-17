"""Request/response shapes for the dashboard API.

`CommandRequest` mirrors the Rust bridge's `CommandRequest{actor, command}`
exactly (see rust/dashboard-bridge/src/server.rs) - `command` is passed
through to the bridge untouched (as a dict matching `DashboardCommand`'s
`#[serde(tag = "type")]` encoding), so this service never has to keep a
parallel copy of the command enum in sync.
"""

from __future__ import annotations

from typing import Any

from pydantic import BaseModel, Field


class CommandRequest(BaseModel):
    actor: str = Field(..., min_length=1, description="Identity of whoever/whatever issued the command")
    command: dict[str, Any] = Field(..., description="A DashboardCommand, tagged by its 'type' field")


class CommandResponse(BaseModel):
    command_version: int
    accepted: bool
    reason: str | None = None
    account_id: str | None = None


class HealthResponse(BaseModel):
    api: bool
    bridge: bool
