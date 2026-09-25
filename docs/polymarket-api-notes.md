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
- L2 signing needs only HMAC-SHA256 + base64 (`hmac`/`sha2`/`base64` crates,
  already approved) - it does NOT need wallet/EIP-712 signing. L1 (one-time
  API-key derivation) does need EIP-712, and that dependency is still not
  approved - see the execution/gateway.rs note in Phase 5.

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
revisions), `bids[]`, `asks[]`, `hash`, `timestamp`), `price_change`
(`priceChanges[]` with `tokenId`, `price`, `size`, `side`, `hash`, `bestBid`,
`bestAsk`), `last_trade_price`, `tick_size_change`. Client sends `PING`
every 10s.

**Correction, confirmed against a real live connection** (2026-09-20,
while building the orchestrator loop now in `rust/orchestrator` - see
`docs/complete-guide.md` Section 4): the docs text above undersold how
wrong the discriminator field actually was. A real `book` message from
production has **`"event_type": "book"`**, not `"type": "book"` - the docs
research above only ever wrote `type` and never actually flagged that as
uncertain, so this was a real bug, not just an unverified assumption.
Likewise the real `price_change` message uses **`"price_changes"`**
(snake_case), not `"priceChanges"`. Both are fixed in
`rust/feed/src/wire.rs` (`#[serde(tag = "event_type", ...)]`, and
`price_changes` as the primary field name with `priceChanges` kept as a
defensive alias), each with a test built from the real captured payload,
not a hand-written guess. `asset_id` (not `tokenId`) is confirmed correct
as the primary key name for a `book` event, exactly as the alias already
assumed. `tokenId`/`bestBid`/`bestAsk` inside `price_change` items were
*not* re-confirmed this way (production sent `asset_id`/`best_bid`/
`best_ask` instead in the one capture taken - `best_bid`/`best_ask` aren't
modeled in `PriceChangeItem` yet, harmless since unknown fields are
ignored, but worth adding if that data turns out to be useful).
`last_trade_price`/`tick_size_change`'s message shapes remain entirely
unverified against a live message - only `book` and `price_change` were
seen in the one capture window used.

**REST order book snapshot** — `docs.polymarket.com/api-reference/market-data/get-order-book`.
`GET /book?token_id=...` on `https://clob.polymarket.com`, response
`OrderBookSummary { market, asset_id, timestamp, hash, bids[{price,size}],
asks[{price,size}], min_order_size, tick_size, neg_risk, last_trade_price }`.
Batch: `POST /books` with `[{"token_id": "..."}, ...]`, documented cap of
500 tokens per request. Implemented in `rust/feed/src/rest.rs` and
`rust/feed/src/wire.rs`.

**Authenticated order/trade history (for reconciliation)** —
`docs.polymarket.com/developers/CLOB/clients/methods-l2`.
`GET /data/orders` (query: `asset_id`, `id`, `market`) → order objects with
`id, market, asset_id, owner, maker_address, side, price, original_size,
size_matched, outcome, order_type, status, associate_trades, created_at,
expiration`. `GET /data/order/{ORDER_ID}` for one order. `GET /data/trades`
(query: `id`, `market`, `asset_id`, `maker_address`, `after`, `before`) →
trade objects with `id, market, asset_id, owner, maker_address,
taker_order_id, side, trader_side, price, size, outcome, status,
fee_rate_bps, bucket_index, transaction_hash, maker_orders[], match_time,
last_update`. Both require the L2 auth headers. Implemented in
`rust/recon/src/wire.rs` and `rust/recon/src/client.rs`.

## Verified live during the 2026-09-24/25 audit

Each of these was checked against production and is relied on in code:

- **Market WS URL** - the channel lives at `/ws/market`; the bare `/ws`
  root returns HTTP 404. (`.env.example` used to document `/ws`; the Rust
  side now also appends `/market` to a bare `/ws` URL.)
- **`price_change` carries `best_bid`/`best_ask` after each item.** A book
  rebuilt locally from a snapshot plus deltas matched them on 550/552
  items across 25 busy markets; the two "mismatches" were empty sides,
  which the exchange reports as `"0"` (bid) / `"1"` (ask). `FeedEngine`
  uses this as a per-update consistency check and resyncs on mismatch.
  Every `price_change` observed carried items for *both* assets of the
  market, and a top-level `timestamp` (unix ms, string).
