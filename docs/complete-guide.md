# The Complete SpreadForge Guide

Every feature, explained simply, and a real, step-by-step plan for making
this system actually scan the market and trade — including exactly what's
already built and exactly what someone still has to build.

**Who this is for:** anyone who wants to understand what every piece of
this project actually does, how a trade is supposed to work start to
finish, and what it would take to turn "a set of tested components" into
"a running system." No prior knowledge of the codebase assumed — but file
paths and function names are included throughout so an engineer can jump
straight to the code.

**How to read it:** Sections 1-2 explain every feature in plain language.
Section 3 walks a single trade through the whole system as a story.
Section 4 is the actual build plan for making it live. Sections 5-6 are
reference checklists.

---

## 1. The big picture

SpreadForge looks for pairs of bets on Polymarket that are mispriced
against each other — like "Team A wins" and "Team A loses" together
costing less than $1 when they're guaranteed to add up to exactly $1. It
buys both sides when that gap is big enough to be worth it after fees and
trading costs, locking in the difference no matter who wins.

The project is split into two halves that only ever share a database and
config files — never a live call from one into the other's memory. That
separation is deliberate: a bug in the slow, careful "research" half can
never directly corrupt the fast, live "trading" half's state.

- **The cold path (Python)** — finds and verifies which markets are
  actually the same bet, replays history to see how a strategy would have
  done, and tunes settings. Nothing here is time-critical.
- **The hot path (Rust)** — meant to watch live prices, do the math in
  milliseconds, and execute trades. Everything here is built and tested
  as individual pieces, but — this is the single most important fact in
  this whole document — **nobody has connected those pieces into one
  running process yet.** Section 4 is the complete plan for doing that.
- **The dashboard** (Rust + Python + React, built afterward) — a control
  panel for managing trading accounts, safety limits, and watching
  everything live. This part genuinely is fully wired together and
  working today.

---

## 2. Every feature, explained simply

### 2.1 Finding which markets to watch (`python/spreadforge/discovery`, `validation`)

Polymarket has thousands of individual markets ("Will X happen?"). Before
anything can trade, the system has to figure out which markets are
actually related to each other in a way that guarantees a payout
relationship. It does this three ways, in order of how much it trusts the
answer:

1. **A market's own YES and NO** — always guaranteed complementary,
   automatically, for every market. No judgment call needed: by
   construction, exactly one of them resolves true.
2. **Groups Polymarket itself has already declared mutually exclusive**
   — e.g. "which team wins" split one-market-per-team. Automatic, but
   only because Polymarket's own on-chain system enforces it, never
   because the market names merely *look* related.
3. **Two separately-listed markets that are secretly the same bet** —
   **never automatic.** A human has to read both markets' actual
   resolution rules and add an entry to
   `python/spreadforge/validation/curated_relationships.json` naming
   exactly which two markets, who checked them, and the source they used.
   Even a 99%-similar market description is not enough on its own — it's
   logged as `NEEDS_REVIEW`, not `TRADABLE`, until a person signs off.

Running `python -m spreadforge.discovery` pulls every active market,
applies all three rules, and writes the result to
`config/relationships/relationships-latest.json` — the file everything
else in the system reads to know what's worth watching.

### 2.2 Tracking live prices (`rust/feed`, `rust/book`)

