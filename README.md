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
- [x] **Phase 5** — Rust execution state machine (`execution/`):
      `state.rs` is a pure `(State, Event) -> Result<State, TransitionError>`
      table implementing FOUND → VALIDATE → APPROVE → LEG1 → LEG2 → HEDGED →
      COMPLETE, plus a tested path for every failure mode - reject (safe,
      zero exposure), Leg1/Leg2 timeout, Leg1/Leg2 partial fill (Leg2 partial
      supports a top-up retry before falling back to unwind), disappearing
      liquidity before Leg2, and a kill switch/forced unwind that's legal
      from any non-terminal state and routes to `Cancelled` (no exposure) or
      `UnwindInProgress` (exposure exists) accordingly. Every recovery path
      funnels through `UnwindInProgress` -> `Unwound` or `UnwindFailed`
      (residual exposure, must escalate to Phase 6's kill switch - never a
      silent terminal state). `machine.rs` wraps the pure table with an
      append-only transition history and `tracing`-logged latency at every
      stage (feed/detection/risk-check/submit/ack/fill,
      `latency.rs`). `gateway.rs` defines the `OrderGateway` seam and a
      `PaperGateway` that simulates fills against the real book (VWAP-walked,
      GTC/FOK/FAK-aware) with no network exposure, for PAPER mode and
      testing. A live signed-order gateway is intentionally not built yet -
      it needs an EIP-712/secp256k1 signing dependency this project hasn't
      been asked to add; flagged for a dependency decision before Phase 10's
      SHADOW/LIVE wiring. 30 new tests (76 total in the workspace).
- [x] **Phase 6** — Rust risk module (`risk/`): `limits.rs` defines
      `RiskLimits` (max order size, max per-market/per-event exposure, max
      unhedged notional, max unhedged time, max concurrent arb trades, max
      open orders, daily loss limit) as a versioned parameter file - the
      same file Phase 10's LIVE gate requires signed and present.
      `state.rs` tracks live exposure/counters/daily P&L in RAM.
      `checks.rs::pre_trade_check` is a hard blocking gate run before LEG1
      entry - every limit has its own failing-test-when-exceeded case (9
      tests), and daily loss is checked against net P&L so realized gains
      properly offset losses rather than one-way-ratcheting. `kill_switch.rs`
      is multi-level: token-scoped trips (stale book, sequence desync) block
      only relationships touching that token; system-wide trips (API
      failure, reconciliation mismatch, abnormal latency) block every new
      LEG1 entry. Nothing clears a trip automatically - `reset_global`/
      `reset_token` require an explicit operator + reason, both logged.
      23 new tests (99 total in the workspace).
