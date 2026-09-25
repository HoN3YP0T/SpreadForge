"""Env-var based configuration for the Python cold path.

Mirrors the env var names in the repo-root `.env.example`. No secret ever has
a default value here; missing required secrets fail fast at startup.
"""

from __future__ import annotations

import os
from dataclasses import dataclass
from pathlib import Path


def _load_dotenv_if_present() -> None:
    """Best-effort .env loader; never overrides real environment variables."""
    try:
        from dotenv import load_dotenv
    except ImportError:
        return
    env_path = Path(__file__).resolve().parents[2] / ".env"
    if env_path.exists():
        load_dotenv(dotenv_path=env_path, override=False)


_load_dotenv_if_present()


@dataclass(frozen=True)
class Settings:
    polymarket_gamma_api_url: str
    polymarket_clob_api_url: str
    polymarket_clob_ws_url: str
    polymarket_api_key: str | None
    polymarket_api_secret: str | None
    polymarket_api_passphrase: str | None
    polygon_rpc_url: str | None
    polymarket_funder_address: str | None
    database_url: str

    @classmethod
    def from_env(cls) -> "Settings":
        return cls(
            polymarket_gamma_api_url=os.environ.get(
                "POLYMARKET_GAMMA_API_URL", "https://gamma-api.polymarket.com"
            ),
            polymarket_clob_api_url=os.environ.get(
                "POLYMARKET_CLOB_API_URL", "https://clob.polymarket.com"
            ),
            polymarket_clob_ws_url=os.environ.get(
                "POLYMARKET_CLOB_WS_URL", "wss://ws-subscriptions-clob.polymarket.com/ws/market"
            ),
            polymarket_api_key=os.environ.get("POLYMARKET_API_KEY"),
            polymarket_api_secret=os.environ.get("POLYMARKET_API_SECRET"),
            polymarket_api_passphrase=os.environ.get("POLYMARKET_API_PASSPHRASE"),
            polygon_rpc_url=os.environ.get("POLYGON_RPC_URL"),
            polymarket_funder_address=os.environ.get("POLYMARKET_FUNDER_ADDRESS"),
            database_url=os.environ.get(
                "DATABASE_URL", "postgresql://localhost:5432/spreadforge"
            ),
        )

    def require_trading_credentials(self) -> None:
        """Call before any authenticated request; raises if secrets are absent."""
        missing = [
            name
            for name, val in (
                ("POLYMARKET_API_KEY", self.polymarket_api_key),
                ("POLYMARKET_API_SECRET", self.polymarket_api_secret),
                ("POLYMARKET_API_PASSPHRASE", self.polymarket_api_passphrase),
            )
            if not val
        ]
        if missing:
            raise RuntimeError(
                f"missing required trading credentials in environment: {', '.join(missing)}"
            )
