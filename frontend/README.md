# SpreadForge Dashboard (frontend)

Dark trading-terminal UI for the SpreadForge multi-account dashboard.
React + TypeScript + Vite, no state-management or charting libraries -
live data comes entirely from `dashboard-api`'s `GET /api/state` (fetched
once, plus after any accepted mutation command) and `GET /ws/events`
(every update after). Nothing here polls a REST endpoint on a timer, and
nothing here writes state directly - every control posts to
`dashboard-api`'s `POST /api/command`, which forwards to
`dashboard-bridge`'s `POST /command`, the sole validated/atomic/audited
mutation path.

## Panels

- **Top status bar** - connection status, trading status controls
  (Start/Pause/Stop New), live-mode lock indicator, global kill switch
  trip/reset, command version, clock.
- **Core Performance** - analytics summary and daily P&L (from
  `python/spreadforge/analytics/metrics.py` via `dashboard-api`), plus
  strategy threshold controls.
- **Opportunity Scanner** - live feed of `OpportunityFound`/
  `OpportunityRejected` bus events.
- **Live Execution** - live feed of `StateTransition`/`Fill` bus events,
  plus Cancel/EmergencyHedge/EmergencyUnwind controls.
- **Order Book** - live best bid/ask per token from `BookUpdate` events.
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