Once you know which markets matter, you need to know their current
prices, live, all the time. `feed` connects to Polymarket's price
WebSocket and keeps `book` — an in-memory copy of each market's order
book (every price level and how much is available there) — always up to
date. If the connection drops, it reconnects automatically with
increasing wait times between attempts (so it doesn't hammer the server),
and re-fetches a fresh snapshot afterward so it never guesses at what it
missed.

### 2.3 Spotting an opportunity (`rust/arb`)

For every relationship (e.g. YES + NO), the system asks: "if I bought a
given amount of both sides right now, would I come out ahead?" The
answer — called the **net edge** — is:

```
net edge = (money you'd get back when it settles)
         − (actual cost to buy both sides)
         − (trading fees)
         − (a safety cushion for the price moving before the order fills)
         − (a modeled slippage cushion)
```

Two details that matter a lot here:

- **"Actual cost" is never just the price you see on the screen.** It
  walks through the order book level by level, adding up what it would
  really cost to buy the *whole* amount you want (this is called
  VWAP — volume-weighted average price). A market can look profitable at
  the very top price and still lose money once you check how much is
  actually available at that price. There's an explicit test proving
  exactly this: a thin book that looks good at the best price gets
  correctly rejected once the real depth is checked.
- **Only one direction is implemented**: buying both sides of an
  already-listed market pair. Minting new outcome tokens on-chain and
  selling them (a different, more complex arbitrage direction) is out of
  scope.

If the net edge clears a configurable minimum threshold, it's reported as
an opportunity.

### 2.4 Deciding how much to trade (`rust/risk/src/sizing.rs`)

Finding an opportunity doesn't mean "bet everything on it." The size of
each trade is the *smallest* of four independent numbers:

1. A fixed fraction of your currently-free capital (e.g. "risk 2% of what
   I have free")
2. How much room is left before you'd hit that market's exposure limit
3. How much size is actually available on the book right now (from the
   VWAP walk above — you can never size a trade bigger than the market
   can actually fill)
4. A hard maximum-order-size ceiling

The useful property this gives you: as your available capital grows, the
first number grows with it, but eventually one of the other three caps
takes over and size stops growing — so bigger capital doesn't
automatically mean proportionally bigger risk per trade.

### 2.5 The hard safety checks (`rust/risk/src/checks.rs`)

Before any trade is allowed to actually start, it has to pass every one
of these — any single failure blocks it, no exceptions:

| Limit | What it stops |
|---|---|
| Max order size | Any single order from being too large |
| Max exposure per market | Too much money tied up in one specific market |
| Max exposure per event | Too much money across all markets belonging to one event |
| Max unhedged notional | Too much money sitting exposed (leg 1 filled, leg 2 not yet) at once |
| Max unhedged time | A position sitting exposed for too long without being fully hedged |
| Max concurrent trades | Too many trades running at the same time |
| Max open orders | Too many resting orders out at once |
| Daily loss limit | Trading halts for the rest of the day once realized losses hit this — a hard stop, not just a warning someone has to notice |

Realized gains and losses net against each other during the day (a
winning trade partially "undoes" a losing one for this purpose, rather
than losses only ever accumulating one-way).

### 2.6 The kill switch (`rust/risk/src/kill_switch.rs`)

A safety brake that blocks *new* trades from starting (it doesn't touch
trades already in progress — those still have to be unwound safely).
Two scopes:

- **Token-scoped** — blocks only trades touching one specific market.
  Triggers: that market's price data going stale, or its price sequence
  getting out of order (a sign the feed is unreliable for that one
  market specifically).
- **Global** — blocks every new trade, system-wide. Triggers: the
  exchange API failing, a reconciliation check finding a mismatch
  between what we think happened and what the exchange says happened, or
  latency somewhere in the pipeline blowing past its budget.

**Nothing clears itself automatically.** Every reset requires an
explicit person + a written reason, and both are logged. This is
intentional — an automated "oh it's probably fine now" reset defeats the
entire point of a kill switch.

### 2.7 The trade lifecycle (`rust/execution`)

Every trade moves through a strict, explicit sequence of states — never
an ad hoc set of flags. The happy path:

```
Found → Validate → Approve → Leg1 → Leg2 → Hedged → Complete
```

In plain terms: an opportunity is **found**, its numbers are
double-checked right before acting (**validate**), the risk module signs
off (**approve**), the first side is bought (**leg1**), the second side
is bought (**leg2**), both sides are now confirmed matched
(**hedged**), and the trade is recorded as done (**complete**).

Every single thing that can go wrong has its own explicit, tested
outcome — nothing "falls through" silently:

- **Rejected before anything was bought** — safe, zero money at risk.
- **Leg 1 never fills in time** — cancelled, zero exposure, no harm done.
- **Leg 1 only partially fills, then times out** — now some money *is*
  exposed, so it must be unwound.
- **Leg 1 fully fills, but right before buying leg 2 the price moved and
  the opportunity is gone** — leg 1 must be unwound.
- **Leg 2 doesn't fill in time** — leg 1 is exposed and unhedged, must
  unwind (one retry is attempted first).
- **Leg 2 only partially fills** — a top-up attempt is tried before
  falling back to unwinding.
- **A kill switch trips mid-trade** — forces an immediate unwind from
  wherever the trade currently is.

Every one of those unwind paths ends in exactly one of two outcomes:
**Unwound** (position successfully closed out, a normal if unwanted
result) or **UnwindFailed** (money is still stuck exposed — this must
escalate straight to the kill switch and a human, never silently
disappear).

Today, trades are executed against a `PaperGateway` — it simulates
realistic fills by walking the real live order book, with no money and
no real order ever touching Polymarket. A gateway that signs and submits
a *real* order doesn't exist yet (see Section 4.4).

### 2.8 Double-checking against reality (`rust/recon`)

Periodically, the system asks Polymarket directly "what orders and
positions do you actually have on record for me?" and compares that
against what it believes locally. Any difference is logged and the local
copy is always overwritten to match the exchange's answer — the exchange
is always treated as the source of truth, never blended or averaged
with local guesses.

### 2.9 Modes

One setting controls how "real" the system's actions are:

| Mode | What it does |
|---|---|
| `DISCOVERY` | Only finds/validates markets — no trading logic runs at all |
| `MONITOR` | Watches prices and would-be opportunities, places no orders |
| `PAPER` | Full trade lifecycle, but every fill is simulated against the real live book — no real money |
| `SHADOW` | Same as paper, but meant to run alongside a real strategy for comparison (not yet wired to anything, since nothing runs live yet) |
| `LIVE` | Real orders, real money — has extra startup requirements, see Section 6 |

### 2.10 The "research" side (`python/spreadforge`)

- **`backtest`** replays recorded historical price data through the same
  math the live system uses, to see how a strategy would have performed.
- **`analytics`** computes the actual performance numbers: how often
  trades completed cleanly, how much was captured on average, how often
  fills were partial, profit factor, biggest drawdown, and more — all
  from real recorded trade data.
- **`optimizer`** looks at those results and nudges a few settings
  (minimum edge required, safety cushion size) slightly, one small step
  at a time, writing the result as a brand-new versioned settings file —
  it never reaches into the live system's memory directly. It's a
  simple, bounded rule-based adjuster, not a trained AI model.

### 2.11 The dashboard

A live webpage with six sections:

1. **Status bar** — overall running/paused state, connection status,
   whether real ("LIVE") trading is even unlocked, the global kill
   switch and its reset button, a running command counter, the clock.
   `GET /state`'s `orchestrator` block (Section 4.2a) also reports whether
   the live PAPER-mode scanning loop is running and its live counters,
   if the bridge was started with `--relationships-file`.
2. **Core Performance** — the analytics numbers above, a 30-day
   profit/loss chart, and a form to adjust strategy thresholds live.
3. **Opportunity Scanner** — a live list of every opportunity the
   strategy has found or rejected, updating instantly.
4. **Live Execution** — a live list of every trade's progress through
   the states in Section 2.7 (each fill marked `SIM` with its fee), and a
   History tab of trades read back from Postgres. There are no per-trade
   cancel/hedge/unwind buttons: every PAPER trade resolves synchronously,
   so there is never an in-flight trade for them to act on (Section 2.13).
5. **Order Book** — live best bid/ask (with size) per watched token,
   labelled with its market and outcome, flagged when crossed, with the
   time since that book last changed.
6. **Accounts** — every trading account's balance/positions/limits, a
   form to create new accounts, per-account enable/disable/mode/limits/
   credentials/kill-switch-reset controls, and capital-allocation
   controls (split capital across accounts either manually or
   automatically). "Set Credentials" submits that account's own
   Polymarket API key/secret/passphrase, encrypted before it's written to
   Postgres (`AccountSetCredentials` — see Section 2.13 and
   `docs/configuration-guide.md` Section 2.2a); the panel only ever shows
   a masked identifier back, never the value just submitted.

Nothing on the page polls the server on a timer — everything updates the
instant it happens, over one live connection.

### 2.12 The real-time alerts

The dashboard watches for these conditions continuously and surfaces them
the moment they're true, with a plain-English message each time. The
first group is about whether the data on screen can be trusted at all:

1. **Live Stream Disconnected** — critical, the dashboard's own event stream is down; nothing on screen is live
2. **Live Stream Silent** — no event (not even the 2-second status heartbeat) has arrived recently
3. **Live Stream Dropped Events** — the stream lagged and skipped events; the page resyncs from `/state`
4. **Trading Loop Stopped** — critical, the orchestrator task exited (its last error is shown)
5. **Market Data Disconnected / Silent** — critical, the Polymarket feed is down or has sent nothing for 30s; trading is gated off
6. **Relationships File Is Old** — the traded relationships were generated long ago; markets may have changed
7. **Database Writes Failing** — trades/audit rows are not being persisted
8. **Global Kill Switch Tripped** — critical, the platform-wide latch is set

The second group is about accounts and the strategy:

9. **Kill Switch Tripped** — critical, per account
10. **Daily Loss Limit Breached** — critical, the cap has actually been hit
11. **Daily Loss Limit Warning** — an account is at 80%+ of its daily loss cap
12. **Unhedged Notional Warning** — an account is carrying too much unhedged exposure
13. **Concurrent Trades At Capacity** — an account has hit its max simultaneous trades
14. **Open Orders At Capacity** — an account has hit its max resting orders
15. **Risk Check Rejected** — a proposed trade failed a hard safety check
16. **Reconciliation Mismatch** — critical, local state disagreed with the exchange
17. **Opportunity Rejection Spike** — most recent opportunities are being rejected, a sign settings may need attention

Per-book staleness is not an alert of its own: a quiet book under a
healthy, connected feed is still current, and a book that is genuinely
stale is refused by the strategy's data gates (it shows up as a rejected
opportunity marked `BAD DATA`, stage `data`).

### 2.13 Every dashboard command

Everything the dashboard can do goes through one single, validated,
logged path — nothing bypasses it:

- **Global**: Start, Pause, Stop New, trip or reset the kill switch for
  every account at once. Start/Pause/StopNew actually gate the live
  orchestrator loop when one is running (Section 4.2a) — Stop New behaves
  identically to Pause there, since every trade resolves synchronously
  within a single pass rather than resting as an "existing trade" that
  could keep running. Start is refused while the global kill switch is
  latched. Cancel/Emergency Hedge/Emergency Unwind are **rejected** with
  an explanation (and the rejection is audited): for the same reason
  there is never an in-flight trade for them to act on — see Section
  4.2a. They used to be "accepted" and did nothing, which told an
  operator something had happened when it had not.
- **Per account**: create, enable/disable, switch PAPER↔LIVE, set that
  account's own risk limits (capped by the platform-wide ceiling — an
  account can never be given *more* room than the platform allows), set
  that account's own Polymarket API credentials (`AccountSetCredentials`
  — encrypted before it's written to Postgres, requires
  `SPREADFORGE_SECRETS_MASTER_KEY` and a database to be configured or the
  command refuses outright; see `docs/configuration-guide.md` Section
  2.2a), reset that one account's kill switch
