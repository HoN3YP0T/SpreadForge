# SpreadForge

Polymarket CLOB spread-arbitrage system: a Rust hot path (feed, book state, arb
math, execution, risk) and a Python cold path (discovery, relationship
validation, backtesting, analytics, adaptive parameter tuning). The two
runtimes only ever communicate through versioned parameter files/config and a
shared Postgres instance — never a live RPC call from the hot path.

## Layout

```
rust/
  common/       shared types (ids, Price/Size, Side, Mode) — RAM-only
  feed/         WS client + REST snapshot bootstrap, sequence validation, resync
  book/         in-memory order book per token
  arb/          relationship-aware arb detection, VWAP depth-walked pricing
  execution/    FOUND->VALIDATE->APPROVE->LEG1->LEG2->HEDGED->COMPLETE state machine
  risk/         hard pre-trade checks + multi-level kill switch
  recon/        REST reconciliation against exchange-reported state
  bin/hotpath/  binary wiring the above together

python/
  spreadforge/
    discovery/    pull Polymarket markets
    validation/   relationship classification + resolution-rule verification
    backtest/     replay against recorded book data
    analytics/    net edge, fill rates, slippage, P&L, latency, throughput
    optimizer/    adaptive parameter tuning -> versioned parameter file
    common/       env-var config shared by the above
  tests/

sql/migrations/  Postgres schema (opportunities, orders, fills, P&L, latency)
```

## Status

- [x] **Phase 1** — repo scaffold: Rust workspace + Python package compile/import
      and their placeholder tests pass. Config is env-var based
      (`.env.example` has placeholder names only).
- [x] **Phase 2** — Python discovery (Gamma API client) + relationship
      validation (`YES_NO_COMPLEMENT`/`MULTI_OUTCOME_EXHAUSTIVE` structural,
      `VERIFIED_EQUIVALENT`/`VERIFIED_CONDITIONAL` human-curated only, text
      similarity never auto-validates) + versioned config writer. See
      `docs/polymarket-api-notes.md` for verified vs. unverified API details.
- [x] **Phase 3** — Rust book state (`book/`: `BTreeMap`-backed levels,
      depth-walked VWAP cost, never midpoint) + feed (`feed/`: WS wire
      parsing, REST snapshot bootstrap/resync, exponential backoff with
      jitter). Polymarket's WS feed exposes no exchange sequence number, so
      gap handling is REST-resync-on-{initial-connect, reconnect,
      unknown-token, staleness-timeout} rather than sequence-number replay
      - see `docs/polymarket-api-notes.md`. Parsing/book-state/backoff logic
      is unit tested (23 new tests); the live WS connect/reconnect loop was
      not exercised against production in this session - see Phase 11 for
      the planned replay-capture test.
- [x] **Phase 4** — Rust arb detection (`arb/`): loads the Phase 2
      relationship config, indexes TRADABLE relationships by token so
      `recompute_for_token` only evaluates relationships touching the
      token that changed. Net Edge = settlement value − Σ depth-walked
      VWAP leg cost − taker fees − modeled slippage buffer − safety buffer;
      every leg cost comes from `BookStore::vwap_cost`, never a best-price
      or midpoint shortcut (explicit test: a thin book that "looks"
      profitable at best-price kills the trade once VWAP-walked). Fee
      formula is flagged provisional per `docs/polymarket-api-notes.md`
      and is a swappable, versioned parameter, not a hardcoded constant.
      Scope note: only the order-book-executable "buy every leg" direction
      is implemented; the on-chain mint-and-sell direction is out of scope.
      16 new tests (46 total in the workspace).
- [ ] Phase 5 — Rust execution state machine
- [ ] Phase 6 — Rust risk module
- [ ] Phase 7 — Reconciliation
- [ ] Phase 8 — Cold path Postgres + Python jobs
- [ ] Phase 9 — Capital scaling pure function
- [ ] Phase 10 — Modes + LIVE gating
- [ ] Phase 11 — Full test suite (integration, replay, fault-injection, kill-switch)

## Running

Rust:
```
cd rust && cargo build --workspace && cargo test --workspace
```

Python:
```
cd python && python3 -m venv .venv && source .venv/bin/activate
pip install -e ".[dev]"
pytest -q
```

## Modes

`DISCOVERY | MONITOR | PAPER | SHADOW | LIVE`, selected via `SPREADFORGE_MODE`.
`LIVE` will refuse to start without both a `--confirm-live` CLI flag and a
signed risk-limits file present (Phase 10).

## Secrets

All secrets are environment variables only. `.env.example` documents the
required names with placeholder values; `.env` itself is gitignored and must
never be committed.
