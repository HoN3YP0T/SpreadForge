# Polymarket CLOB V2 API notes (verified 2026-09-17)

Working notes from live research against official docs (`docs.polymarket.com`)
and official GitHub source (`github.com/Polymarket/*`). Re-verify before
relying on anything marked "unconfirmed" below when Phase 3/4/5 build on it.

## Confirmed with reasonable confidence

**Auth (L1/L2)** — `docs.polymarket.com/developers/CLOB/authentication`
- L1: EIP-712 typed-data signature (`ClobAuthDomain`, version `1`, chainId `137`)
  over a `ClobAuth` message (signer address, unix timestamp, nonce, fixed
  attestation string), signed with the trading wallet's private key.
- Submit L1 sig to `POST /auth/api-key` (create) or `GET /auth/derive-api-key`
  (retrieve existing) to get `{apiKey, secret, passphrase}`.
- L2 (per-request): `message = timestamp + HTTP_METHOD + request_path + body`,
  HMAC-SHA256 with the `secret`, URL-safe base64 with padding.
- Required headers on every authenticated request: `POLY_ADDRESS`,
  `POLY_SIGNATURE`, `POLY_TIMESTAMP`, `POLY_API_KEY`, `POLY_PASSPHRASE`.
- Read-only endpoints (orderbook, prices, spreads) and the Gamma API need no auth.

**Order types** — GTC (default, rests until filled/cancelled), GTD (expires
at a given unix timestamp), FOK (fill entirely now or cancel), FAK (fill what
you can now, cancel remainder). `orderType` is a top-level field alongside
the signed order, not part of the EIP-712 struct.

**EIP-712 Order struct** (Exchange contract) — fields: `salt`, `maker`,
`signer`, `tokenId`, `makerAmount`, `takerAmount`, `side`, `signatureType`,
`timestamp`, `metadata`, `builder`. Domain: name "Polymarket CTF Exchange",
version "2", chainId 137. Two verifying contracts depending on market type:
standard vs negative-risk (negRisk) markets use different Exchange
addresses — **must re-fetch the exact current addresses from
`docs.polymarket.com` / the official SDK constants at implementation time**,
do not hardcode from this note. For BUY: `makerAmount = price*size` (USDC,
6dp), `takerAmount = size` (shares). For SELL: reversed.

**Gamma API (market/event discovery, no auth)** — base
`https://gamma-api.polymarket.com`, `GET /markets`, `GET /events`.
Key market fields confirmed against both docs and
`github.com/Polymarket/agents/blob/main/agents/polymarket/gamma.py`:
`id`, `conditionId`, `question`, `description`, `slug`, `outcomes` (JSON
string, parse twice), `clobTokenIds` (JSON string, parse twice — index order
matches `outcomes` order), `umaResolutionStatus`, `negRisk`, `active`,
`closed`, `enableOrderBook`, `groupItemTitle`. `negRiskMarketID` groups
markets that are mutually-exclusive-and-exhaustive under one on-chain
NegRiskAdapter — this is the structural basis for
`MULTI_OUTCOME_EXHAUSTIVE` relationships in `spreadforge/validation/classify.py`.

**WebSocket market channel** — `wss://ws-subscriptions-clob.polymarket.com/ws/market`.
Subscribe: `{"assets_ids": [...], "type": "market"}`. Message types: `book`
(full snapshot: `market`, `tokenId` (called `asset_id` in some docs
revisions — **verify exact key name against a live message before Phase 3**),
`bids[]`, `asks[]`, `hash`, `timestamp`), `price_change` (`priceChanges[]`
with `tokenId`, `price`, `size`, `side`, `hash`, `bestBid`, `bestAsk`),
`last_trade_price`, `tick_size_change`. Client sends `PING` every 10s.

## Explicitly NOT verified / needs re-check before use

- **No monotonic sequence number in the WS feed.** Docs only surface a
  `hash` field on `book`/`price_change` messages, described as being for
  "change verification," not an incrementing counter. The task's
  "sequence-number validation, automatic resync on gap" requirement (Phase 3)
  cannot be satisfied with an exchange-provided sequence number as initially
  assumed — the design instead must: (a) assign a local monotonic counter per
  message *received*, (b) treat any gap in that local counter as a signal to
  re-fetch the REST snapshot (`GET /book?token_id=...`) rather than a true
  protocol-level gap, and (c) use the `hash` field to verify the rebuilt
  local book matches server state after applying deltas, falling back to a
  full REST resnapshot on mismatch. This is a deliberate deviation from the
  original assumption and is called out again in Phase 3's report.
- **Fee formula.** One doc page states `fee = shares * feeRate * price *
  (1-price)`, maker-side always zero, category-based `feeRate` (0-0.07).
  A separate official SDK source (`py-clob-client`'s `OrderArgs`) describes a
  `fee_rate_bps` field as "charged to the order maker, charged on proceeds,"
  which reads inconsistently with "makers are never charged." These two
  sources were reached through an automated fetch-and-summarize tool and
  were not read byte-for-byte against the primary HTML/source, so **do not
  hardcode a fee formula from this note**. Phase 4/5 implementation must
  pull `feeRateBps` per-market from the live API response and treat the
  documented formula as provisional until cross-checked against real fill
  data in PAPER mode.
- **`GET /book` REST snapshot exact response shape** — not yet fetched
  directly; needed before Phase 3's feed bootstrap and resync path.
- **Whether a dry-run/order-check endpoint exists** for SHADOW mode was not
  found in the pages reached. Phase 10 may need to implement SHADOW as
  "state machine runs, orders built and signed, but the final submit call is
  skipped and a synthetic ack is used" rather than relying on an exchange-side
  simulation endpoint — confirm before building it.
- Exact current Exchange contract addresses (standard vs negRisk) — verify
  at Phase 5 implementation time, not from this note.

## Sources consulted

- https://docs.polymarket.com/developers/CLOB/authentication
- https://docs.polymarket.com/trading/orders/create
- https://docs.polymarket.com/trading/place-orders.md
- https://docs.polymarket.com/trading/fees.md
- https://docs.polymarket.com/api-reference/markets/list-markets
- https://docs.polymarket.com/developers/CLOB/websocket/market-channel
- https://github.com/Polymarket/agents/blob/main/agents/polymarket/gamma.py
- https://github.com/Polymarket/py-clob-client (clob_types.py, order_builder/constants.py)