- [x] **Phase 7** — Reconciliation (`recon/`): `auth.rs` implements L2
      HMAC-SHA256 request signing (only needs `hmac`/`sha2`/`base64`, not
      wallet/EIP-712 signing, so this was buildable now) - self-consistent
      and tested for determinism/uniqueness, but NOT verified against a real
      Polymarket server response (no authenticated call was made against
      production - see `docs/polymarket-api-notes.md`). `client.rs` reads
      `GET /data/orders` and `GET /data/trades`; `positions.rs` derives net
      positions from settled trades (the dedicated positions endpoint's
      schema couldn't be confirmed - documented, not guessed).
      `reconcile.rs::reconcile` is a pure diff between local state and
      exchange-reported orders/positions, and `apply_corrections` always
      overwrites local with the exchange's value, logging every correction
      via `tracing::warn` - explicit test proves local state ends up
      matching the exchange exactly (not a blend) and a second reconcile
      pass comes back clean. 18 new tests (117 total in the workspace).
- [x] **Phase 8** — Cold path Postgres + Python jobs:
      `sql/migrations/0001_initial_schema.sql` (opportunities, trades,
      orders, fills, latency_stages, reconciliation_corrections, daily_pnl,
      parameter_versions) - applied against a real local Postgres 16
      instance and round-tripped with real inserts/reads, not just eyeballed
      SQL. `backtest/arb_math.py` + `replay.py` mirror the Rust VWAP/net-edge
      math (documented as the research/backtest copy, not the execution
      authority, and must be kept in sync with Rust by hand) to replay
      recorded book snapshots into historical opportunities.
      `analytics/metrics.py` computes net edge, paired-execution %,
      partial-fill rate, avg captured edge, slippage, fees, leg-loss rate,
      profit factor, max drawdown, capital utilization, latency percentiles,
      and throughput, all as pure pandas transforms. `optimizer/tune.py` is
      a bounded, rule-based adaptive controller (not a trained model - out
      of scope) that nudges slippage/safety-buffer/min-net-edge toward
      realized outcomes, one clamped step per run; `param_writer.py` writes
      the result as a new versioned parameter file, never into Rust's
      runtime state. `optimizer/__main__.py` wires DB -> analytics -> tune
      -> param_writer into one runnable job - smoke-tested end-to-end
      against real seeded Postgres data (25 trades, 20% unwind rate), which
      caught and fixed a real bug: `profit_factor` was only looking at
      `COMPLETE` trades and silently ignoring realized losses from unwound
      trades (now fixed, with a regression test). 37 new Python tests (60
      total; 2 are DB integration tests against the real local Postgres
      instance, auto-skipped if none is reachable).
- [x] **Phase 9** — Capital scaling pure function
      (`risk/src/sizing.rs::position_size`): a pure function of available
      capital, live book depth, current market exposure, and a fixed risk
      fraction. The fixed-fraction term grows linearly with capital, but
      the result is always the minimum of that term and three independent
      caps (exposure headroom, live depth, `max_order_size`) - so as
      capital scales up, one of those caps eventually binds and size
      plateaus rather than continuing to scale 1:1 with capital. Explicit
      test: a 100x increase in capital produces a 1x increase in size once
      capped, alongside a separate test proving size *does* scale linearly
      below the cap, plus each binding-constraint case (depth-limited,
      exposure-limited, already-at-limit -> zero, negative/zero inputs ->
      zero not negative). 10 new tests (127 Rust tests total; 187 across
      the whole workspace with Python's 60).
- [x] **Phase 10** — Modes + LIVE gating: `common::Mode` (Phase 1) plus
      `risk/src/live_gate.rs::gate_startup` - the single gate every startup
      path goes through. Non-LIVE modes are always ungated (they never
      place real orders). LIVE requires both `--confirm-live` AND a
      `SignedRiskLimits` file whose HMAC-SHA256 signature (over the
      canonical JSON of `RiskLimits`, keyed by an operator-held signing key
      that's never embedded in the file itself) verifies - each requirement
      is independently necessary (flag-only, file-only, wrong-key, and
      tampered-file cases all have their own tests). Wired into
      `bin/hotpath`'s actual CLI (`clap`, `--mode`/`--confirm-live`/
      `--risk-limits-file`, `SPREADFORGE_RISK_SIGNING_KEY` env var) and
      manually verified end-to-end by running the real binary: discovery
      mode starts with no flags; LIVE refuses with no flag, refuses with
      the flag but no file, refuses with a wrong signing key, refuses with
      a tampered (re-signed-looking but altered) file, and starts only
      with a validly signed file + the flag together. 8 new tests (135
      Rust tests total; 195 across the whole workspace).
- [x] **Phase 11** — Full test suite, on top of the ~170 module-level unit
      tests accumulated through Phases 1-10:
      - **Integration** (`execution/tests/integration.rs`, 4 tests): risk
        gate -> state machine -> `PaperGateway` -> risk bookkeeping wired
        together for a full paired-execution happy path, a reject that
        never touches the gateway, a disappearing-liquidity unwind, and a
        reconciliation mismatch that trips the kill switch and blocks new
        LEG1 entries until an explicit reset.
      - **Replay** (`feed/tests/replay_capture.rs`): replays a
        recorded-format capture fixture through the real
        parse -> convert -> `apply_book_event` pipeline (not a
        reimplementation) and asserts reconstructed book state, including
        a price_change for a never-snapshotted token surfacing as the
        gap-requiring-resync case. Explicitly documented as a synthetic
        fixture (no live Polymarket connection was made), not an actual
        recording.
      - **Fault injection**: dropped connection
        (`feed/tests/dropped_connection.rs`) runs `FeedEngine` against a
        real local WebSocket server that accepts-then-immediately-closes
        repeatedly, proving the reconnect-with-backoff loop actually
        recovers - this test caught and fixed a real bug (`ThreadRng` held
        across `.await` points made `FeedEngine::run`'s future `!Send`,
        which would have broken `tokio::spawn`ing it on a multi-threaded
        runtime in the real binary). Sequence gap is covered by the replay
        test above plus `BookStore`'s `UnknownToken` unit tests. Partial
        fill, reject, and reconciliation mismatch are each covered by both
        dedicated unit tests and the integration tests above.
      - **Kill switch**: all 5 documented triggers (stale book, sequence
        desync, API failure, reconciliation mismatch, abnormal latency)
        have dedicated trigger-scope tests in `risk/src/kill_switch.rs`,
        plus the reconciliation-mismatch integration test ties a real
        trigger through to blocking LEG1 entries and requiring an explicit
        reset.
      - 10 new Rust tests. **198 tests total across the workspace** (138
        Rust + 60 Python), `cargo fmt --check` and
        `cargo clippy --workspace --all-targets` both clean.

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

Postgres (optional - the 2 DB integration tests auto-skip without it):
```
createdb spreadforge
psql -d spreadforge -f sql/migrations/0001_initial_schema.sql
# DATABASE_URL in .env / the environment should point at it, e.g.
# postgresql://postgres:<password>@127.0.0.1:5432/spreadforge
```

## Modes

`DISCOVERY | MONITOR | PAPER | SHADOW | LIVE`, selected via `SPREADFORGE_MODE`.
`LIVE` will refuse to start without both a `--confirm-live` CLI flag and a
signed risk-limits file present (Phase 10).

## Secrets

All secrets are environment variables only. `.env.example` documents the
required names with placeholder values; `.env` itself is gitignored and must
never be committed.
