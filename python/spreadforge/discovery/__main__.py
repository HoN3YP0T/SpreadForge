"""Discovery + validation pipeline entrypoint.

Usage:
    python -m spreadforge.discovery [--out-dir DIR] [--curated PATH]

Pulls current tradable markets from the Gamma API, classifies candidate
relationships, and writes a versioned relationship config for the Rust arb
crate to consume. Never marks a relationship TRADABLE on text similarity
alone - see spreadforge/validation/classify.py.
"""

from __future__ import annotations

import argparse
import asyncio
import logging
import sys

from collections import Counter
from datetime import datetime, timezone

from spreadforge.discovery.gamma_client import GammaClient
from spreadforge.validation.classify import classify_all, neg_risk_event_ids
from spreadforge.validation.config_writer import build_config, write_config
from spreadforge.validation.curated import load_curated_store


def gamma_filters(min_liquidity: float, min_volume: float, include_expired: bool) -> dict:
    filters: dict = {}
    if min_liquidity > 0:
        filters["liquidity_num_min"] = min_liquidity
    if min_volume > 0:
        filters["volume_num_min"] = min_volume
    if not include_expired:
        # Past its end date but not yet closed = awaiting resolution.
        filters["end_date_min"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return filters


def select_top(markets: list, max_markets: int) -> list:
    """The `max_markets` most liquid markets (stable order within ties)."""
    if max_markets <= 0 or len(markets) <= max_markets:
        return markets
    return sorted(markets, key=lambda m: -(m.liquidity_num or 0.0))[:max_markets]


async def run(
    out_dir: str,
    curated_path: str,
    min_liquidity: float = 10_000,
    min_volume: float = 0,
    include_expired: bool = False,
    max_markets: int = 500,
) -> int:
    curated = load_curated_store(curated_path)
    filters = gamma_filters(min_liquidity, min_volume, include_expired)
    async with GammaClient() as client:
        pulled = await client.get_all_current_markets(**filters)
        markets = select_top(pulled, max_markets)
        if len(markets) < len(pulled):
            print(
                f"scope: kept the {len(markets)} most liquid of {len(pulled)} matching markets "
                f"(--max-markets {max_markets})",
                file=sys.stderr,
            )
        # negRisk groups can only be verified complete against their parent
        # event's full market list (inactive placeholders, "Other", closed).
        event_ids = neg_risk_event_ids(markets)
        events_by_id = await client.get_events_by_id(event_ids)

    relationships = classify_all(markets, curated, events_by_id)
    config = build_config(relationships)
    out_path = write_config(config, out_dir)

    tradable = config.tradable()
    by_kind = Counter((r.type.value, r.status.value) for r in relationships)
    legs = [leg for r in tradable for leg in r.legs]
    known_fee = sum(1 for leg in legs if leg.fee_rate_bps is not None)
    print(
        f"filters: {filters or 'none'}",
        file=sys.stderr,
    )
    print(
        f"pulled {len(markets)} markets (+{len(events_by_id)}/{len(event_ids)} negRisk events) "
        f"-> {len(relationships)} relationships ({len(tradable)} TRADABLE, "
        f"{len(relationships) - len(tradable)} NEEDS_REVIEW/REJECTED)",
        file=sys.stderr,
    )
    for (kind, status), n in sorted(by_kind.items()):
        print(f"  {kind:26s} {status:13s} {n}", file=sys.stderr)
    print(
        f"  taker fee rate known for {known_fee}/{len(legs)} tradable legs "
        "(unknown ones are priced at the hot path's conservative default)",
        file=sys.stderr,
    )
    if len(event_ids) != len(events_by_id):
        print(
            f"  WARNING: {len(event_ids) - len(events_by_id)} negRisk event(s) could not be "
            "fetched; their groups were left NEEDS_REVIEW",
            file=sys.stderr,
        )
    print(f"wrote {out_path}", file=sys.stderr)
    return 0


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", default="config/relationships")
    parser.add_argument(
        "--curated", default="spreadforge/validation/curated_relationships.json"
    )
    # Polymarket lists well over 100k open markets (verified 2026-09-24);
    # one feed connection can't usefully watch them all, so discovery is
    # scoped by default to liquid markets that haven't passed their end date.
    parser.add_argument("--min-liquidity", type=float, default=10_000,
                        help="minimum Gamma liquidityNum (USDC); 0 disables (default 10000)")
    parser.add_argument("--min-volume", type=float, default=0,
                        help="minimum lifetime volume (USDC); 0 disables (default 0)")
    parser.add_argument("--include-expired", action="store_true",
                        help="also include open markets past their end date (awaiting resolution)")
    parser.add_argument("--max-markets", type=int, default=500,
                        help="keep only the N most liquid matching markets; 0 = no cap (default 500)")
    args = parser.parse_args()
    logging.basicConfig(level=logging.WARNING, format="%(levelname)s %(name)s: %(message)s")
    raise SystemExit(
        asyncio.run(
            run(
                args.out_dir,
                args.curated,
                min_liquidity=args.min_liquidity,
                min_volume=args.min_volume,
                include_expired=args.include_expired,
                max_markets=args.max_markets,
            )
        )
    )


if __name__ == "__main__":
    main()
