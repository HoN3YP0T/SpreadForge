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
2. **Core Performance** — the analytics numbers above, a 30-day
   profit/loss chart, and a form to adjust strategy thresholds live.
3. **Opportunity Scanner** — a live list of every opportunity the
   strategy has found or rejected, updating instantly.
4. **Live Execution** — a live list of every trade's progress through
   the states in Section 2.7, plus buttons to cancel a trade or force an
   emergency hedge/unwind.
5. **Order Book** — live best-price view per market.
6. **Accounts** — every trading account's balance/positions/limits, a
   form to create new accounts, per-account enable/disable/mode/limits/
   kill-switch-reset controls, and capital-allocation controls (split
   capital across accounts either manually or automatically).

Nothing on the page polls the server on a timer — everything updates the
instant it happens, over one live connection.

### 2.12 The 10 real-time alerts

The dashboard watches for these conditions continuously and surfaces them
the moment they're true, with a plain-English message each time:

1. **Kill Switch Tripped** — critical
2. **Risk Check Rejected** — a proposed trade failed a hard safety check
3. **Reconciliation Mismatch** — critical, local state disagreed with the exchange
4. **Daily Loss Limit Warning** — an account is at 80%+ of its daily loss cap
5. **Daily Loss Limit Breached** — critical, the cap has actually been hit
6. **Unhedged Notional Warning** — an account is carrying too much unhedged exposure
7. **Concurrent Trades At Capacity** — an account has hit its max simultaneous trades
8. **Open Orders At Capacity** — an account has hit its max resting orders
9. **Opportunity Rejection Spike** — most recent opportunities are being rejected, a sign settings may need attention
10. **Order Book Feed Stale** — a market's price data hasn't updated recently enough to trust

### 2.13 Every dashboard command

Everything the dashboard can do goes through one single, validated,
logged path — nothing bypasses it:

- **Global**: Start, Pause, Stop New (finish existing trades but start no
  new ones), Cancel a trade, Emergency Hedge, Emergency Unwind, trip or
  reset the kill switch for every account at once
- **Per account**: create, enable/disable, switch PAPER↔LIVE, set that
  account's own risk limits (capped by the platform-wide ceiling — an
  account can never be given *more* room than the platform allows),
  reset that one account's kill switch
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

### 4.1 What already exists vs. what you need to build

Every piece described in Section 2.2-2.8 exists as **tested, working
Rust code that nothing currently calls in sequence.** `rust/bin/hotpath`
— the one binary meant to run the whole thing — today only picks a mode
and enforces the LIVE-mode safety gate (Section 4.5). It does not load a
relationships file, does not start the feed, and does not call arb, risk,
or execution at all. Building that missing orchestration loop is the
single largest remaining piece of engineering in this project.

### 4.2 The orchestrator, step by step

This is the concrete plan, in order. Nothing here requires a new external
dependency for the PAPER-mode version (Section 4.3) — every crate
mentioned already exists and is already tested.

**Step 1 — Load the relationships file at startup.**
Read the JSON file `discovery` produces (Section 2.1) and build a
`spreadforge_arb::RelationshipIndex::from_config(...)` from it. This
index is what lets the system efficiently know "which relationships
touch this token" without rescanning everything.

**Step 2 — Start the live feed, subscribed to every token in that index.**
Construct a `spreadforge_feed::FeedEngine` and call `.run()` in its own
async task. Pass it every unique `token_id` the relationship index
references.

**Step 3 — On every book update, recheck just the affected relationships.**
`FeedEngine` already has a `with_event_bus(...)` builder that publishes a
`BookUpdate` event whenever a price changes. The orchestrator subscribes
to that bus and, for each `BookUpdate`, calls
`spreadforge_arb::recompute_for_token(&index, &book_store, &token_id,
&params, probe_size)` — this only re-evaluates relationships touching
that one token, not the whole universe, so it stays fast as the number
of watched markets grows.

**Step 4 — Run every opportunity through the risk gate.**
For each `Opportunity` that comes back, call
`spreadforge_risk::pre_trade_check(...)` against that account's
`RiskState`/`RiskLimits`/`KillSwitch` before doing anything else. If it
fails, stop — log why and move on, never override this.

**Step 5 — Drive an approved opportunity through the execution state machine.**
Create a `spreadforge_execution::ExecutionMachine`, and call `.apply(...)`
with each event as the trade progresses (`BeginValidation` →
`ValidationPassed` → `RiskApproved` → `Leg1Submitted` → ... — see
Section 2.7). Each order actually gets submitted through an
`OrderGateway` — in PAPER mode, the existing `PaperGateway` (it simulates
a realistic fill by walking the real live book).

**Step 6 — Periodically reconcile.**
On a timer (e.g. every 30-60 seconds), call `spreadforge_recon::reconcile(...)`
to compare local state against what the exchange actually reports, and
apply any corrections it finds.

**Step 7 — Feed everything through the event bus.**
Every one of the crates above already has an `emit.rs` sibling module
built specifically for this (see `docs/dashboard-extension-plan.md`) —
`arb::emit`, `execution::emit`, `risk::emit`, `recon::emit` each wrap the
real function and additionally publish the matching event. Call the
`_emit` versions instead of the plain versions and the dashboard shows
everything live with zero extra work on the dashboard side.

**Where this all goes:** this loop belongs in `rust/bin/hotpath/src/main.rs`
(replacing today's "print a message and exit" ending), most likely
spawning one long-running async task per mode that isn't `DISCOVERY`.

### 4.3 The safe milestone: PAPER-mode live scanning

Steps 1-7 above, run in `PAPER` mode with the existing `PaperGateway`,
gets you **the real strategy watching real live Polymarket prices and
placing fully simulated trades** — genuinely useful for confidence-
building and tuning — **without ever needing real credentials, real
money, or a signed-order gateway.** This is the recommended first target:
it proves the whole pipeline actually works together before anyone
touches real funds.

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

- [ ] The full orchestrator loop (Section 4.2) has been built and has run
      successfully in PAPER mode for a meaningful stretch of real time
      against real live prices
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
