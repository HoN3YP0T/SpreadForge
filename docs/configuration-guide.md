# Configuration & Setup Reference

**Exactly** where every key/setting goes, which file actually reads it,
and how to set up the database — checked against the real code, not
described from memory. Where something is documented as an env var but
nothing actually reads it yet, that's called out explicitly rather than
left for you to discover the hard way.

This is the detailed reference. For what each feature *does*, see
`docs/complete-guide.md`. For a quick start, see the main `README.md`.

---

## 1. The one thing to understand first: where `.env` actually gets read from

There is **one** `.env.example` at the repo root, but the four different
programs that make up this project **do not all load it the same way**:

| Program | How it reads env vars |
|---|---|
| `dashboard-bridge` (Rust) | **Real process environment only.** No file is ever auto-loaded. |
| `hotpath` (Rust) | Same — real process environment only. |
| `python/spreadforge/...` (discovery, backtest, analytics, optimizer) | Auto-loads a file at **`python/.env`** specifically (hardcoded path), if it exists — *not* the repo root |
| `dashboard-api` (Python/FastAPI) | Auto-loads the nearest `.env` walking **up from wherever you launched it**, e.g. if you `cd dashboard-api` first, it'll find repo-root `.env` |
| `frontend` (Vite) | Only reads `frontend/.env` / `frontend/.env.local` — **never** the repo-root `.env` |

Because of that inconsistency, **the one method guaranteed to work for
every single one of them** is: put your real values in one `.env` file
at the repo root, then load it into your shell **before** starting
anything, in the same terminal:

```bash
cd /path/to/SpreadForge
cp .env.example .env
# edit .env with a real editor now, then:
set -a
source .env
set +a
```

Do this once per terminal session, then every command below (Rust,
Python, and `npm run dev`) will see the real values — including the
frontend, since Vite gives real shell-exported `VITE_...` variables
priority over anything in a `.env` file.

If you'd rather not re-export every terminal session, the per-component
alternative is: copy the relevant values into `python/.env` (for the
Python research tools) and `frontend/.env.local` (for the web UI) as
well — `frontend/.env.example` already exists as a template for that
one.

---

## 2. Every key: which file, what it's for, does it actually do anything yet

### 2.1 Required today

| Key | Goes in | What it does |
|---|---|---|
| `DATABASE_URL` | root `.env` (exported), or `python/.env` for the research tools, or passed directly on the `uvicorn`/`dashboard-bridge` command line | Postgres connection string. Read by `dashboard-api`, `dashboard-bridge` (for audit persistence, optional there), and `python/spreadforge/common/db.py` (backtest/analytics/optimizer). Format: `postgresql://USER:PASSWORD@HOST:PORT/DBNAME` |

### 2.2 Optional, have working defaults (only set these to change the default)

| Key | Goes in | Default | What it does |
|---|---|---|---|
| `DASHBOARD_BRIDGE_BIND_ADDR` | shell env, or `--bind-addr` flag | `127.0.0.1:8100` | Where the Rust bridge listens. Refuses anything non-loopback. |
| `DASHBOARD_API_BIND_HOST` | shell env | `127.0.0.1` | Where the Python API listens. Refuses anything non-loopback. |
| `DASHBOARD_API_BIND_PORT` | shell env | `8000` | Same, the port. |
| `DASHBOARD_BRIDGE_URL` | shell env | `http://127.0.0.1:8100` | How `dashboard-api` finds `dashboard-bridge`. |
| `DASHBOARD_BRIDGE_WS_URL` | shell env | `ws://127.0.0.1:8100/ws/events` | Same, for the live event stream. |
| `VITE_DASHBOARD_API_URL` | **`frontend/.env.local`** (or exported `VITE_...` shell var — see Section 1) | `http://127.0.0.1:8000` | How the webpage finds `dashboard-api`. |
| `VITE_DASHBOARD_WS_URL` | **`frontend/.env.local`** | `ws://127.0.0.1:8000/ws/events` | Same, for live updates. |
| `SPREADFORGE_MODE` | shell env, or `--mode` flag on `hotpath` | `discovery` | See `docs/complete-guide.md` Section 2.9 |
| `SPREADFORGE_SECRETS_MASTER_KEY` | shell env (never write this to a file that gets committed) | unset | Encrypts a trading account's API key/secret/passphrase at rest before it's written to Postgres. Genuinely used now: `dashboard-bridge`'s `AccountSetCredentials` command (Accounts panel → "Set Credentials") refuses to run without both this **and** `--database-url` set — there is no in-memory-only fallback, see Section 2.3a below. |