- **Capital**: split total capital across accounts manually (you pick
  the amounts) or automatically (weighted by how much headroom each
  account has left)
- **Strategy**: adjust the live thresholds (minimum edge, minimum
  expected value, max slippage, max book age, etc.)

Every single one of these — accepted or rejected — is written to the
database with who did it, when, and why it was accepted or rejected.

### 2.14 Accounts & capital allocation

"Accounts" here means separate *trading* buckets (e.g. one per strategy
variant or one per real Polymarket wallet you manage), not human user
logins. Each account has its own completely independent balance,
positions, risk limits, and kill switch — one account's problem can
never leak into another's numbers, by construction (each one is a
separate entry in an internal lookup table, not shared state).

### 2.15 The audit trail

Every command anyone ever sends to the dashboard is permanently recorded
in the database — who, what, when, and whether it was accepted or
rejected and why — even commands that fail. This write never blocks or
slows down the dashboard itself; if the database is briefly unreachable,
the command still works normally and is just logged to the console
instead.

---

## 3. A trade, start to finish (a worked example)

Say the strategy is watching a market where "Team A wins" trades at 42¢
and "Team A loses" trades at 55¢.

1. **Feed** notices the price of "Team A loses" just ticked down to 55¢.
2. **Arb** recalculates just this one relationship (not the whole
   market): buying both sides right now, walking the real order book for
   the size being considered, would cost about 97.3¢ total once fees and
   safety cushions are subtracted from the numbers — under the
   guaranteed $1 payout. That's a positive net edge, so it's reported as
   an **opportunity**.
