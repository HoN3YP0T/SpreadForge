"""Client for Polymarket's Gamma API (public market/event metadata, no auth).

Base URL and query params verified against
https://docs.polymarket.com/api-reference/markets/list-markets and the
official Polymarket/agents reference client on 2026-09-17.
"""

from __future__ import annotations

from typing import Any

import httpx

from spreadforge.discovery.models import Event, Market

DEFAULT_GAMMA_URL = "https://gamma-api.polymarket.com"
DEFAULT_PAGE_SIZE = 500


class GammaClient:
    def __init__(self, base_url: str = DEFAULT_GAMMA_URL, timeout: float = 15.0) -> None:
        self._client = httpx.AsyncClient(base_url=base_url, timeout=timeout)

    async def __aenter__(self) -> "GammaClient":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()

    async def close(self) -> None:
        await self._client.aclose()

    async def get_markets_page(
        self, *, limit: int = DEFAULT_PAGE_SIZE, offset: int = 0, **params: Any
    ) -> list[Market]:
        query = {"limit": limit, "offset": offset, **params}
        resp = await self._client.get("/markets", params=query)
        resp.raise_for_status()
        return [Market.model_validate(m) for m in resp.json()]

    async def get_all_current_markets(
        self, *, page_size: int = DEFAULT_PAGE_SIZE, max_pages: int = 200
    ) -> list[Market]:
        """Pull every active, non-closed, order-book-enabled market."""
        markets: list[Market] = []
        offset = 0
        for _ in range(max_pages):
            page = await self.get_markets_page(
                limit=page_size,
                offset=offset,
                active=True,
                closed=False,
                archived=False,
                enableOrderBook=True,
            )
            markets.extend(page)
            if len(page) < page_size:
                break
            offset += page_size
        return markets

    async def get_events_page(
        self, *, limit: int = DEFAULT_PAGE_SIZE, offset: int = 0, **params: Any
    ) -> list[Event]:
        query = {"limit": limit, "offset": offset, **params}
        resp = await self._client.get("/events", params=query)
        resp.raise_for_status()
        return [Event.model_validate(e) for e in resp.json()]

    async def get_all_current_events(
        self, *, page_size: int = DEFAULT_PAGE_SIZE, max_pages: int = 200
    ) -> list[Event]:
        events: list[Event] = []
        offset = 0
        for _ in range(max_pages):
            page = await self.get_events_page(
                limit=page_size,
                offset=offset,
                active=True,
                closed=False,
                archived=False,
            )
            events.extend(page)
            if len(page) < page_size:
                break
            offset += page_size
        return events
