# SpreadForge

**In one sentence:** SpreadForge watches prediction-market prices on
Polymarket, looks for pairs of bets that are mispriced against each other,
and gives you a control panel (dashboard) to manage that safely across
multiple accounts.

Think of it like this: imagine two vending machines selling opposite
tickets to the same raffle. If "Team A wins" costs 40 cents and "Team A
loses" costs 55 cents, buying both guarantees you get $1 back for 95
cents — a free 5 cents, no matter who wins. SpreadForge's job is to spot
moments like that automatically, check that it's actually safe to act on,
and (eventually) place both trades. Everything is built with hard safety
limits and a kill switch, and nothing here has ever placed a real trade
with real money.

---

## ⚠️ Read this before anything else

- **No real trading has ever happened.** Every trade this project has
  ever made uses fake ("paper") money — there is no code path that signs
  and submits a real order to Polymarket yet.
- **The dashboard (web UI) is fully working today.** You can run it,
  create paper accounts, click every button, and watch alerts fire live.
  That part is genuinely done and tested.
- **The strategy now genuinely watches the live market — and the
  dashboard can watch it happen.** The same loop connects to Polymarket's
  real price feed, detects real (mis)pricing, and places simulated
  (paper) trades against it, verified against production, not a mock —
  and can run either standalone (`hotpath --mode paper`) or embedded
  inside the dashboard's own backend, in which case it trades against a
  real dashboard account and shows up live in the dashboard's own feeds.
  See "How to actually wire this up live" below.
- **Only run this on your own computer or a private server**, reachable
  only by you (localhost or an SSH tunnel/VPN — see the deploy guide
  below). Both backend services *refuse to start* if you try to make them
  listen on a public network address — that's on purpose. Opening this to
  the internet needs a login system added first, which doesn't exist yet.

If you keep these four points in mind, everything below will make sense.

---

## What it can do today (features)

- **Live PAPER-mode market scanning** — `hotpath --mode paper` connects
  to Polymarket's real live price feed, checks every watched market for
  a mispricing, and (in PAPER mode) simulates the trade against the real
  order book — no real money, no real order ever placed. See "How to
  actually wire this up live" below.
- **Data it won't trade on** — an opportunity is only believed if the
  price feed is healthy, every leg's book is current (confirmed by the
  live subscription, or fresh enough), no book is crossed, the size
  meets the exchange's minimum order size, and it wouldn't take more
  than a set share of the visible depth. Each local order book is also
  checked against the best bid/ask Polymarket reports alongside every
  update; a mismatch triggers a resync (or the book is dropped) instead
  of trading on a silently wrong book. Rejections say exactly why.
