// Real-time alert conditions, each a pure function of the already-collected
// DashboardState (bus events + latest snapshot/heartbeat), the event-stream
// connection, and a wall-clock reading. Nothing here calls the API or keeps
// its own event log, so alerts can never drift from what the panels show.

import type { DashboardState } from "./reducer";
import type { StreamConnection } from "./useEventStream";
import { fmtAge } from "../format";

export type AlertSeverity = "critical" | "warning";

export type AlertCondition =
  | "event_stream_down"
  | "event_stream_stale"
  | "event_stream_lagged"
  | "orchestrator_stopped"
  | "market_feed_unhealthy"
  | "global_kill_switch"
  | "kill_switch_tripped"
  | "risk_check_rejected"
  | "reconciliation_mismatch"
  | "daily_loss_warning"
  | "daily_loss_breached"
  | "unhedged_notional_warning"
  | "concurrent_trades_at_capacity"
  | "open_orders_at_capacity"
  | "opportunity_rejection_spike"
  | "persistence_failing"
  | "relationships_stale";

export interface Alert {
  key: string; // stable id for this condition instance
  condition: AlertCondition;
  severity: AlertSeverity;
  title: string;
  message: string;
  at: string;
}

// The bridge pushes a SystemStatus heartbeat every ~2s.
export const STREAM_STALE_MS = 10_000;
const RECENT_WINDOW_MS = 10 * 60_000;
const LAG_ALERT_WINDOW_MS = 60_000;
const RELATIONSHIPS_STALE_MS = 24 * 3600_000;
const OPPORTUNITY_SPIKE_WINDOW = 20;
const OPPORTUNITY_SPIKE_REJECT_COUNT = 10;
const WARNING_RATIO = 0.8;

function ratio(value: string | number, limit: string | number): number {
  const l = Number(limit);
  if (!Number.isFinite(l) || l <= 0) return 0;
  return Math.abs(Number(value)) / l;
}

function isRecent(iso: string, nowMs: number, windowMs: number): boolean {
  const t = new Date(iso).getTime();
  return Number.isFinite(t) && nowMs - t <= windowMs;
}

