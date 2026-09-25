# SpreadForge Dashboard (frontend)

Dark trading-terminal UI for the SpreadForge multi-account dashboard.
React + TypeScript + Vite, no state-management or charting libraries -
live data comes entirely from `dashboard-api`'s `GET /api/state` (fetched
on load, on every stream reconnect, after trade/kill-switch events and
accepted commands) and `GET /ws/events` (every update after, delivered to
React in ~150ms batches). Nothing here polls a REST endpoint on a timer, and
nothing here writes state directly - every control posts to
`dashboard-api`'s `POST /api/command`, which forwards to
`dashboard-bridge`'s `POST /command`, the sole validated/atomic/audited
mutation path.

## Panels

- **Top status bar** - live-stream status (amber when the heartbeat goes
  quiet), trading status (`STATUS UNKNOWN` until the bridge reports one),
  Start/Pause/Stop New, live-mode lock indicator, global kill switch
  trip/reset (reason required), command version, clock.
- **System strip** - where every number comes from: market-data feed
  health, trading-loop state and counters, whether history is persisted,
  and how old the status is. Pushed by the bridge every ~2s.
- **Core Performance** - analytics over persisted paper trades (with
  sample sizes; "—" when there's no data) and daily P&L, plus the live
  strategy thresholds form (fields the loop doesn't enforce are marked).
- **Opportunity Scanner** - live `OpportunityFound`/`OpportunityRejected`
  events; click a row for the full cost breakdown or rejection reason.
- **Execution** - live trade outcomes (with realized P&L) and simulated
  fills (with fees), plus a History tab of persisted trades.
- **Order Book** - top of book per token with market names, sizes, and
  time since last change; crossed books are flagged.
- **Accounts** - per-account balances/positions/risk state, account
  creation, enable/disable/mode/limits/kill-switch-reset controls, and
  capital allocation (manual/automatic).

## Running

```
npm install
cp .env.example .env.local   # if you need non-default dashboard-api URLs
npm run dev
```

Requires `dashboard-bridge` and `dashboard-api` running (see
`docs/dashboard-extension-plan.md` for how to start both). Defaults to
`http://127.0.0.1:8000` / `ws://127.0.0.1:8000/ws/events` - override via
`VITE_DASHBOARD_API_URL` / `VITE_DASHBOARD_WS_URL`.

```
npm run build   # tsc -b && vite build
npm run lint    # oxlint
```
