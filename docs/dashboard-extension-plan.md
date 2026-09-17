# Multi-account manager + trading-terminal dashboard - build plan

Extension to the base SpreadForge system (see root `README.md` for the
11-phase hot/cold-path build this sits on top of). This doc is the
continuity anchor for this specific extension - update its checklist as
each step lands so a new session can resume without re-deriving context.

## Locked architecture decisions (already made, do not re-litigate)

- **Dashboard API is Python/FastAPI** (`dashboard-api/`), a separate
  service. It does request validation, command versioning, audit logging,
  and serves the frontend + historical analytics (reusing
  `python/spreadforge/analytics/metrics.py` directly - single source of
  truth, never recomputed differently).
- **`dashboard-bridge` (Rust, `rust/dashboard-bridge/`, axum)** is the thin
  bridge living inside the hot-path process boundary. It is the *only*
  path in or out of Rust state: a WebSocket (`GET /ws/events`) relays the
  in-process event bus out as JSON, and one HTTP endpoint
  (`POST /command`) is the single validated, atomic, audited path for
  every dashboard-originated state change. FastAPI never mutates Rust
  state directly - it always calls through this bridge.
- **Event bus** = `tokio::sync::broadcast` (already part of the approved
  `tokio` dependency), wrapped in `spreadforge-events::EventBus`. No new
  message-bus crate was needed.
- **New approved dependencies**: `axum` (HTTP+WS server), `aes-gcm`
  (credential encryption at rest). **Frontend**: React + TypeScript + Vite.
- **Hard constraint honored throughout**: `arb`, `execution`, and `risk`'s
  decision-logic files are never modified for this extension. Every
  event-emission point is a new sibling file (`emit.rs`) that calls
  straight through to the existing unchanged function. Multi-account
  support reuses `spreadforge_risk::{RiskLimits, RiskState, KillSwitch,
  pre_trade_check}` completely unchanged, one instance per account - there
  is no second enforcement path anywhere in this extension.

## Status

- [x] **Step 1 - Account model + secrets.** `rust/accounts/`:
      `Account`/`AccountMode`/`AccountBalances`/`AccountContext`/
      `AccountRegistry` (HashMap-per-account isolation - each account's
      RiskLimits/RiskState/KillSwitch/balances live in their own map
      entry). `secrets.rs`: AES-256-GCM at rest, SHA-256-derived key from
      an env-var master key, `mask_secret()` is the only credential form
      ever allowed outside the signing path. `sql/migrations/
      0002_dashboard_accounts.sql` applied and round-tripped against the
      real local Postgres instance. 17 tests.
