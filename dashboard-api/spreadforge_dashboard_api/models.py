"""Request/response shapes for the dashboard API.

`CommandRequest` mirrors the Rust bridge's `CommandRequest{actor, command}`
exactly (see rust/dashboard-bridge/src/server.rs) - `command` is passed
through to the bridge untouched (as a dict matching `DashboardCommand`'s
`#[serde(tag = "type")]` encoding), so this service never has to keep a
parallel copy of the command enum in sync.
"""

from __future__ import annotations

from typing import Any

from pydantic import BaseModel, Field, field_validator


class CommandRequest(BaseModel):
    actor: str = Field(
        ..., min_length=1, max_length=128, description="Identity of whoever/whatever issued the command"
    )
    command: dict[str, Any] = Field(..., description="A DashboardCommand, tagged by its 'type' field")

    @field_validator("command")
    @classmethod
    def _has_type(cls, v: dict[str, Any]) -> dict[str, Any]:
        if not isinstance(v.get("type"), str) or not v["type"]:
            raise ValueError("command must carry a non-empty string 'type'")
        return v


class CommandResponse(BaseModel):
    command_version: int
    accepted: bool
    reason: str | None = None
    account_id: str | None = None


class HealthResponse(BaseModel):
    api: bool
    bridge: bool
    # Analytics database reachable (analytics routes return 503 otherwise).
    database: bool