3. **Risk** checks this specific account: is there room under its
   per-market exposure limit? Is it already running the max number of
   concurrent trades? Is the kill switch tripped? All clear →
   **approved**.
4. **Sizing** picks a size: the smallest of (a fraction of free capital),
   (remaining exposure room), (how much the book can actually fill), and
   (the hard max-order-size ceiling).
5. **Execution** moves the trade to `Leg1` and buys "Team A wins" at
   42¢. It fills completely.
6. Execution moves to `Leg2` and buys "Team A loses" at 55¢. It also
   fills completely.
7. Both legs matched → `Hedged`, then `Complete`. The trade locked in
   the gap between $1.00 and the ~97.3¢ actually spent, minus fees.
8. **Recon** later double-checks Polymarket's own records agree with
   what just happened.
9. The whole thing appeared on the **dashboard** live the entire time —
   the opportunity in the scanner, each state change in Live Execution,
   the final numbers in Core Performance — because every one of those
   steps already publishes an event onto the live bus the dashboard
   listens to.

If step 6 had instead timed out with no fill, the trade would have moved
to `Leg2TimedOut` and then `UnwindInProgress` — selling the leg 1
position back out to close the exposure — ending at `Unwound`, all
logged, and none of it silent.

---

## 4. Making it live: the complete build guide