export function computeAlerts(state: DashboardState, conn: StreamConnection, nowMs: number): Alert[] {
  const alerts: Alert[] = [];
  const now = new Date(nowMs).toISOString();
  const system = state.system;

  // ---- data-source health: can anything else on the page be trusted? ----
  if (conn.status !== "open") {
    alerts.push({
      key: "event_stream_down",
      condition: "event_stream_down",
      severity: "critical",
      title: "Live Stream Disconnected",
      message: state.stream.lastError
        ? `No live updates - ${state.stream.lastError}. Figures shown are the last known values.`
        : "No live updates - reconnecting. Figures shown are the last known values.",
      at: now,
    });
  } else if (conn.lastFrameAt !== null && nowMs - conn.lastFrameAt > STREAM_STALE_MS) {
    alerts.push({
      key: "event_stream_stale",
      condition: "event_stream_stale",
      severity: "warning",
      title: "Live Stream Silent",
      message: `No heartbeat for ${fmtAge(nowMs - conn.lastFrameAt)} (expected every 2s) - data may be stale`,
      at: now,
    });
  }
  if (state.stream.lastLagAt && isRecent(state.stream.lastLagAt, nowMs, LAG_ALERT_WINDOW_MS)) {
    alerts.push({
      key: "event_stream_lagged",
      condition: "event_stream_lagged",
      severity: "warning",
      title: "Live Stream Dropped Events",
      message: `This browser fell behind and missed ${state.stream.lagEvents} event(s) in total; state was re-synced from the bridge`,
      at: state.stream.lastLagAt,
    });
  }

  const orch = system?.orchestrator;
  if (orch?.configured && !orch.running) {
    alerts.push({
      key: "orchestrator_stopped",
      condition: "orchestrator_stopped",
      severity: "critical",
      title: "Trading Loop Stopped",
      message: orch.last_error ?? "The embedded orchestrator is not running",
      at: now,
    });
  }
  const feed = system?.feed;
  if (orch?.configured && orch.running && feed && !feed.healthy) {
    alerts.push({
      key: "market_feed_unhealthy",
      condition: "market_feed_unhealthy",
      severity: "critical",
      title: feed.connected ? "Market Data Silent" : "Market Data Disconnected",
      message: feed.connected
        ? `No frame from Polymarket for ${fmtAge(feed.last_message_age_ms)} - opportunities are being refused`
        : `Polymarket feed disconnected${feed.last_error ? ` (${feed.last_error})` : ""} - opportunities are being refused`,
      at: now,
    });
  }
  const generated = orch?.info?.relationships_generated_at;
  if (generated && !isRecent(generated, nowMs, RELATIONSHIPS_STALE_MS)) {
    alerts.push({
      key: "relationships_stale",
      condition: "relationships_stale",
      severity: "warning",
      title: "Relationships File Is Old",
      message: `Generated ${fmtAge(nowMs - new Date(generated).getTime())} ago - markets may have closed or changed; re-run discovery`,
      at: generated,
    });
  }
  const persistence = system?.persistence;
  if (persistence?.enabled && persistence.write_failures > 0 && persistence.last_error) {
    alerts.push({
      key: "persistence_failing",
      condition: "persistence_failing",
      severity: "warning",
      title: "Database Writes Failing",
      message: `${persistence.write_failures} failed write(s); last: ${persistence.last_error}`,
      at: now,
    });
  }

  // ---- kill switches ----
  if (system?.global_kill_switch) {
    const k = system.global_kill_switch;
    alerts.push({
      key: "global_kill_switch",
      condition: "global_kill_switch",
      severity: "critical",
      title: "Global Kill Switch Tripped",
      message: `${k.reason} (by ${k.actor}) - Start is refused until reset`,
      at: k.tripped_at,
    });
  }

  for (const acct of Object.values(state.accounts)) {
    const label = acct.account.label;

    if (acct.kill_switch_global_tripped && !system?.global_kill_switch) {
      alerts.push({
        key: `kill_switch:${acct.account.id}`,
        condition: "kill_switch_tripped",
        severity: "critical",
        title: "Kill Switch Tripped",
        message: `${label}: ${acct.kill_switch?.trigger ?? "tripped"} - no new entries until reset`,
        at: acct.kill_switch?.tripped_at ?? now,
      });
    }

    const lossRatio = Number(acct.daily_net_pnl) < 0 ? ratio(acct.daily_net_pnl, acct.risk_limits.daily_loss_limit) : 0;
    if (lossRatio >= 1) {
      alerts.push({
        key: `daily_loss_breached:${acct.account.id}`,
        condition: "daily_loss_breached",
        severity: "critical",
        title: "Daily Loss Limit Breached",
        message: `${label} daily P&L ${acct.daily_net_pnl} has reached its ${acct.risk_limits.daily_loss_limit} limit - trading halted for the day`,
        at: now,
      });
    } else if (lossRatio >= WARNING_RATIO) {
      alerts.push({
        key: `daily_loss_warning:${acct.account.id}`,
        condition: "daily_loss_warning",
        severity: "warning",
        title: "Daily Loss Limit Warning",
        message: `${label} daily P&L ${acct.daily_net_pnl} is at ${(lossRatio * 100).toFixed(0)}% of its ${acct.risk_limits.daily_loss_limit} limit`,
        at: now,
      });
    }

    const unhedgedRatio = ratio(acct.total_unhedged_notional, acct.risk_limits.max_unhedged_notional);
    if (unhedgedRatio >= WARNING_RATIO) {
      alerts.push({
        key: `unhedged_notional:${acct.account.id}`,
        condition: "unhedged_notional_warning",
        severity: "warning",
        title: "Unhedged Notional Warning",
        message: `${label} unhedged notional ${acct.total_unhedged_notional} is at ${(unhedgedRatio * 100).toFixed(0)}% of its ${acct.risk_limits.max_unhedged_notional} limit`,
        at: now,
      });
    }

    if (acct.concurrent_trades >= acct.risk_limits.max_concurrent_arb_trades) {
      alerts.push({
        key: `concurrent_trades:${acct.account.id}`,
        condition: "concurrent_trades_at_capacity",
        severity: "warning",
        title: "Concurrent Trades At Capacity",
        message: `${label} has ${acct.concurrent_trades}/${acct.risk_limits.max_concurrent_arb_trades} concurrent arb trades open`,
        at: now,
      });
    }

    if (acct.open_orders >= acct.risk_limits.max_open_orders) {
      alerts.push({
        key: `open_orders:${acct.account.id}`,
        condition: "open_orders_at_capacity",
        severity: "warning",
        title: "Open Orders At Capacity",
        message: `${label} has ${acct.open_orders}/${acct.risk_limits.max_open_orders} open orders`,
        at: now,
      });
    }
  }

  // ---- recent trading events ----
  const latestFailedCheck = state.riskChecks.find((rc) => !rc.passed);
  if (latestFailedCheck && isRecent(latestFailedCheck.at, nowMs, RECENT_WINDOW_MS)) {
    alerts.push({
      key: `risk_check_rejected:${latestFailedCheck.at}:${latestFailedCheck.relationship_id}`,
      condition: "risk_check_rejected",
      severity: "warning",
      title: "Risk Check Rejected",
      message: `${latestFailedCheck.relationship_id}: ${latestFailedCheck.reason ?? "pre-trade check failed"}`,
      at: latestFailedCheck.at,
    });
  }

  const latestMismatch = state.reconciliations.find((r) => !r.clean);
  if (latestMismatch) {
    alerts.push({
      key: `reconciliation_mismatch:${latestMismatch.at}:${latestMismatch.account_id}`,
      condition: "reconciliation_mismatch",
      severity: "critical",
      title: "Reconciliation Mismatch",
      message: `${latestMismatch.corrections} correction(s) applied for account ${latestMismatch.account_id.slice(0, 8)}`,
      at: latestMismatch.at,
    });
  }

  const recent = state.opportunities.slice(0, OPPORTUNITY_SPIKE_WINDOW);
  const rejections = recent.filter((o) => o.type === "OpportunityRejected");
  if (
    recent.length >= OPPORTUNITY_SPIKE_WINDOW &&
    rejections.length >= OPPORTUNITY_SPIKE_REJECT_COUNT &&
    isRecent(recent[0].at, nowMs, RECENT_WINDOW_MS)
  ) {
    const byStage = new Map<string, number>();
    for (const r of rejections) {
      const stage = (r.type === "OpportunityRejected" && r.stage) || "other";
      byStage.set(stage, (byStage.get(stage) ?? 0) + 1);
    }
    const breakdown = [...byStage.entries()].map(([s, n]) => `${n} ${s}`).join(", ");
    alerts.push({
      key: "opportunity_rejection_spike",
      condition: "opportunity_rejection_spike",
      severity: "warning",
      title: "Opportunity Rejection Spike",
      message: `${rejections.length}/${recent.length} of the most recent opportunities were rejected (${breakdown})`,
      at: recent[0].at,
    });
  }

  return alerts;
}
