"""Env-var based configuration, matching the pattern in
python/spreadforge/common/config.py. No secret ever has a default value.
"""

from __future__ import annotations

import os
from dataclasses import dataclass


def _load_dotenv_if_present() -> None:
    try:
        from dotenv import load_dotenv
    except ImportError:
        return
    load_dotenv(override=False)


_load_dotenv_if_present()


def _csv_env(name: str) -> list[str]:
    return [v.strip() for v in os.environ.get(name, "").split(",") if v.strip()]


@dataclass(frozen=True)
class Settings:
    bridge_url: str
    bridge_ws_url: str
    bind_host: str
    bind_port: int
    database_url: str

    @staticmethod
    def extra_allowed_hosts() -> list[str]:
        """Additional Host header values to accept besides loopback names
        (comma-separated ``DASHBOARD_API_ALLOWED_HOSTS``) - e.g. a private
        tunnel hostname. Loopback-only is the default and the norm."""
        return _csv_env("DASHBOARD_API_ALLOWED_HOSTS")

    @staticmethod
    def extra_allowed_origins() -> list[str]:
        """Additional browser origins allowed to open /ws/events
        (comma-separated ``DASHBOARD_API_ALLOWED_ORIGINS``)."""
        return _csv_env("DASHBOARD_API_ALLOWED_ORIGINS")

    @classmethod
    def from_env(cls) -> "Settings":
        bind_host = os.environ.get("DASHBOARD_API_BIND_HOST", "127.0.0.1")
        if bind_host not in ("127.0.0.1", "localhost", "::1"):
            raise RuntimeError(
                f"refusing to start: DASHBOARD_API_BIND_HOST={bind_host!r} is not a "
                "loopback address. The dashboard API may only listen on "
                "localhost/internal interfaces per this project's network-exposure "
                "constraint."
            )
        return cls(
            bridge_url=os.environ.get("DASHBOARD_BRIDGE_URL", "http://127.0.0.1:8100"),
            bridge_ws_url=os.environ.get("DASHBOARD_BRIDGE_WS_URL", "ws://127.0.0.1:8100/ws/events"),
            bind_host=bind_host,
            bind_port=int(os.environ.get("DASHBOARD_API_BIND_PORT", "8000")),
            database_url=os.environ.get("DATABASE_URL", "postgresql://localhost:5432/spreadforge"),
        )