### 2.2a Storing a trading account's own API credentials in the database

Each *trading account* (Section 2.11's Accounts panel — not a human
login, this project doesn't have those) can hold its own Polymarket API
key/secret/passphrase, submitted through the dashboard's "Set
Credentials" form on that account's card and encrypted (AES-256-GCM)
before it ever reaches Postgres. This is separate from, and doesn't
replace, the single `POLYMARKET_API_KEY`/`_SECRET`/`_PASSPHRASE` set in
Section 2.3 below (those are for `rust/recon`'s own request signing, a
different code path) — this is what lets several trading accounts, each
with their own real Polymarket credentials, exist side by side.

Two things both have to be configured for this to work at all, or the
command is rejected outright with a clear reason:

- `SPREADFORGE_SECRETS_MASTER_KEY` (above) — the encryption key. This one
  key still lives in an env var, not the database itself (you can't
  encrypt secrets with a key stored next to them).
- `--database-url` / `DATABASE_URL` on `dashboard-bridge` — a real
  Postgres. Without it, "storing" a credential would only ever live in
  RAM and vanish on the next restart, which isn't actually storing it —
  so this command refuses rather than silently pretending to have saved
  something durable.

Once both are set, credentials genuinely survive a `dashboard-bridge`
restart: on startup it reads every account (and its risk limits and
masked credential status) back from Postgres and rebuilds its in-memory
registry from that — see `docs/dashboard-extension-plan.md`'s "Known
gaps" section (the `AccountSetCredentials` entry) for the full
technical story. What you'll see afterward is only ever a masked
identifier like `****9f2a` — the dashboard never displays, and this
bridge never logs, the real value again after it's saved.

### 2.3 Needed once you build real signing / go toward LIVE trading (see `docs/complete-guide.md` Section 4)

| Key | Goes in | What it does |
|---|---|---|
| `POLYMARKET_WALLET_PRIVATE_KEY` | root `.env`, never committed | Your wallet's private key. Extremely sensitive. |
| `POLYMARKET_FUNDER_ADDRESS` | root `.env` | The address holding your trading funds. |
| `POLYMARKET_API_KEY` / `POLYMARKET_API_SECRET` / `POLYMARKET_API_PASSPHRASE` | root `.env` | Polymarket's own API credentials, used by `rust/recon`'s request signing. |
| `POLYGON_RPC_URL` | root `.env` | Access to a Polygon node, for on-chain reads. |
| `SPREADFORGE_RISK_LIMITS_FILE` | shell env, or `--risk-limits-file` flag | Path to a **signed** risk-limits JSON file (see Section 4 below — nothing generates this file for you yet). |
| `SPREADFORGE_RISK_SIGNING_KEY` | shell env only, never write this to a file that gets committed | The HMAC key that produced/verifies that signature. |

### 2.4 Exist in `.env.example`, but **nothing reads them yet** — don't expect these to do anything

Found by checking the actual code, not assumed:

| Key | What you'd expect | What actually happens today |
|---|---|---|
| `POLYMARKET_GAMMA_API_URL` | Change which Gamma API endpoint `discovery` calls | **Does nothing.** `discovery/__main__.py` constructs `GammaClient()` with no arguments, so it always uses the hardcoded default URL in `gamma_client.py`, regardless of this variable. |
| `POLYMARKET_CLOB_API_URL` / `POLYMARKET_CLOB_WS_URL` | Change which CLOB endpoints the feed/recon connect to | **Now read** by `hotpath`/`dashboard-bridge`'s `--ws-url`/`--rest-url` flags (Section 6 below), which default to these env vars if set — no longer reserved/unused. |
| `POLYMARKET_CHAIN_ID` | Select which chain (Polygon mainnet = 137) | Informational only right now — nothing reads it. |

If you want any of the first two to actually take effect, that's a small
code change (pass `Settings.from_env()`'s values into `GammaClient(...)`,
and thread the CLOB URLs into the orchestrator when it's built) — not
done yet.

---

## 3. Database setup, in full

```bash
# 1. Make sure PostgreSQL is installed and running.
#    (Ubuntu/Debian: sudo apt install postgresql && sudo service postgresql start)
#    (macOS with Homebrew: brew install postgresql && brew services start postgresql)

# 2. Create a database. Using your own OS user is simplest locally:
createdb spreadforge

# 3. Apply the schema, IN ORDER (0002 adds a column to a table 0001
#    creates, so this order matters):
psql -d spreadforge -f sql/migrations/0001_initial_schema.sql
psql -d spreadforge -f sql/migrations/0002_dashboard_accounts.sql

# 4. Point DATABASE_URL at it. If `createdb` above just worked with no
#    username/password prompt, this is usually enough:
export DATABASE_URL="postgresql://localhost:5432/spreadforge"
```

**If step 2 or 4 asks for a password / refuses your connection**, your
Postgres install is using password auth instead of trusting local
connections. Fix by creating a role with a password and using it in the
URL instead:

```bash
sudo -u postgres psql -c "CREATE USER spreadforge WITH PASSWORD 'pick-a-real-password';"
sudo -u postgres psql -c "CREATE DATABASE spreadforge OWNER spreadforge;"
psql -d spreadforge -U spreadforge -f sql/migrations/0001_initial_schema.sql
psql -d spreadforge -U spreadforge -f sql/migrations/0002_dashboard_accounts.sql
export DATABASE_URL="postgresql://spreadforge:pick-a-real-password@localhost:5432/spreadforge"
```

**Verify it worked:**
```bash
psql -d spreadforge -c "\dt"
```
You should see 15 tables, including `opportunities`, `trades`, `accounts`,
and `dashboard_commands`.

**A separate database for automated tests** (optional, but keeps test
data out of your real one): repeat the same steps with a different name,
e.g. `spreadforge_test`, and point `DATABASE_URL`/`TEST_DATABASE_URL` at
that instead when running `cargo test`/`pytest`.

---

## 4. Producing a signed risk-limits file

This only matters once you're ready to attempt LIVE mode (Section 6 of
`docs/complete-guide.md`) — skip this entirely for PAPER-mode use.

**There was no command-line tool that did this before this guide was
written** — the signing function (`spreadforge_risk::sign_risk_limits`)
existed and was tested, but was previously only ever called from Rust's
own test code. `rust/risk/examples/sign.rs` now exists specifically to
close that gap - it's a small, offline, non-trading utility (no network
calls, no dependency on anything else running) that writes a real signed
file:

```bash
export SPREADFORGE_RISK_SIGNING_KEY="pick-a-real-long-random-key"
cargo run -p spreadforge-risk --example sign -- "your-name-or-email"
```

This writes `signed_risk_limits.json` in whatever directory you ran it
from (already covered by `.gitignore`'s `signed_risk_limits*.json`
pattern, so it can never be accidentally committed). **Open
`rust/risk/examples/sign.rs` and edit the `RiskLimits` values first** —
the ones in the file are placeholders, not a recommendation; a human
should choose every one of those numbers on purpose.

Keep `SPREADFORGE_RISK_SIGNING_KEY` somewhere safe and separate from the
file it produced — the whole point of the signature is that the file
alone can't be forged without that key. Point
`SPREADFORGE_RISK_LIMITS_FILE` at the resulting `signed_risk_limits.json`
and use the **same** `SPREADFORGE_RISK_SIGNING_KEY` value when you later
start `hotpath --mode live --confirm-live`. Verified end-to-end while
writing this guide: a file produced this way was accepted by
`hotpath --mode live --confirm-live`, and rejected when either the file
was signed with a different key or the wrong key was supplied at
startup.

---

## 5. Where to toggle each setting — quick index

| I want to... | Where |
|---|---|
| Switch between PAPER/DISCOVERY/MONITOR/SHADOW/LIVE | `SPREADFORGE_MODE` env var, or `hotpath --mode ...` flag |
| Change a specific account's own risk limits | Dashboard → Accounts panel → "Set Limits" (capped by the platform-wide ceiling, see below) |
| Change the platform-wide ceiling every account's limits are capped by | `rust/dashboard-bridge/src/main.rs::default_ceilings()`, or supply a real signed risk-limits file via `SPREADFORGE_RISK_LIMITS_FILE` (Section 4) |
| Change strategy thresholds (min edge, max slippage, etc.) live | Dashboard → Core Performance panel → "Strategy Thresholds" form (applies instantly, no restart) |
| Add/remove which markets are allowed to trade as a cross-market pair | Edit `python/spreadforge/validation/curated_relationships.json`, then re-run `python -m spreadforge.discovery` |
| Restrict discovery to certain market categories | Not built — would mean editing `python/spreadforge/discovery/gamma_client.py`'s `get_all_current_markets()` to pass a `tag`/category filter (see `docs/complete-guide.md` Section 2.1) |
| Change the fee assumption used in the net-edge math | `rust/arb/src/fees.rs::FeeSchedule` — currently only ever constructed directly in code/tests, nothing loads it from a file yet |
| Turn dashboard command audit logging to Postgres on/off | Set (or unset) `DATABASE_URL` before starting `dashboard-bridge` — with it unset, commands still work, just aren't written to Postgres |
| Change which address/port each service listens on | The `*_BIND_ADDR`/`*_BIND_HOST`/`*_BIND_PORT` vars in Section 2.2 above — none of them can be set to a non-loopback address, on purpose |
| Change where the webpage looks for the API | `frontend/.env.local` — `VITE_DASHBOARD_API_URL` / `VITE_DASHBOARD_WS_URL` |
| Trip or reset the kill switch | Dashboard → Status bar (global) or Accounts panel (per account) — never a config file, always an audited live action |
| Split capital across accounts | Dashboard → Accounts panel → capital allocation controls (manual amounts, or "Allocate Automatically") |

