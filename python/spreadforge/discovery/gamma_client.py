"""Client for Polymarket's Gamma API (public market/event metadata, no auth).

Base URL and query params verified against
https://docs.polymarket.com/api-reference/markets/list-markets and the
official Polymarket/agents reference client on 2026-09-17.

Pagination (verified live 2026-09-24): Gamma silently caps ``limit`` at 100
rows per page, and refuses ``offset`` beyond ~2000 ("offset too large, use
/markets/keyset for deeper pagination"). The previous client asked for 500
and stopped at the first "short" page - always the first one - so discovery
only ever saw 100 markets. Markets are now read through the keyset endpoint
(``after_cursor`` -> ``next_cursor``), falling back to offset paging (until
an empty page) only if that endpoint is unavailable.
"""

from __future__ import annotations

import asyncio
import logging
from typing import Any

import httpx

from spreadforge.discovery.models import Event, Market

logger = logging.getLogger(__name__)

DEFAULT_GAMMA_URL = "https://gamma-api.polymarket.com"
# The server-side maximum; asking for more returns 100 anyway.
DEFAULT_PAGE_SIZE = 100
_RETRY_STATUS = {429, 500, 502, 503, 504}
_MAX_ATTEMPTS = 4
_EVENT_FETCH_CONCURRENCY = 8


class GammaClient:
    def __init__(
        self,
        base_url: str = DEFAULT_GAMMA_URL,
        timeout: float = 15.0,
        retry_base_delay: float = 0.5,
    ) -> None:
        self._client = httpx.AsyncClient(base_url=base_url, timeout=timeout)
        self._retry_base_delay = retry_base_delay

    async def __aenter__(self) -> "GammaClient":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()

    async def close(self) -> None:
        await self._client.aclose()

    async def _get_json(self, path: str, params: dict[str, Any] | None = None) -> Any:
        """GET with bounded retries on transient failures (transport errors,
        429, 5xx). Anything else - or the final failed attempt - raises."""
        for attempt in range(1, _MAX_ATTEMPTS + 1):
            try:
                resp = await self._client.get(path, params=params)
                if resp.status_code in _RETRY_STATUS and attempt < _MAX_ATTEMPTS:
                    raise httpx.HTTPStatusError(
                        f"retryable status {resp.status_code}", request=resp.request, response=resp
                    )
                resp.raise_for_status()
                return resp.json()
            except (httpx.TransportError, httpx.HTTPStatusError) as exc:
                retryable = isinstance(exc, httpx.TransportError) or (
                    exc.response.status_code in _RETRY_STATUS
                )
                if not retryable or attempt == _MAX_ATTEMPTS:
                    raise
                delay = self._retry_base_delay * 2 ** (attempt - 1)
                logger.warning("Gamma %s failed (%s); retry %d in %.1fs", path, exc, attempt, delay)
                await asyncio.sleep(delay)
        raise RuntimeError("unreachable")  # pragma: no cover

    async def get_markets_page(
        self, *, limit: int = DEFAULT_PAGE_SIZE, offset: int = 0, **params: Any
    ) -> list[Market]:
        query = {"limit": limit, "offset": offset, **params}
        data = await self._get_json("/markets", params=query)
        return [Market.model_validate(m) for m in data]

    async def _paginate(self, fetch, page_size: int, max_pages: int, **params: Any) -> list:
        items: list = []
        seen: set[str] = set()
        offset = 0
        for _ in range(max_pages):
            page = await fetch(limit=page_size, offset=offset, **params)
            if not page:
                break
            for item in page:
                # Offset paging over a live, changing list can repeat rows
                # across page boundaries - keep the first copy only.
                if item.id not in seen:
                    seen.add(item.id)
                    items.append(item)
            offset += len(page)
        else:
            logger.warning("stopped paginating after max_pages=%d; results may be incomplete", max_pages)
        return items

    async def get_markets_keyset_page(
        self, *, limit: int = DEFAULT_PAGE_SIZE, cursor: str | None = None, **params: Any
    ) -> tuple[list[Market], str | None]:
        query: dict[str, Any] = {"limit": limit, **params}
        if cursor:
            query["after_cursor"] = cursor
        data = await self._get_json("/markets/keyset", params=query)
        markets = [Market.model_validate(m) for m in data.get("markets", [])]
        return markets, data.get("next_cursor") or None

    async def get_all_current_markets(
        self,
        *,
        page_size: int = DEFAULT_PAGE_SIZE,
        max_pages: int = 1000,
        **extra_filters: Any,
    ) -> list[Market]:
        """Pull every active, non-closed, order-book-enabled market matching
        ``extra_filters`` (Gamma query params, e.g. ``liquidity_num_min``).

        Verified live: there are well over 100k open markets, so an
        unfiltered pull is only bounded by ``max_pages``."""
        filters = dict(active=True, closed=False, archived=False, enableOrderBook=True, **extra_filters)
        try:
            return await self._paginate_keyset(page_size, max_pages, **filters)
        except httpx.HTTPStatusError as exc:
            if exc.response.status_code != 404:
                raise
            logger.warning("/markets/keyset unavailable; falling back to offset paging")
        return await self._paginate(self.get_markets_page, page_size, max_pages, **filters)

    async def _paginate_keyset(self, page_size: int, max_pages: int, **params: Any) -> list[Market]:
        markets: list[Market] = []
        seen: set[str] = set()
        cursor: str | None = None
        for _ in range(max_pages):
            page, cursor = await self.get_markets_keyset_page(limit=page_size, cursor=cursor, **params)
            for m in page:
                if m.id not in seen:
                    seen.add(m.id)
                    markets.append(m)
            if not page or not cursor:
                break
        else:
            logger.warning("stopped paginating after max_pages=%d; results may be incomplete", max_pages)
        return markets

    async def get_events_page(
        self, *, limit: int = DEFAULT_PAGE_SIZE, offset: int = 0, **params: Any
    ) -> list[Event]:
        query = {"limit": limit, "offset": offset, **params}
        data = await self._get_json("/events", params=query)
        return [Event.model_validate(e) for e in data]

    async def get_all_current_events(
        self, *, page_size: int = DEFAULT_PAGE_SIZE, max_pages: int = 1000
    ) -> list[Event]:
        return await self._paginate(
            self.get_events_page,
            page_size,
            max_pages,
            active=True,
            closed=False,
            archived=False,
        )

    async def get_event(self, event_id: str) -> Event:
        """One event with its *complete* market list - including inactive
        placeholder and closed markets, which is exactly what a
        completeness check needs."""
        return Event.model_validate(await self._get_json(f"/events/{event_id}"))

    async def get_events_by_id(self, event_ids: list[str]) -> dict[str, Event]:
        """Fetch several events concurrently (bounded). An event that fails
        to fetch is simply absent from the result - callers must treat a
        missing event as "unverifiable", never as "fine"."""
        sem = asyncio.Semaphore(_EVENT_FETCH_CONCURRENCY)
        out: dict[str, Event] = {}

        async def one(eid: str) -> None:
            async with sem:
                try:
                    out[eid] = await self.get_event(eid)
                except (httpx.HTTPError, ValueError) as exc:
                    logger.warning("could not fetch event %s: %s", eid, exc)

        await asyncio.gather(*(one(e) for e in dict.fromkeys(event_ids)))
        return out
