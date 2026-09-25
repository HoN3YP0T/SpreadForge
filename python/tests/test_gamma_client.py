import httpx
import pytest
import respx

from spreadforge.discovery.gamma_client import GammaClient


def _market(i: int) -> dict:
    return {
        "id": str(i),
        "conditionId": f"0x{i:04x}",
        "question": f"Market {i}?",
        "description": f"Resolves YES if event {i} happens.",
        "outcomes": '["Yes", "No"]',
        "clobTokenIds": f'["{i}00", "{i}01"]',
        "active": True,
        "closed": False,
        "enableOrderBook": True,
        "negRisk": False,
    }


@pytest.mark.asyncio
async def test_get_markets_page_parses_response():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        mock.get("/markets").respond(json=[_market(1), _market(2)])
        async with GammaClient() as client:
            markets = await client.get_markets_page(limit=10, offset=0)
    assert len(markets) == 2
    assert markets[0].condition_id == "0x0001"


@pytest.mark.asyncio
async def test_get_all_current_markets_follows_the_keyset_cursor_to_the_end():
    # Verified live: /markets refuses offsets beyond ~2000, so deep
    # pagination must use /markets/keyset's cursor.
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        route = mock.get("/markets/keyset")
        route.side_effect = [
            httpx.Response(200, json={"markets": [_market(i) for i in range(100)], "next_cursor": "c1"}),
            httpx.Response(200, json={"markets": [_market(i) for i in range(100, 150)], "next_cursor": "c2"}),
            httpx.Response(200, json={"markets": [], "next_cursor": None}),
        ]
        async with GammaClient() as client:
            markets = await client.get_all_current_markets()
    assert len(markets) == 150
    cursors = [call.request.url.params.get("after_cursor") for call in route.calls]
    assert cursors == [None, "c1", "c2"]


@pytest.mark.asyncio
async def test_offset_fallback_does_not_stop_at_a_server_capped_page():
    # Gamma caps pages at 100 regardless of `limit`: a page shorter than
    # requested must NOT be treated as the last one (the old client stopped
    # after the first 100 markets).
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        mock.get("/markets/keyset").respond(status_code=404)
        route = mock.get("/markets")
        route.side_effect = [
            httpx.Response(200, json=[_market(i) for i in range(0, 100)]),
            httpx.Response(200, json=[_market(i) for i in range(100, 200)]),
            httpx.Response(200, json=[_market(i) for i in range(200, 250)]),
            httpx.Response(200, json=[]),
        ]
        async with GammaClient(retry_base_delay=0) as client:
            markets = await client.get_all_current_markets(page_size=500)
    assert len(markets) == 250
    offsets = [int(call.request.url.params["offset"]) for call in route.calls]
    assert offsets == [0, 100, 200, 250]


@pytest.mark.asyncio
async def test_rows_repeated_across_pages_are_deduplicated():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        route = mock.get("/markets/keyset")
        route.side_effect = [
            httpx.Response(200, json={"markets": [_market(1), _market(2)], "next_cursor": "c"}),
            httpx.Response(200, json={"markets": [_market(2), _market(3)], "next_cursor": None}),
        ]
        async with GammaClient() as client:
            markets = await client.get_all_current_markets(page_size=2)
    assert [m.id for m in markets] == ["1", "2", "3"]


@pytest.mark.asyncio
async def test_transient_failures_are_retried():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        route = mock.get("/markets")
        route.side_effect = [
            httpx.Response(503),
            httpx.ConnectError("boom"),
            httpx.Response(200, json=[_market(1)]),
        ]
        async with GammaClient(retry_base_delay=0) as client:
            markets = await client.get_markets_page()
    assert len(markets) == 1
    assert route.call_count == 3


@pytest.mark.asyncio
async def test_events_that_fail_to_fetch_are_absent_not_assumed_fine():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        mock.get("/events/1").respond(json={"id": "1", "negRisk": True, "markets": []})
        mock.get("/events/2").respond(status_code=404)
        async with GammaClient(retry_base_delay=0) as client:
            events = await client.get_events_by_id(["1", "2"])
    assert set(events) == {"1"}


@pytest.mark.asyncio
async def test_get_markets_page_raises_on_http_error():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        mock.get("/markets").respond(status_code=500)
        async with GammaClient(retry_base_delay=0) as client:
            with pytest.raises(httpx.HTTPStatusError):
                await client.get_markets_page()


def test_discovery_scoping_filters_and_top_n_selection():
    from spreadforge.discovery.__main__ import gamma_filters, select_top
    from spreadforge.discovery.models import Market

    f = gamma_filters(10_000, 0, include_expired=False)
    assert f["liquidity_num_min"] == 10_000
    assert "volume_num_min" not in f
    assert "end_date_min" in f
    assert gamma_filters(0, 0, include_expired=True) == {}

    ms = [Market.model_validate({**_market(i), "liquidityNum": liq}) for i, liq in enumerate([5, 50, None, 20])]
    top = select_top(ms, 2)
    assert [m.liquidity_num for m in top] == [50, 20]
    assert select_top(ms, 0) == ms