- **Gamma pagination** - `/markets` silently caps `limit` at 100 rows and
  rejects `offset` beyond ~2000 with `422 "offset too large, use
  /markets/keyset for deeper pagination"`. `/markets/keyset` takes the same
  filters plus `after_cursor` and returns `{"markets": [...],
  "next_cursor": ...}`; walking it produced no duplicates.
- **Market count** - well over 100,000 markets are open (`active=true,
  closed=false`); `liquidity_num_min`, `volume_num_min` and
  `end_date_min` filters are honored, e.g. ~10,400 markets have
  `liquidityNum >= 10000`.
- **Fees** - every market carries `feesEnabled` and, when enabled, a
  `feeSchedule` like `{"exponent": 1, "rate": 0.04, "takerOnly": true,
  "rebateRate": 0.25}` (rates seen: 0.03-0.07; `feeType` e.g.
  `politics_fees`). The docs formula `fee = shares * rate * p * (1 - p)`,
  rounded to 5 dp, matches `rust/arb/src/fees.rs`. Discovery records each
  market's rate on its legs; an unknown rate is priced at 7% (the highest
  documented category rate), never at a lower guess.
- **negRisk events are frequently not exhaustive as listed.** E.g.
  "Democratic Presidential Nominee 2028" (`negRiskAugmented: true`) had
  128 markets: 53 active, 74 inactive placeholders, and an inactive
  "Other" (`negRiskOther: true`). Buying YES on the active ones is not a
  guaranteed $1. `/events/{id}` returns the full market list, including
  inactive and closed markets; resolved-NO closed markets show
  `outcomePrices ["0","1"]`.
- **`acceptingOrders`** is present on every market; discovery skips markets
  that aren't accepting orders.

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
- **Fee formula** (now largely resolved - see "Verified live" above; the
  per-market rate is read from Gamma, and the formula was confirmed on the
  current docs page). Original note: one doc page states `fee = shares * feeRate * price *
  (1-price)`, maker-side always zero, category-based `feeRate` (0-0.07).
  A separate official SDK source (`py-clob-client`'s `OrderArgs`) describes a
  `fee_rate_bps` field as "charged to the order maker, charged on proceeds,"
  which reads inconsistently with "makers are never charged." These two
  sources were reached through an automated fetch-and-summarize tool and
  were not read byte-for-byte against the primary HTML/source, so **do not
  hardcode a fee formula from this note**. Phase 4/5 implementation must
  pull `feeRateBps` per-market from the live API response and treat the
  documented formula as provisional until cross-checked against real fill
  data in PAPER mode. `rust/arb/src/fees.rs` implements the formula as an
  overridable parameter for exactly this reason.
- **Whether a dry-run/order-check endpoint exists** for SHADOW mode was not
  found in the pages reached. Phase 10 may need to implement SHADOW as
  "state machine runs, orders built and signed, but the final submit call is
  skipped and a synthetic ack is used" rather than relying on an exchange-side
  simulation endpoint — confirm before building it.
- Exact current Exchange contract addresses (standard vs negRisk) — verify
  at Phase 5/10 implementation time, not from this note.
- **L2 HMAC signature construction in `rust/recon/src/client.rs` is
  self-consistent but NOT verified against a real Polymarket server
  response** (the secret is now decoded as URL-safe base64, as the official
  `py-clob-client` does, with standard base64 as a fallback) - no official test vector was found in the pages reached, and
  no live authenticated call was made (this project never places live
  orders or calls authenticated endpoints against production). Before this
  client is used against real credentials, confirm the exact request-path
  format (with or without query string) and the exact secret-decoding step
  against the official `py-clob-client` signing implementation.
- **Data API positions endpoint** (`data-api.polymarket.com`) - the docs
  page returned no extractable content when fetched. `rust/recon` derives
  position state from `GET /data/orders` + `GET /data/trades` instead
  (netting fills), which is sufficient for reconciliation but should be
  cross-checked against the dedicated positions endpoint if/when its schema
  can be confirmed.

## Sources consulted

- https://docs.polymarket.com/developers/CLOB/authentication
- https://docs.polymarket.com/trading/orders/create
- https://docs.polymarket.com/trading/place-orders.md
- https://docs.polymarket.com/trading/fees.md
- https://docs.polymarket.com/api-reference/markets/list-markets
- https://docs.polymarket.com/api-reference/market-data/get-order-book
- https://docs.polymarket.com/developers/CLOB/websocket/market-channel
- https://docs.polymarket.com/developers/CLOB/clients/methods-l2
- https://github.com/Polymarket/agents/blob/main/agents/polymarket/gamma.py
- https://github.com/Polymarket/py-clob-client (clob_types.py, order_builder/constants.py)