### 4.1 Status: the PAPER-mode orchestrator loop is built - and now wired into the dashboard too

**This used to be the single largest missing piece in the project - it
no longer is.** The orchestration loop now lives in its own crate,
`rust/orchestrator` (`spreadforge_orchestrator`), so both binaries can run
it:

- **Standalone**, via `bin/hotpath` (`spreadforge_orchestrator::run`) -
  loads a relationships file, connects to Polymarket's live price feed,
  recomputes arbitrage on every real book update, runs the risk gate, and
  drives trades through the execution state machine against
  `PaperGateway`, with its own local, in-memory risk state. Turn it on
  with:

  ```bash
  cargo run -p hotpath --bin hotpath -- \
    --mode paper \
    --relationships-file config/relationships/relationships-latest.json
  ```

- **Embedded in `dashboard-bridge`**, via the same crate's
  `run_embedded`, spawned as a background task when the bridge is started
  with the same flag:

  ```bash
  cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge -- \
    --relationships-file config/relationships/relationships-latest.json
  ```

  This is the version an operator using the dashboard actually wants: it
  trades against a real account in the bridge's own `AccountRegistry`
  (whichever enabled `PAPER` account it finds), publishes every
  opportunity/fill/rejection onto the bridge's real `EventBus` - so the
  frontend's Opportunity Scanner and Live Execution panels show it as it
  happens, no polling, nothing simulated on the frontend side - and is
  gated by the dashboard's own `Start`/`Pause`/`StopNew`/`GlobalKillSwitch`
  commands, not a fixed startup choice. See Section 4.2a.