---

## 6. Making it actually watch the market live (and now, the dashboard too)

**This is built now** - the orchestration loop (`rust/orchestrator`, the
`spreadforge-orchestrator` crate) does: load a relationships file → start
the live price feed → recheck relationships as prices move → run the
risk gate → drive the trade state machine through `PaperGateway`. Two
ways to turn it on, both using `--relationships-file`:

```bash
# Standalone (bin/hotpath) - its own local, in-memory risk state, no dashboard.
cargo run -p hotpath --bin hotpath -- \
  --mode paper \
  --relationships-file config/relationships/relationships-latest.json

# Embedded in dashboard-bridge - trades a real dashboard account, publishes
# every opportunity/fill/rejection onto the dashboard's live WebSocket feed.
cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge -- \
  --relationships-file config/relationships/relationships-latest.json
```

Without that flag, either binary behaves exactly as it did before this
was built - fully backward compatible. The full explanation of what the
loop actually does, plus the real live-connection verification that
caught and fixed two wire-format bugs along the way, is
`docs/complete-guide.md` Section 4 (see Section 4.2a specifically for how
the embedded, dashboard-driven version differs) - read that for the
details; this section just points you at the commands.

**Useful flags** (all optional, sensible defaults if omitted - the same
set on both binaries, except `dashboard-bridge` has no `--mode` since its
loop is always PAPER-mode, gated by the dashboard's own Start/Pause/Stop
New commands instead):