- **Paper results that don't flatter themselves** — each market's real
  taker fee (from Polymarket's own fee schedule) is charged per fill; a
  simulated fill "uses up" the book liquidity it took, so a lingering
  mispricing isn't re-filled against the same orders over and over; and
  a trade needs enough paper cash in the account.
- **Live dashboard** — a dark, trading-terminal-style webpage showing:
  - overall status (running/paused/unknown), a kill switch, and a live
    connection light that also turns amber if the stream goes quiet
  - a **System strip** showing where every number comes from and whether
    it's current: market-data feed health, the trading loop's state and
    counters, whether history is being saved, and how old the status is
  - performance numbers computed from the persisted paper-trade history
    (with sample sizes; "—" when there's no data, never a fake 0%)
  - a live feed of opportunities, each expandable to its full cost
    breakdown (per-leg best ask, VWAP, fees, book age), plus every
    rejection with its reason
  - a live feed of trade outcomes and fills, and a trade history tab
  - a live order book view with readable market names
  - an accounts panel: create accounts, turn them on/off, set limits,
    save each account's own Polymarket API credentials (encrypted before
    they're ever written to disk — see below), reset a tripped kill
    switch, and split capital between them
- **Real-time alerts** — built-in conditions covering data health (live
  stream down or silent, market feed disconnected, trading loop stopped,
  database writes failing, relationships file out of date) as well as
  trading risk (kill switch tripped, a risk check failed, daily loss limit
  approaching/breached, capacity limits), all appearing instantly
- **Hard safety limits, enforced in code, not just suggested** — every
  account has its own maximum order size, maximum exposure, maximum
  daily loss, etc. A dashboard command that tries to exceed those limits
  is rejected with a clear reason, and it's impossible to bypass this
  from the web UI
- **Kill switch** — one click stops all new trades instantly, globally or
  per account; it never clears itself, only an explicit reset does. While
  the global switch is tripped, Start is refused and newly created
  accounts start tripped too, so a halt can't be routed around
- **Full audit trail** — every command anyone issues from the dashboard
  is written to the database with who did it and when; a submitted API
  credential is redacted before that row is ever written, so the audit
  trail itself never becomes a place secrets leak from
- **Encrypted credential storage, per trading account** — each account
  can hold its own Polymarket API key/secret/passphrase, encrypted
  (AES-256-GCM) before it's written to the database. The dashboard only
  ever shows a masked identifier (like `****9f2a`) afterward, and it
  survives a restart — see "Credentials/secrets" below for what you need
  to set up to use this
- **Analytics** — the same profit/loss and performance numbers a backtest
  or research script computes are the exact numbers the dashboard shows
  (one shared source of truth, not two separate calculations), computed
  over the paper trades the bridge now actually records in PostgreSQL
  (opportunities, trades, orders, per-level fills) - and each paper
  account's ledger is rebuilt from that history after a restart

## What it can't do yet

- Actually sign and place a real order on Polymarket (the market-
  scanning/paper-trading loop above is real; only the "place a real
  order" gateway is still missing)
- Let a dashboard operator target a *specific* in-flight trade with
  Cancel/Emergency Hedge/Emergency Unwind — every trade this system runs
  resolves synchronously (filled, rejected, or unwound) within a single
  pass, so there's never a resting order sitting around to act on by id
- Let more than one person use it without them sharing the same computer
  or tunnel (no login/accounts-for-humans system yet — "accounts" in this
  project means *trading* accounts, not user logins)
- Model everything a real fill would face: a paper fill assumes it would
  have been first in line at the price levels it takes, and latency is
  only covered by the slippage buffer. Positions are valued at the
  settlement value a completed set locks in (or zero for leftover
  one-sided exposure) - never marked to a live price
- Show a real balance for a LIVE account (no exchange balance sync
  exists; the dashboard says so instead of showing zeros)

---

## How it works (the short version)

There are two halves that never talk to each other directly — they only
share a database and files, on purpose, so a bug in one can't reach into
the other's memory:

1. **The "brain" (Python)** — pulls market data from Polymarket, figures
   out which pairs of bets are actually the same event ("Team A wins" vs
   "Team A loses"), and studies past data to tune settings. This is slow,
   careful, offline work.
2. **The "reflexes" (Rust)** — designed to watch live prices, do the
   split-second math, run every trade through a hard safety check, and
   place two matched trades almost instantly. Fast, strict, online work.
   *(This is the part that isn't wired into a live loop yet — see the
   warning above.)*

On top of both of those sits the **dashboard**, built to manage everything
without ever weakening those safety checks:

```
  Your browser   →   dashboard-api   →   dashboard-bridge   →   trading engine
 (the webpage)        (Python web         (Rust — the only        pieces
                        server)            door in/out of the
                                            safety-checked
                                            trading state)
                                                  │
                                                  ▼
                                              PostgreSQL
                                        (history + audit log)
```

- **`dashboard-bridge`** (Rust) is the only thing allowed to touch trading
  accounts and safety limits. Every button in the web UI ultimately calls
  this, and it either accepts or rejects the request with a reason — it
  can't be talked around.
- **`dashboard-api`** (Python) is the web server your browser actually
  talks to. It never changes trading state itself; it just forwards
  requests to `dashboard-bridge` and streams live updates back to the
  page.
- **The webpage** shows live data the moment it happens (via a
  live connection), not by repeatedly asking "anything new?" every few
  seconds.

---

## Which markets does it scan? Can I choose?

**Polymarket lists well over 100,000 open markets** (checked live), far
more than one price-feed connection can usefully watch, so discovery is
scoped by default to the **500 most liquid markets with at least $10,000
of liquidity that haven't passed their end date**. Change that with
`--min-liquidity`, `--min-volume`, `--max-markets` (0 = no cap) and
`--include-expired`. Here's exactly how it decides what's tradable:

1. **Every market's own YES vs. NO** — automatic, for literally every
   active market. If "Team A wins?" exists, its YES and NO sides are
   always a valid pair by construction (only one can ever resolve true),
   so this needs no review.
2. **Groups of markets that are mutually exclusive by design** — e.g.
   "Which team wins the championship?" split into one market per team.
   Automatic *only* when Polymarket itself has grouped them on-chain
   (a shared `negRiskMarketID`) **and** the whole parent event checks
   out as complete: it isn't an "augmented" event (those can add
   outcomes later and carry placeholder/"Other" outcomes), and every one
   of its outcomes is either a tradable leg or has already resolved NO.
   Buying every listed outcome only guarantees a payout if nothing else
   can win - many real events fail this, and are left for review.
3. **Two separately-listed markets that are secretly the same bet** —
   **never automatic**, on purpose, even if the two markets' wording
   looks identical. This is the one place a human actually has to
   approve something: add an entry to
   `python/spreadforge/validation/curated_relationships.json` naming the
   two exact markets, which outcome of each to buy, who checked them, and
   why. The two legs must be opposite outcomes (YES of one, NO of the
   other) - YES on two equivalent markets pays 0 or 2, a bet, not an
   arbitrage, and is refused. Nothing else can ever turn this on for a
   pair of markets — that's a deliberate safety rule, not a missing
   feature.

To see what it would currently find (this only reads public data, it
doesn't trade anything):
```bash
cd python && python3 -m venv .venv && source .venv/bin/activate
pip install -e ".[dev]"
python -m spreadforge.discovery --out-dir config/relationships
```
This writes `config/relationships/relationships-latest.json` — a list of
everything it found and whether each one is `TRADABLE` or
`NEEDS_REVIEW` (with the reason), plus each market's own taker fee rate.
It takes about half a minute with the default scope.

## How to actually wire this up live

**This is built.** `rust/bin/hotpath` now has a real orchestrator loop
that connects the pieces above into one running process: it loads a
relationships file, starts the live price feed, recomputes arbitrage on
every real price update, runs the risk gate, and (in PAPER mode) drives
a matched trade through the execution state machine against a simulated
fill — no real order ever placed, no real money, no real credentials
needed:

```bash
cargo run -p hotpath --bin hotpath -- \
  --mode paper \
  --relationships-file config/relationships/relationships-latest.json
```

**Verified against Polymarket's real, live production WebSocket** (not a
mock): most recently subscribed to 928 real tokens across 464
relationships and processed thousands of updates with zero parse errors;
the book-consistency check caught and repaired two real desynced books
along the way. An earlier run had processed 2,116 updates across 200
tokens. That live check caught and fixed two real bugs in how
the feed parsed Polymarket's actual message format (a field name docs
research had gotten wrong) — see `docs/polymarket-api-notes.md` for the
full correction. Zero arbitrage opportunities were found in that run,
which is the *correct*, honest outcome for genuinely efficient real
markets over a short window — not a sign anything's broken.

**What genuinely still doesn't exist, and is needed only for real
("LIVE") trades:** a gateway that actually signs and submits a real
order to Polymarket. That needs wallet-signing (EIP-712/secp256k1),
which this project has never been asked to add as a dependency — a
deliberate, still-open decision, not an oversight. `--mode live` refuses
to run this loop even with a relationships file, in code, until that
exists.

**Now wired into the dashboard too.** The same loop runs embedded inside
`dashboard-bridge` (started the same way, just point `dashboard-bridge`
at a relationships file instead of `hotpath`):

```bash
cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge -- \
  --relationships-file config/relationships/relationships-latest.json
```

In that mode it trades against a real account in the dashboard's own
account registry and publishes every opportunity, fill, and rejection
live onto the dashboard's WebSocket feed — the Opportunity Scanner and
Live Execution panels show it happening in real time, no dashboard
frontend changes were needed since they were already built to display
exactly these events. The dashboard's Start/Pause/Stop New/Global Kill
Switch controls actually gate this loop now, too.

For the full explanation of exactly what the loop does, every flag it
takes, and everything else explained in detail, see
`docs/complete-guide.md` Section 4 and `docs/configuration-guide.md`
Section 6.

---

## Tech stack

| Piece | Technology |
|---|---|
| Trading engine (PAPER-mode live, real order gateway not yet built) | Rust |
| Research/backtesting/analytics | Python (pandas, SQLAlchemy) |
| Dashboard backend bridge | Rust (axum) |
| Dashboard API server | Python (FastAPI) |
| Web UI | React + TypeScript + Vite |
| Database | PostgreSQL |

---

## What you need before you can use it

### To run the dashboard on your own computer (works today)

A checklist of software to install first:

- [ ] **Rust** (to build/run `dashboard-bridge`) — [rustup.rs](https://rustup.rs)
- [ ] **Python 3.11+** (to run `dashboard-api`)
- [ ] **Node.js 20+** (to run the web UI)
- [ ] **PostgreSQL 14+** (to store history and the audit log)

No Polymarket account, API key, or crypto wallet is needed for this —
the dashboard works fully with fake ("paper") accounts you create
yourself in the UI.

### Credentials/secrets — what's actually required right now

Copy `.env.example` to `.env` and fill it in. Here's what each thing
is and whether you actually need it yet:

| Variable | Do you need it now? | What it's for |
|---|---|---|
| `DATABASE_URL` | **Yes** | Where your PostgreSQL database lives |
| `SPREADFORGE_SECRETS_MASTER_KEY` | Optional | Encrypts a trading account's saved API credentials at rest. Genuinely used now: without it (and a database), the dashboard's "Set Credentials" form on an account refuses to save anything — set a real random value if you want to use that |
| `DASHBOARD_BRIDGE_BIND_ADDR` | No, has a working default | Which local address the Rust bridge listens on |
| `DASHBOARD_API_BIND_HOST` / `DASHBOARD_API_BIND_PORT` | No, has a working default | Which local address the Python API listens on |
| `DASHBOARD_BRIDGE_URL` / `DASHBOARD_BRIDGE_WS_URL` | No, has a working default | How the Python API finds the Rust bridge |
| `VITE_DASHBOARD_API_URL` / `VITE_DASHBOARD_WS_URL` | No, has a working default | How the webpage finds the Python API |

Everything below is **only needed once real trading is built and you're
ready to try it with a real Polymarket account** — skip all of this for
now:

| Variable | What it's for |
|---|---|
| `POLYMARKET_WALLET_PRIVATE_KEY` | Your Polymarket wallet's private key (extremely sensitive — never share it) |
| `POLYMARKET_FUNDER_ADDRESS` | The wallet address that holds your trading funds |
| `POLYMARKET_API_KEY` / `POLYMARKET_API_SECRET` / `POLYMARKET_API_PASSPHRASE` | Polymarket's own API login credentials |
| `POLYGON_RPC_URL` | Access to a Polygon blockchain node (Polymarket runs on Polygon) |
| `SPREADFORGE_RISK_LIMITS_FILE` / `SPREADFORGE_RISK_SIGNING_KEY` | A signed file proving a human approved the safety limits, required before real ("LIVE") trading is allowed to start |

---

## Quick start (run it on your own computer)

Open four terminal windows/tabs.

**1. Start a database:**
```bash
createdb spreadforge
psql -d spreadforge -f sql/migrations/0001_initial_schema.sql
psql -d spreadforge -f sql/migrations/0002_dashboard_accounts.sql
```

**2. Start the Rust bridge** (holds trading accounts + safety limits):
```bash
cd rust
cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge
```

**3. Start the Python API** (what the webpage talks to):
```bash
cd dashboard-api
pip install -e ".[dev]"
DATABASE_URL=postgresql://localhost:5432/spreadforge \
  uvicorn spreadforge_dashboard_api.main:app --host 127.0.0.1 --port 8000
```

**4. Start the webpage:**
```bash
cd frontend
npm install
npm run dev
```

Now open **http://127.0.0.1:5173** in your browser. Create an account,
click around, and try tripping the kill switch — everything you see
updates live.

---

## Deploying this to a server

### The safe way (recommended): a private server, reached over a tunnel

This gives your team access without exposing anything to the public
internet or changing any code — because **neither backend service will
start if you tell it to listen on a public address**, by design.

1. Set up the server with the same checklist as above (Rust, Python,
   Node, PostgreSQL).
2. Run all three services (bridge, API, webpage) on the server exactly
   as in the Quick Start above — they'll bind to `127.0.0.1` there too.
3. Anyone who needs access connects with an SSH tunnel:
   ```bash
   ssh -L 5173:127.0.0.1:5173 -L 8000:127.0.0.1:8000 -L 8100:127.0.0.1:8100 you@your-server
   ```
4. They open `http://127.0.0.1:5173` in their own browser — it now
   quietly routes through the tunnel to the real server.

This is the officially supported way to share this today. It needs no
code changes and doesn't create any new security risk.

### If you actually need it reachable directly over the network

This is **not supported yet on purpose**, because right now *anyone* who
can reach the web address could create accounts, trip the kill switch, or
change safety limits — there is no login system. Before doing this, the
project would need:

1. Real authentication added to `POST /command` (at minimum a shared
   secret; ideally a proper per-person login)
2. The loopback-only checks in `rust/dashboard-bridge/src/main.rs` and
   `dashboard-api/spreadforge_dashboard_api/config.py` deliberately
   relaxed (they currently refuse to bind anywhere but `127.0.0.1` — this
   is intentional and won't silently go away)
3. HTTPS in front of it (a reverse proxy like nginx/Caddy, since neither
   service terminates HTTPS itself)

Don't attempt this without doing all three — use the SSH tunnel method
above instead.

### Running the services long-term (so they survive a reboot)

Whichever machine you run this on, use a process manager instead of
leaving a terminal window open — `systemd` (Linux), `pm2` (for the
frontend), or a Docker Compose setup all work fine. This project doesn't
ship one yet; the three commands under Quick Start are what each service
needs to run.

---

## Project layout

```
rust/
  common/, feed/, book/, arb/, execution/, risk/, recon/  → the trading-engine pieces (not yet wired into a live loop)
  bin/hotpath/       → mode selection + the LIVE-mode safety gate
  accounts/          → trading-account model + encrypted-secret storage
  events/            → the live event bus every part reports onto
  dashboard-bridge/  → the only door in/out of trading state (see "How it works")

python/
  spreadforge/discovery, validation, backtest, analytics, optimizer  → the "brain" described above

dashboard-api/    → the Python web server the dashboard talks to
frontend/         → the React web UI (the dashboard itself)
sql/migrations/   → the database schema
docs/             → detailed build history and design notes
```

## Where to read more

- **`docs/complete-guide.md`** — the comprehensive guide: every feature
  explained simply, a full worked example of a trade start to finish,
  and the complete step-by-step plan for wiring this up to actually scan
  the market and trade (what to build, in what order, and what's needed
  for each mode)
- **`docs/configuration-guide.md`** — the exact reference: which file
  every key/setting actually goes in (and which ones don't do anything
  yet), full database setup, how to produce a signed risk-limits file,
  and a quick index of where to toggle every setting
- `docs/phase-build-log.md` — the detailed, phase-by-phase build log for
  the trading-engine pieces (Rust hot path + Python cold path)
- `docs/dashboard-extension-plan.md` — the full, detailed build log for
  the dashboard/accounts/alerts system, including every known gap and
  limitation, kept up to date as the project's continuity record
- `docs/polymarket-api-notes.md` — notes on Polymarket's API from
  building the feed/reconciliation pieces
- `frontend/README.md` — dashboard-specific run instructions

## Modes (for the trading engine, once it's live-wired)

`DISCOVERY | MONITOR | PAPER | SHADOW | LIVE`, selected via
`SPREADFORGE_MODE`. `LIVE` refuses to start without both a
`--confirm-live` flag and a signed risk-limits file present — see
`SPREADFORGE_RISK_LIMITS_FILE`/`SPREADFORGE_RISK_SIGNING_KEY` above.

## Secrets

All secrets are environment variables only, read from `.env`, which is
gitignored and must never be committed. `.env.example` documents every
name with a placeholder value.