Without `--relationships-file`, both binaries behave exactly as they did
before this was built (mode/LIVE-gate check only, or control-plane only)
- this flag is what turns the loop on, and is fully backward compatible
either way.

**Verified against Polymarket's real, live production WebSocket** (not a
mock, not a recording) while building this: connected to
`wss://ws-subscriptions-clob.polymarket.com/ws/market`, subscribed to
200 real tokens across 102 real tradable relationships, and processed
2,116 real book/price-change updates cleanly in the first minute with
zero parse errors. That live check caught and fixed two real bugs in
`rust/feed/src/wire.rs` that no amount of docs research or unit testing
against hand-written fixtures had caught: production's `book` messages
use `"event_type"` as the tag key, not `"type"`, and `price_change`
messages use `"price_changes"` (snake_case), not `"priceChanges"` - see
`docs/polymarket-api-notes.md` for the full correction. Both are fixed,
with a test built from the real captured payload for each.
Zero arbitrage opportunities were found in that run, which is the
*correct*, honest result for genuinely efficient real markets over one
minute - not evidence of a bug (a run that claimed to find opportunities
constantly would be far more suspicious).

### 4.2 The orchestrator, what it actually does

**Step 1 — Loads the relationships file at startup.**
`spreadforge_orchestrator::load_relationship_config` reads the JSON `discovery`
produces (Section 2.1) and `spreadforge_arb::RelationshipIndex::from_config`
builds the index. Relationships with more than 2 legs (i.e.
`MULTI_OUTCOME_EXHAUSTIVE` groups) are still indexed and evaluated by arb
detection, but skipped at execution time - `spreadforge_execution`'s
state machine is fundamentally a Leg1/Leg2 model, so only 2-leg
relationships (the overwhelming majority - 100 of 102 in the real run
above) are actually tradable by this loop. This is logged once at
startup (`skipped=N`), never silently dropped.

**Step 2 — Starts the live feed**, subscribed to every unique token
across the index, via `spreadforge_feed::FeedEngine::run` in its own
task.

**Step 3 — On every book update, recomputes just the relationships
touching that token** (not the whole universe), via
`spreadforge_arb::detect_relationship_opportunity`.

**Step 4 — Runs every opportunity through the risk gate**
(`spreadforge_risk::pre_trade_check`) before anything else. A rejection
here means the trade never reaches Leg1 - zero exposure, always.

**Step 5 — Drives an approved opportunity through the execution state
machine** (`execute_opportunity` in `rust/orchestrator/src/lib.rs`),
submitting each leg through `PaperGateway` as a FOK (fill-or-kill) order.
If the edge disappears before Leg2, or Leg2 can't fill, it unwinds Leg1 by
selling the position back - and if *that* also fails, trips the kill
switch (`UnwindFailed`, never a silent terminal state, per Section 2.7).
`execute_opportunity` itself never touches an `EventBus` or an account's
balances - it returns a `TradeOutcome` carrying every `LegFill` that
happened, so it stays exactly as unit-testable (six tests, all against a
real `BookStore`, no network needed) whether it's driven by `run()` or
`run_embedded()`.

**Not wired here, on purpose, for now:**
- **Reconciliation.** Nothing to reconcile against without a real
  exchange connection - PAPER mode never places a real order, so there's
  no real exchange-side state to compare against yet.
- **True concurrent multi-account trading.** `run_embedded` (Section 4.2a)
  trades one account at a time - whichever enabled `PAPER` account it
  finds first - not several accounts' capital simultaneously.

### 4.2a Wired into the dashboard: `run_embedded`

`rust/orchestrator/src/lib.rs::run_embedded` is the same feed/detection
core as `run()`, with three differences that make it the version worth
running behind a real dashboard:

1. **It publishes every opportunity as `Event::OpportunityFound`** on the
   bridge's real `EventBus`, whether or not anything ends up trading it -
   visible in the frontend's Opportunity Scanner panel the moment it
   happens.