- [x] **Step 2 - Capital allocator.** `rust/accounts/src/allocator.rs`:
      `allocate_to_accounts` (manual: explicit validated amounts;
      automatic: weighted by each enabled account's remaining risk
      budget) and `allocate_opportunity_capital` (thin EV-scaling wrapper
      around Phase 9's `risk::position_size`, unchanged). 12 tests.
- [x] **Step 3 - Event bus.** `rust/events/`: typed `Event` enum
      (BookUpdate, OpportunityFound/Rejected, StateTransition, Fill,
      RiskCheck, KillSwitchTriggered/Reset, ReconciliationResult) +
      `EventBus`. Emission wired into `arb/src/emit.rs`,
      `execution/src/emit.rs`, `risk/src/emit.rs`, `recon/src/emit.rs`
      (all new sibling files, zero existing decision-logic files touched)
      and directly into `feed/src/ws.rs` (unrestricted crate, optional
      `event_bus` field, additive). 19 tests.
- [~] **Step 4 - Dashboard API control path.** In progress.
      - [x] 4a-4d: `rust/dashboard-bridge/src/command.rs` -
        `DashboardCommand` enum covering every control the spec lists
        (global start/pause/stopNew/cancel/emergencyHedge/
        emergencyUnwind/killSwitch; per-account create/enable/disable/
        setMode/setLimits/killSwitchReset; capital allocation
        manual/automatic; per-strategy thresholds) and
        `validate_and_apply` - the single path every command goes
        through. `AccountSetLimits` and `StrategySetThresholds` validate
        every field against `PlatformCeilings` (sourced from the same
        signed risk-limits file Phase 10's LIVE gate uses) and reject
        with a specific per-field reason if exceeded.
        `AllocateCapitalManual/Automatic` reuse Step 2's
        `allocate_to_accounts` unchanged. `AccountSetMode` to LIVE reuses
        Phase 10's signed-file+confirm gate rather than inventing a
        second one.
      - [x] 4e: `rust/dashboard-bridge/src/server.rs` - axum router,
        `POST /command` (versioned, logs actor+accepted+reason via
        `tracing`), `GET /ws/events` (bus relay), `GET /health`.
        `main.rs` refuses to bind to any non-loopback address (enforced
        in code, not just convention).
      - [ ] Command audit persistence to `dashboard_commands` (currently
        `tracing`-logged only; Postgres write-through not yet wired).
      - [x] 4f: `dashboard-api/` (Python/FastAPI) - `BridgeClient`
        (`bridge_client.py`) is the only way this service talks to Rust
        state: `POST /command` to the bridge and a `websockets` subscription
        to its `GET /ws/events`, no direct Postgres write and no in-process
        call into any Rust crate. `main.py` exposes `POST /api/command`
        (validates request *shape* with pydantic, forwards to the bridge,
        returns its `accepted`/`reason`/`account_id` verbatim - a rejected
        command is a normal 200, only bridge-unreachable is a 502),
        `GET /ws/events` (a pass-through relay of the bridge's event stream
        to the browser, satisfying Step 5's "no polling" requirement early),
        and three read-only `GET /api/analytics/*` routes that call
        `python/spreadforge/analytics/metrics.py` directly against Postgres
        (same functions the backtester/optimizer already use, so dashboard
        figures can't drift from the rest of the system).
        `config.py` mirrors the bridge's loopback-only enforcement in code
        (`DASHBOARD_API_BIND_HOST` must be `127.0.0.1`/`localhost`/`::1` or
        startup raises). 16 tests (`dashboard-api/tests/`): bridge-client
        HTTP mocking via `respx`, loopback-host enforcement, and
        `TestClient`-driven route tests covering forwarded acceptance,
        forwarded rejection-with-reason (not an HTTP error), 502 on bridge
        unreachable, and the three analytics routes against a real local
        Postgres. Verified live end-to-end beyond the test suite: ran the
        compiled `dashboard-bridge` binary and `uvicorn` together, issued
        `AccountCreate` and `GlobalKillSwitch` through
        `http://127.0.0.1:8000/api/command`, and confirmed the resulting
        `KillSwitchTriggered` event arrived over a real WebSocket connected
        to `ws://127.0.0.1:8000/ws/events` - a real bus event crossing
        Rust -> bridge -> FastAPI -> browser-side socket, not a mocked one.
- [x] **Step 5 - Live state push.** Two halves, no polling in either:
      - **Fetch-once snapshot**: `rust/dashboard-bridge/src/snapshot.rs`
        (`build_snapshot`) assembles a secrets-free `StateSnapshot` (trading
        status, strategy thresholds, `live_mode_unlocked`, current command
        version, and one `AccountSnapshot` per account - balances, equity,
        positions, concurrent trades, open orders, unhedged notional, daily
        P&L, kill-switch-tripped - built only from the public accessors
        `spreadforge_accounts`/`spreadforge_risk` already expose) served at
        `GET /state` (`server.rs`) and proxied verbatim at
        `GET /api/state` (`dashboard-api/spreadforge_dashboard_api/main.py`
        + `BridgeClient.get_state`).
      - **Live deltas**: the `GET /ws/events` relay built in Step 4e,
        already proxied end-to-end through `dashboard-api`'s
        `GET /ws/events`.
      - A dashboard client's contract is: call `/api/state` once on
        connect, then `/ws/events` for every update after - never poll
        `/api/state`.
      - Tests: `snapshot.rs` has a test asserting the serialized JSON never
        contains `api_key`/`api_secret`/`api_passphrase`/`ciphertext`/
        `nonce` (secret-exposure check) and one asserting
        `command_version` tracks applied commands; `server.rs` has a
        `/state`-after-`AccountCreate` test. `dashboard-api` adds
        `get_state`/`/api/state` unit tests (verbatim forwarding, 502 on
        bridge-unreachable). Verified live: `curl localhost:8100/state`
        and `curl localhost:8000/api/state` both reflect an account
        created through the full command stack in the same run.
- [x] **Step 6 - Frontend** (`frontend/`, React + TypeScript + Vite, no
      state-management or charting dependencies - `npm create vite --
      --template react-ts` scaffold, hand-rolled dark theme in
      `src/styles/theme.css`). Six panels: top status bar
      (`StatusBar.tsx`: connection dot, trading status controls, live-mode
      lock badge, global kill switch trip/reset, command version, clock),
      Core Performance (`CorePerformancePanel.tsx`: analytics summary
      tiles + daily P&L bars + strategy threshold form), Opportunity
      Scanner, Live Execution (+ Cancel/EmergencyHedge/EmergencyUnwind),
      Order Book, Accounts (create/enable/disable/mode/limits/kill-switch
      reset + manual/automatic capital allocation). `src/types.ts` mirrors
      the Rust/Python wire types field-for-field (decimals as strings,
      matching rust_decimal's serde behavior). `src/state/reducer.ts`
      applies every bus event to a single `DashboardState`; `Fill` events
      optimistically adjust the affected account's displayed cash/position
      (explicitly documented as non-authoritative, since no orchestrator
      writes fills back into `AccountContext.balances` yet - the next
      `/api/state` refresh is the source of truth).
- [x] **Step 7 - Controls wired to the Dashboard API.** Built together with
      Step 6: every button/form in the frontend goes through
      `src/state/useCommand.ts` -> `src/api/client.ts::postCommand` ->
      `dashboard-api`'s `POST /api/command` -> the bridge's
      `POST /command`. A command's `accepted`/`reason` is always shown
      verbatim (e.g. the exact "`{field} exceeds platform ceiling`"
      message), never assumed. Since most mutation commands (account
      create/enable/disable/mode/limits, capital allocation, strategy
      thresholds) have no corresponding bus event yet, every successful
      mutation triggers one `refreshSnapshot()` call (`GET /api/state`) -
      explicitly action-triggered, never a polling timer.
      Verified live end-to-end with a headless-Chromium smoke test against
      the real compiled `dashboard-bridge` + `uvicorn` + `vite dev`: typed
      a kill-switch reason and clicked "Trip All" -> banner and both
      account cards flipped to "KILL SWITCH" purely from a live WS event,
      no page reload; clicked "Reset All" -> banner cleared the same way;
      submitted an over-ceiling `Set Limits` value -> the bridge's exact
      rejection reason rendered in the UI. Zero browser console errors in
      any of these runs.
- [x] **Step 8 - Alerts.** Note: the original spec's exact 10 condition
      names weren't preserved through an earlier context-compaction in
      this session, so these were derived fresh from the signals actually
      available on the bus/snapshot (every risk-limit field, every event
      type) rather than reconstructed from memory - rename/adjust freely
      if the original wording differs.
      Ten named real-time conditions
      (`frontend/src/state/alerts.ts::computeAlerts`), each a pure function
      of `DashboardState` (bus events + latest snapshot) already collected
      by Step 5/6's reducer - no second event log, so alerts can't drift
      from what the panels are showing:
      1. Kill Switch Tripped (critical) - any account's
         `kill_switch_global_tripped`.
      2. Risk Check Rejected (warning) - most recent `RiskCheck` with
         `passed: false`.
      3. Reconciliation Mismatch (critical) - most recent
         `ReconciliationResult` with `clean: false`.
      4. Daily Loss Limit Warning (warning, >=80%) / 5. Daily Loss Limit
         Breached (critical, >=100%) - account `daily_net_pnl` vs. that
         account's own `risk_limits.daily_loss_limit`.
      6. Unhedged Notional Warning (warning, >=80% of
         `risk_limits.max_unhedged_notional`).
      7. Concurrent Trades At Capacity / 8. Open Orders At Capacity
         (warning) - account counters vs. that account's own
         `risk_limits.max_concurrent_arb_trades`/`max_open_orders`.
      9. Opportunity Rejection Spike (warning) - >=10 of the last 20
         opportunity events were `OpportunityRejected`.
      10. Order Book Feed Stale (warning) - a token's last `BookUpdate` is
          older than `strategy_thresholds.max_book_age_ms`; the only
          time-based condition, so `useAlerts.ts` ticks a local 1s clock
          purely to re-evaluate it (never a network poll).
      Conditions 4-8 needed each account's own risk limits, which the
      snapshot didn't carry before this step - `AccountSnapshot` (Rust
      `snapshot.rs`) gained a `risk_limits: RiskLimits` field (2 new
      tests: one asserting it round-trips, reusing the existing
      secret-exposure test which still passes unchanged since
      `RiskLimits` has no credential fields). `AlertsBar.tsx` renders a
      collapsed severity-count strip under the status bar that expands to
      the full list with title/message/timestamp per alert.
      Verified live: tripped the global kill switch through the real
      command stack and watched the Alerts bar go from "No active alerts"
      to "1 critical" to an expanded "Kill Switch Tripped" row, purely
      from the live WS event, zero console errors.
- [x] **Step 9 - Tests.** All four kinds the plan called for, in
      `rust/dashboard-bridge/tests/` (a `tests/common/mod.rs` helper spins
      up the *real* `server::build_router` on an ephemeral loopback port
      via `axum::serve` + `TcpListener`, exactly like `main.rs` - these are
      black-box tests over actual HTTP/WS traffic, not in-process handler
      calls):
      - **Allocator/account-isolation unit tests**: already substantially
        covered - `rust/accounts/src/allocator.rs` (12 tests),
        `model.rs` (4 cross-account isolation tests), `secrets.rs` (7
        tests) from Steps 1-2. No gaps found on review; nothing added.
      - **Hard-limit-rejection integration test** (`http_integration.rs`,
        3 tests): a real `reqwest` POST with an over-ceiling
        `AccountSetLimits` gets a 200 with `accepted: false` and the exact
        `"max_order_size ... exceeds platform ceiling ..."` reason, then a
        follow-up `GET /state` confirms the rejected value was never
        applied - not just that the response said no.
      - **Secret-exposure grep test** (`secret_exposure.rs`, 3 tests):
        greps the literal HTTP response bodies of `AccountCreate`,
        `GET /state`, and a rejected command for
        `api_key`/`api_secret`/`api_passphrase`/`ciphertext`/`nonce`/
        `master_key` - a black-box net over the whole HTTP surface,
        complementary to the existing in-process checks in
        `secrets.rs`/`snapshot.rs`.
      - **Live-data one-bus-round-trip test** (`ws_round_trip.rs`, 2
        tests): connects a real `tokio-tungstenite` client (already
        resolved transitively via axum's `ws` feature - `Cargo.lock`
        gained exactly one line promoting it to a direct dev-dependency,
        no new crate) to `GET /ws/events` over actual loopback TCP, then
        proves an event published directly on `state.bus` - and
        separately, one triggered by a real `POST /command` - arrives as
        the identical parseable JSON on the socket.
      Full workspace: 231 tests passing (was 223), `cargo clippy
      --all-targets` clean.

## Running what exists so far

```
cd rust && cargo build --workspace && cargo test --workspace
cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge
# -> binds 127.0.0.1:8100 by default (DASHBOARD_BRIDGE_BIND_ADDR)
curl -s localhost:8100/health
curl -s -X POST localhost:8100/command -H 'content-type: application/json' \
  -d '{"actor":"you","command":{"type":"Start"}}'
curl -s localhost:8100/state   # secrets-free snapshot for first paint
```

```
cd dashboard-api && pip install -e ".[dev]"
pytest   # needs DATABASE_URL pointed at a Postgres with sql/migrations applied

# with dashboard-bridge already running on 127.0.0.1:8100:
DATABASE_URL=postgresql://user:pass@localhost:5432/spreadforge \
  uvicorn spreadforge_dashboard_api.main:app --host 127.0.0.1 --port 8000
curl -s localhost:8000/health   # {"api":true,"bridge":true}
curl -s -X POST localhost:8000/api/command -H 'content-type: application/json' \
  -d '{"actor":"you","command":{"type":"AccountCreate","label":"desk-1","mode":"PAPER","capital_allocation":"1000"}}'
curl -s localhost:8000/api/analytics/summary
# ws://localhost:8000/ws/events relays the bridge's bus events live
```

```
cd frontend && npm install
npm run dev   # http://127.0.0.1:5173, expects dashboard-api on 127.0.0.1:8000
npm run build && npm run lint
```

Note the `DashboardCommand` enum's exact serde encoding matters when
building request bodies by hand: enum-tagged variants like `AccountMode`
serialize as `PAPER`/`LIVE` (uppercase, `#[serde(rename_all = "UPPERCASE")]`
in `rust/accounts/src/model.rs`), not `Paper`/`Live`.

## Known gaps / honest limitations to revisit

- `EmergencyHedge`/`EmergencyUnwind`/`Cancel` commands are accepted,
  logged, and published as bus signals, but there is no running
  orchestration loop yet (the base project's `bin/hotpath` never wired
  feed->arb->execution->risk->recon into a live loop - that was explicitly
  out of scope for the base build's Phase 10). These commands can't
  actually act on a live trade until that orchestrator exists. Documented
  in `command.rs`, not silently faked.
- Dashboard command audit currently only reaches `tracing` logs, not the
  `dashboard_commands` Postgres table the migration already defines -
  needs a DB pool wired into `BridgeState` before Step 4 is fully done.
- The frontend's account cards apply `Fill` bus events to their displayed
  cash/position optimistically client-side (`src/state/reducer.ts`,
  `applyFillOptimistically`) since the bridge itself doesn't write fills
  back into `AccountContext.balances` (no orchestrator, same gap as
  above). This is a display convenience only, clearly commented as
  non-authoritative - the next `refreshSnapshot()` (after any command) is
  what actually re-syncs from the bridge's truth.
- Fill events (with price/size) are documented as the *caller's*
  responsibility to publish at the point it observes an
  `OrderOutcome::Filled`, since `execution::Event::Leg1Filled/Leg2Filled`
  carry no fill details by design - there's no code path yet that
  actually does this (same orchestrator gap as above).
