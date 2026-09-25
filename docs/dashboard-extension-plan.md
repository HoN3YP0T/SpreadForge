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
- [x] **Step 4 - Dashboard API control path.** Complete.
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
      - [x] Command audit persistence to `dashboard_commands`
        (`rust/dashboard-bridge/src/audit.rs`). Best-effort and spawned,
        never awaited by `command_handler` - a slow or unreachable
        Postgres can never add latency to, or fail, the command response;
        `BridgeState.audit_pool: Option<PgPool>` being `None` (no
        `DATABASE_URL`) makes every function in `audit.rs` a no-op, and
        the bridge remains fully functional (`tracing` logging alone
        satisfies "logged with actor+timestamp"). `main.rs` connects via
        `PgPoolOptions::connect_lazy` (never blocks/fails startup on a
        momentarily-down Postgres) when `DATABASE_URL`/`--database-url`
        is set. `command.rs` gained two small read-only helpers -
        `DashboardCommand::type_name()` (stable audit label, deliberately
        decoupled from serde's wire tag) and `::named_account_id()`/
        `::mutates_account_registry()` - used only by `audit.rs`, not by
        `validate_and_apply` itself.
        Two problems this had to solve: (1) `dashboard_commands.account_id`
        is `REFERENCES accounts(id)`, but the bridge never had a reason to
        write to the `accounts` table before (it only reads from
        `AccountRegistry` in memory) - so an audit row for any
        account-scoped command would violate that FK. Solved by mirroring
        just the four `accounts` columns dashboard commands can actually
        change (`label`/`mode`/`enabled`/`capital_allocation`) via
        upsert, after any accepted command `mutates_account_registry()`.
        At the time this was written, this was *not* general account
        persistence/reload-on-restart - it existed solely so the FK never
        broke. Update: general reload-on-restart was later built too (see
        "Known gaps" below, the `AccountSetCredentials` entry) - `account_
        risk_limits` and `account_credentials` are now mirrored the same
        way, and the bridge reads all three back at startup.
        (2) A *rejected* "account not found" command still names
        an `account_id` that was never confirmed to exist and was never
        mirrored - inserting it into the FK column would fail the same
        way. Solved by `audit_account_id()`: the column is only ever set
        to an id a call just confirmed exists (`AccountCreate`'s new id,
        or an id `validate_and_apply` just successfully looked up);
        anything else is written as `NULL` in that column while the full
        originally-named id remains visible inside the row's `payload`
        JSONB, so nothing is actually lost from the audit trail.
        `tokio-tungstenite` was already resolved transitively via axum's
        `ws` feature, so this needed no new crate; `sqlx` was already an
        approved *workspace* dependency (used by `recon`'s `Cargo.toml`)
        but had never actually been used by any Rust code before this -
        `dashboard-bridge` is the first crate with a real Postgres write
        path. Uses `sqlx::query()` (the runtime-checked API), not the
        `query!` macro, so building this crate never requires a live
        Postgres connection - only *running* the audit path at runtime
        does.
        Tests: 2 new `command.rs` unit tests (`type_name` gives every
        variant a distinct name; `named_account_id` is `None` for
        non-account-scoped commands) plus a new gated integration file,
        `tests/audit_persistence.rs` (2 tests) - gated on a reachable
        `TEST_DATABASE_URL`/`DATABASE_URL` (skips with a message
        otherwise, so the rest of the suite stays fast/DB-independent):
        an `AccountCreate` over real HTTP produces both a
        `dashboard_commands` row and a mirrored `accounts` row; a
        rejected command naming an unknown account produces a
        `dashboard_commands` row with `account_id: NULL` and the full
        unknown id still inside `payload` - proving the FK-safety logic
        actually ran, since a naive implementation would fail that
        insert outright. Verified live beyond the test suite too: ran
        the compiled binary with `DATABASE_URL` set, confirmed via
        `psql` that a real `AccountCreate` produced matching
        `dashboard_commands`/`accounts` rows, and that a rejected
        `AccountEnable` against a nonexistent account produced a
        `dashboard_commands` row with a `NULL` `account_id` and no FK
        error. Full workspace: 217 tests passing, `cargo clippy
        --all-targets` clean.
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
      Full workspace passing, `cargo clippy --all-targets` clean (see the
      current count at the end of this doc's Step 4 audit-persistence
      entry, added after this one).

## Running what exists so far

```
cd rust && cargo build --workspace && cargo test --workspace
# tests/audit_persistence.rs (dashboard-bridge) exercises real Postgres
# persistence if DATABASE_URL is set and reachable; it skips gracefully
# (not a failure) otherwise, so this works either way.

cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge
# -> binds 127.0.0.1:8100 by default (DASHBOARD_BRIDGE_BIND_ADDR)
# -> set DATABASE_URL (or --database-url) to enable dashboard_commands
#    audit persistence; without it, commands are still tracing-logged and
#    fully functional, just not written to Postgres.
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

- `EmergencyHedge`/`EmergencyUnwind`/`Cancel` can't act on a *specific*
  live trade. Update (2026-09-25 audit): they used to be *accepted* and
  republished as bus "signals" nothing consumed - telling the operator an
  action happened when none did. They are now refused with the reason
  (every paper trade resolves synchronously, so nothing is ever in flight),
  and the dashboard no longer shows buttons for them. Update: the orchestration loop is now embedded
  directly in `dashboard-bridge` (`spreadforge_orchestrator::run_embedded`,
  spawned from `main.rs` when started with `--relationships-file`), reads
  and mutates this bridge's own `AccountRegistry` (see
  `checkout_trading_account` in `rust/orchestrator/src/lib.rs`), and
  publishes real `OpportunityFound`/`RiskCheck`/`Fill`/`StateTransition`/
  `KillSwitchTriggered` events onto this bridge's real `EventBus` - the
  gap this bullet originally described (a separate standalone process with
  no connection to the dashboard) is closed. What remains, and is a real
  architectural property rather than an oversight: every trade this loop
  runs is a single synchronous FOK sequence that resolves (filled,
  rejected, or unwound) within one opportunity-processing pass - there is
  never a resting order or an open position sitting around across loop
  iterations for one of these three commands to target by trade id. `Start`/
  `Pause`/`StopNew`/`GlobalKillSwitch` *do* actually gate this loop now
  (`BridgeState.execute_enabled`, checked before every trade attempt - see
  `command.rs`), which is the meaningful control surface a synchronous,
  no-resting-orders design actually has. Also still scoped: only one
  account trades at a time (the first enabled PAPER account found,
  checked out for the duration of each trade - see
  `checkout_trading_account`), not true concurrent multi-account trading.
- Update: this gap is closed. `audit.rs` now also mirrors
  `account_risk_limits` (`mirror_account_risk_limits`, triggered by
  `AccountCreate`/`AccountSetLimits`), and a real
  `AccountSetCredentials` command (`credentials.rs`) encrypts and writes
  `account_credentials` - both alongside the `accounts` mirror that
  already existed. `main.rs` reads all three back at startup
  (`reload::load_accounts_from_db`, a `LEFT JOIN` across all three
  tables) and rebuilds `AccountRegistry` from them, so an account -
  including its custom risk limits and whether credentials are
  configured - genuinely survives a bridge restart now, not just its
  `dashboard_commands.account_id` foreign key. `capital_allocations`
  remains write-only (an append-only history table, not current state to
  reload). Never decrypts on reload: only `account_credentials.
  api_key_masked` (computed once at write time) is read back, so a
  reloaded account shows the same masked identifier without
  `SecretsManager::decrypt` ever running outside the as-yet-unbuilt
  order-signing path. `AccountSetCredentials` refuses to run at all
  unless both `SPREADFORGE_SECRETS_MASTER_KEY` and `--database-url` are
  configured - there is no in-memory-only fallback, since a credential
  that isn't durable isn't meaningfully "stored." See
  `docs/configuration-guide.md` Section 2.3 for the operator-facing
  version of this.
- Update (2026-09-25 audit): the frontend no longer applies `Fill` events
  to account balances client-side at all - account figures come only from
  the bridge's snapshot, re-fetched (debounced) after every trade or
  kill-switch event, on every stream reconnect, and after a lag notice.
  Original note: the frontend's account cards applied `Fill` bus events to their
  displayed cash/position optimistically client-side
  (`src/state/reducer.ts`, `applyFillOptimistically`) as a fast first
  paint - but the bridge itself *does* now write real fills back into
  `AccountContext.balances` too (`spreadforge_orchestrator::
  record_outcome`, called from `run_embedded` for every leg fill and
  unwind sell), so `refreshSnapshot()` after any command re-syncs to a
  truth that actually reflects live trading, not just dashboard commands.
  `unrealized_pnl` is not computed by this path (stays at whatever it was,
  usually zero) - only `realized_pnl_today`, `cash_balance`, and
  `positions` are updated, matching the "locked-in spread is realized
  immediately" accounting convention already used elsewhere in this
  project (see `risk_state.close_trade`'s callers).
- Fill events (with price/size) are now actually published: every
  `OrderOutcome::Filled` `execute_opportunity` observes is captured as a
  `LegFill` and turned into a real `Event::Fill` by `record_outcome` (see
  `rust/orchestrator/src/lib.rs`) - this gap is closed.

## 2026-09-25 end-to-end audit

A full audit of correctness, data provenance and failure handling. The
headline problems found, all fixed (see the commit history for detail):

- **Numbers not backed by data.** Nothing wrote `opportunities`/`trades`/
  `orders`/`fills`/`daily_pnl`, so every Core Performance figure came from
  empty tables and displayed as 0%. The bridge now persists paper history
  (`persist.rs`); analytics return `null` + sample sizes when there's no
  data; daily P&L aggregates `trades`. Equity ignored held positions
  (cash only, negative after any trade); paper ledgers are now funded,
  book the locked settlement value of completed sets, and reconcile
  (`equity - capital == realized P&L`). Strategy thresholds shown in the
  dashboard were never read by the running loop; they now are, live.
  Persistence can't lose a trade to a foreign key: the writer re-ensures
  the config-version row a record references (a failed startup write, or
  a reset database, used to fail every later write), and a trade whose
  opportunity row is missing is stored unlinked, with its fills - the
  paper ledger is rebuilt from those fills on restart.
- **Paper P&L inflation.** A persisting mispricing was "filled" on every
  book update against the same resting liquidity; paper fills now consume
  the depth they take (`orchestrator/src/paper.rs`), fees are charged per
  fill at each market's real rate, and trades need paper cash. A level the
  feed sees removed is released (so one cancelled and re-posted between
  evaluations counts as new liquidity), and the repeat-suppressor forgets
  a relationship once it trades, so a genuinely replenished book isn't
  ignored as a "repeat".
- **Unsafe relationships.** Discovery saw only the first 100 markets
  (Gamma's page cap), marked non-exhaustive negRisk groups as exhaustive,
  and built curated equivalent pairs as YES+YES (a directional bet).
- **Stale/inconsistent data.** No REST timeouts, no dead-connection
  detection, backoff that never reset, REST refreshes overwriting newer
  WS data; the loop now refuses unhealthy/stale/crossed data with reasons,
  and books are checked against the exchange's own best bid/ask.
- **Safety races.** Accounts were removed from the registry during a trade
  (kill-switch trips could be lost); LIVE accounts could be created while
  LIVE was locked; the global kill switch could be bypassed by creating a
  new account and pressing Start; negative limits were accepted.
- **Security.** Cross-site WebSocket reads and DNS rebinding were possible
  against both loopback services; both now check Host/Origin.

New status surface: `GET /status` and a `SystemStatus` event every 2s
(feed health, loop state, persistence, kill latch), shown in the
dashboard's System strip; `GET /books` and `GET /relationships` give the
order book panel real market names.