2. **It trades against a real dashboard account.** For each opportunity,
   `checkout_trading_account` picks the first enabled `PAPER` account in
   `BridgeState`'s `AccountRegistry`, removes it from the registry for the
   duration of the trade (so no lock is ever held across an `.await` -
   see the module doc comment for why), runs `execute_opportunity` against
   *that account's own* `risk_limits`/`risk_state`/`kill_switch` (not a
   fresh local one), then puts it back. If no enabled `PAPER` account
   exists, or `BridgeState.execute_enabled` is `false`, the opportunity is
   still published but never traded.
3. **`record_outcome` turns the result into real dashboard state**: every
   `LegFill` is applied to that account's `AccountBalances` (cash and
   positions actually move) and published as `Event::Fill`; the pass/fail
   of the risk gate is published as `Event::RiskCheck`; the trade's
   terminal outcome is published as one summarizing `Event::StateTransition`
   (`Found -> Complete`/`Unwound`/`UnwindFailed`); and a failed unwind
   additionally publishes `Event::KillSwitchTriggered` for that account.
   All of this lands in the frontend through the exact same `BusEvent`
   union and `dashboardReducer` that were built well before this loop
   existed to publish anything to them (`frontend/src/types.ts`,
   `frontend/src/state/reducer.ts`) - no frontend changes were needed.

`BridgeState.execute_enabled` (an `AtomicBool`, not the `TradingStatus`
enum itself - `spreadforge-orchestrator` can't depend on
`spreadforge-dashboard-bridge` for that type without a dependency cycle)
is what `Start`/`Pause`/`StopNew` actually control now: `Start` sets it
`true`; `Pause`/`StopNew` set it `false`. They collapse to the same
behavior here because every trade is a single synchronous pass - there's
no notion of "let existing trades finish" when nothing is ever left open
across loop iterations. `GlobalKillSwitch` also sets it `false` (and
`trading_status` to `Paused`) in addition to tripping every account's own
kill switch - a *global* switch that left the orchestrator free to keep
trading newly-created accounts would not be much of a global switch.
`GlobalKillSwitchReset` deliberately does **not** re-enable it - clearing
the kill condition isn't the same as deciding trading should resume; an
operator sends `Start` for that.

What still can't act on a specific trade: `Cancel`, `EmergencyHedge`, and
`EmergencyUnwind` are rejected with an explanation (see
`no_in_flight_trade` in `command.rs`) - not because of a missing wiring
gap, but because there is nothing to target. Every trade resolves (filled, rejected, or unwound)
within the single opportunity-processing pass that started it; there is
never a resting order or an open position waiting across loop iterations
for one of these commands to find by trade id. Closing that would need a
fundamentally different execution model (resting orders, not FOK), which
is out of scope here.

`GET /state` (see Section 2.11) exposes this loop's live counters under
`orchestrator: { configured, running, execute_enabled, evaluations,
feed_events_processed, opportunities_found, opportunities_rejected,
trades_complete, trades_unwound, trades_unwind_failed,
total_realized_pnl, total_fees, persist_dropped, last_error, info }`, and
the same block plus the feed's health (`feed`) and persistence status
arrive every 2 seconds as a `SystemStatus` event. `configured: false`
means the bridge was started without `--relationships-file` (counters
stay at zero because nothing runs); `configured: true, running: false`
means the loop exited and `last_error` says why.

### 4.3 The safe milestone: PAPER-mode live scanning (done)

Running the command in Section 4.1 in `PAPER` mode gets you **the real
strategy watching real live Polymarket prices and placing fully
simulated trades** - genuinely useful for confidence-building and
tuning - **without ever needing real credentials, real money, or a
signed-order gateway.** This was the recommended first target, and it's
what's built: it proves the whole pipeline actually works together,
against real market data, before anyone touches real funds.

### 4.4 What's still missing for real ("LIVE") trades

