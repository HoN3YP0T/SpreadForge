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
async def test_get_all_current_markets_paginates_until_short_page():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        route = mock.get("/markets")
        route.side_effect = [
            httpx.Response(200, json=[_market(i) for i in range(3)]),
            httpx.Response(200, json=[_market(i) for i in range(3, 4)]),
        ]
        async with GammaClient() as client:
            markets = await client.get_all_current_markets(page_size=3)
    assert len(markets) == 4


@pytest.mark.asyncio
async def test_get_markets_page_raises_on_http_error():
    with respx.mock(base_url="https://gamma-api.polymarket.com") as mock:
        mock.get("/markets").respond(status_code=500)
        async with GammaClient() as client:
            with pytest.raises(httpx.HTTPStatusError):
                await client.get_markets_page()
