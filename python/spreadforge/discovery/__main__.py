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
import sys

from spreadforge.discovery.gamma_client import GammaClient
from spreadforge.validation.classify import classify_all
from spreadforge.validation.config_writer import build_config, write_config
from spreadforge.validation.curated import load_curated_store


async def run(out_dir: str, curated_path: str) -> int:
    curated = load_curated_store(curated_path)
    async with GammaClient() as client:
        markets = await client.get_all_current_markets()

    relationships = classify_all(markets, curated)
    config = build_config(relationships)
    out_path = write_config(config, out_dir)

    tradable = len(config.tradable())
    needs_review = len(relationships) - tradable
    print(
        f"pulled {len(markets)} markets -> {len(relationships)} relationships "
        f"({tradable} TRADABLE, {needs_review} NEEDS_REVIEW/REJECTED)",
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
    args = parser.parse_args()
    raise SystemExit(asyncio.run(run(args.out_dir, args.curated)))


if __name__ == "__main__":
    main()