Only one thing: a gateway that actually signs and submits a real order
to Polymarket's exchange (implementing the same `OrderGateway` trait
`PaperGateway` implements, so nothing else in the system needs to change
to use it). Polymarket's CLOB requires EIP-712 order signing with your
wallet's private key — this needs an Ethereum-signing crate
(`ethers-rs` or similar), which is a genuinely new dependency this
project has never been asked to add. That's a deliberate, still-open
decision point, not an oversight — pick this up as its own conversation
when you're ready to move past PAPER mode.

Reconciliation's exchange authentication (`rust/recon/src/auth.rs`,
HMAC-SHA256 request signing) is already built and self-tested, but was
never verified against a real authenticated Polymarket response — that
should be the first thing checked once real API credentials exist.

### 4.5 The LIVE-mode safety gate

Even once a real order gateway exists, starting in `LIVE` mode is
deliberately hard, on purpose:

```bash
cargo run -p hotpath --bin hotpath -- \
  --mode live \
  --confirm-live \
  --risk-limits-file path/to/signed_risk_limits.json
```

Both `--confirm-live` **and** a validly signed risk-limits file are
required together — either alone refuses to start, a tampered file
refuses to start, and a file signed with the wrong key refuses to start.
There is no way to reach LIVE mode by accident. For exactly how to
produce that signed file (there's a small utility for it now,
`rust/risk/examples/sign.rs`), see `docs/configuration-guide.md` Section
4. See Section 6 below for the full pre-flight checklist.

One more layer, now that the orchestrator loop exists: even if the gate
above passes *and* `--relationships-file` is also given, `hotpath`
explicitly refuses to run the loop in `--mode live` and exits - because
no real order gateway exists (Section 4.4), so there would be nothing
for LIVE mode to safely do. This refusal is unconditional, in code, not
just an absence of a feature - see the `mode.is_live()` check near the
end of `rust/bin/hotpath/src/main.rs`.

---

## 5. Credentials & config, mapped to what actually needs them

For the precise version of this table - exactly which file each key
goes in, which ones don't actually do anything yet, and full database
setup - see `docs/configuration-guide.md`.

| You want to... | You need |
|---|---|
| Run the dashboard, create paper accounts, click around | Nothing but PostgreSQL — see the main README |
| Run `python -m spreadforge.discovery` to see what markets exist | Nothing — it's a public, unauthenticated API |
| Build & run PAPER-mode live scanning (Section 4.3) | Nothing extra — still no real credentials |
| Reconcile against real exchange data (Section 2.8) | `POLYMARKET_API_KEY` / `_API_SECRET` / `_API_PASSPHRASE` |
| Actually place a real order (Section 4.4, not built yet) | All of the above, plus `POLYMARKET_WALLET_PRIVATE_KEY`, `POLYMARKET_FUNDER_ADDRESS`, and a real signed-order gateway |
| Start in `--mode live` at all | `SPREADFORGE_RISK_LIMITS_FILE` + `SPREADFORGE_RISK_SIGNING_KEY`, in addition to everything above |

---

## 6. Safety checklist before ever using `--confirm-live`

Don't attempt this until every box below is genuinely true, not assumed:

- [x] The full orchestrator loop (Section 4.2) has been built - `[ ]` still,
      though: it's only been run in PAPER mode for a few short smoke-test
      windows (minutes, not a sustained production-like stretch of hours
      or days) against real live prices. Run it for real, unattended, for
      much longer before treating this box as fully checked.
- [ ] A real signed-order gateway has been built, reviewed, and tested
      against Polymarket's actual order-placement API (in a way that
      can't accidentally place a real order during testing)
- [ ] Reconciliation (`recon/src/auth.rs`) has been verified against a
      real authenticated Polymarket response, not just self-consistency
      tests
- [ ] A real `RiskLimits` file exists with numbers a human actually chose
      on purpose (not copy-pasted test defaults) and has been signed with
      `SPREADFORGE_RISK_SIGNING_KEY`
- [ ] You understand and accept that the daily loss limit is a hard halt,
      the kill switch never resets itself, and every unwind failure
      requires a human
- [ ] You're starting with an amount of real capital you are fully
      prepared to lose entirely

If any box isn't checked, stay in PAPER mode.