| Flag | What it does |
|---|---|
| `--probe-size` | Size to check/trade each relationship at (default `10`; must be > 0; capped live by the `max_order_size` threshold) |
| `--min-net-edge` | Initial minimum edge (USDC) before acting (default `0.01`). In `dashboard-bridge` this seeds the dashboard's `min_net_edge` threshold, which can then be changed live |
| `--fee-rate-bps` | Taker fee rate assumed **only** for markets whose own rate isn't in the relationships file (discovery records each market's real rate from Gamma's `feeSchedule`). Default `700` - the highest documented category rate - so an unknown fee never inflates an edge |
| `--paper-capital` | `bin/hotpath` only: simulated starting cash for its one PAPER account (default `10000`); trades needing more cash are refused |
| `--risk-limits-file` | Same signed file Section 4 above produces - only `.limits` is used outside LIVE mode, and only by `bin/hotpath`; `dashboard-bridge`'s embedded loop always uses whichever account it's trading own risk limits instead |
| `--ws-url` / `--rest-url` | Override the Polymarket endpoints (also settable via the now-actually-used `POLYMARKET_CLOB_WS_URL`/`POLYMARKET_CLOB_API_URL` env vars) |

Only real ("LIVE") trades still need the one piece that's genuinely
missing from the codebase: a gateway that signs and submits a real order
(`docs/complete-guide.md` Section 4.4) - `--mode live` refuses to run
this loop even with a relationships file, in code, regardless of flags,
until that exists (this refusal only applies to `bin/hotpath` - the
embedded loop in `dashboard-bridge` is always PAPER-mode by construction,
there is no `--mode` flag to even try to set it to LIVE).

---

## 7. Sanity-check everything is wired correctly

```bash
# Database
psql -d spreadforge -c "\dt"                      # should list 15 tables

# Rust bridge (after `cargo run -p spreadforge-dashboard-bridge --bin dashboard-bridge`)
curl -s localhost:8100/health                      # "ok"
curl -s localhost:8100/state                        # a JSON snapshot

# Python API (after starting uvicorn)
curl -s localhost:8100/status                       # live system status (feed, loop, persistence)
curl -s localhost:8000/health                        # {"api":true,"bridge":true,"database":true}

# Frontend (after `npm run dev`)
# open http://127.0.0.1:5173 - the status bar's dot should be green ("live")
# and the System strip under it shows where every number comes from:
# market-data feed health, trading-loop state, whether history is saved.
```

**Strategy thresholds are live.** The dashboard's Strategy Thresholds form
writes straight through to the running loop (`min_net_edge`,
`max_slippage_bps`, `max_book_age_ms`, `max_order_size`,
`max_participation_pct` take effect on the next evaluation). `min_ev`,
`min_fill_probability` and `max_unhedged_time_s` are stored but not
enforced (no model exists for them); the form labels them "not enforced".

**Network guards.** Both services refuse requests whose `Host` header
isn't a loopback name (DNS-rebinding protection) and WebSocket
connections from non-loopback browser origins. If you reach the dashboard
through a named tunnel host, allow it explicitly:
`DASHBOARD_API_ALLOWED_HOSTS` / `DASHBOARD_API_ALLOWED_ORIGINS`
(dashboard-api) and `DASHBOARD_ALLOWED_HOSTS` / `DASHBOARD_ALLOWED_ORIGINS`
(dashboard-bridge), each comma-separated.

If `dashboard-api`'s health check shows `"bridge":false`, it started
before the Rust bridge, or `DASHBOARD_BRIDGE_URL` doesn't match where the
bridge is actually listening — check Section 2.2.
