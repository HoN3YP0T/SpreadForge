// Ten named real-time alert conditions, each a pure function of the
// already-collected DashboardState (bus events + latest snapshot) plus a
// wall-clock reading for the one time-based condition (book staleness).
// Nothing here calls the API or holds its own event log - every condition
// re-evaluates from state that useDashboardState already maintains, so
// alerts can never drift from what the rest of the dashboard is showing.

import type { DashboardState } from "./reducer";

export type AlertSeverity = "critical" | "warning";

export interface Alert {
  key: string; // stable id for this condition instance - used for de-duplication in the UI
  condition:
    | "kill_switch_tripped"
    | "risk_check_rejected"
    | "reconciliation_mismatch"
    | "daily_loss_warning"
    | "daily_loss_breached"
    | "unhedged_notional_warning"
    | "concurrent_trades_at_capacity"
    | "open_orders_at_capacity"
    | "opportunity_rejection_spike"
    | "book_feed_stale";
  severity: AlertSeverity;
  title: string;
  message: string;
  at: string;
}

const OPPORTUNITY_SPIKE_WINDOW = 20;
const OPPORTUNITY_SPIKE_REJECT_COUNT = 10;
const WARNING_RATIO = 0.8;

function ratio(value: string | number, limit: string | number): number {
  const l = Number(limit);
  if (!Number.isFinite(l) || l <= 0) return 0;
  return Math.abs(Number(value)) / l;
}

export function computeAlerts(state: DashboardState, nowMs: number): Alert[] {
  const alerts: Alert[] = [];

  for (const acct of Object.values(state.accounts)) {
    const label = acct.account.label;

    // 1. Kill Switch Tripped
    if (acct.kill_switch_global_tripped) {
      alerts.push({
        key: `kill_switch:${acct.account.id}`,
        condition: "kill_switch_tripped",
        severity: "critical",
        title: "Kill Switch Tripped",
        message: `${label} is kill-switched - no new LEG1 entries until reset`,
        at: state.lastEventAt ?? new Date(nowMs).toISOString(),
      });
    }

    // 4/5. Daily Loss Limit
    const lossRatio = acct.daily_net_pnl.startsWith("-")
      ? ratio(acct.daily_net_pnl, acct.risk_limits.daily_loss_limit)
      : 0;
    if (lossRatio >= 1) {
      alerts.push({
        key: `daily_loss_breached:${acct.account.id}`,
        condition: "daily_loss_breached",
        severity: "critical",
        title: "Daily Loss Limit Breached",
        message: `${label} daily P&L ${acct.daily_net_pnl} has reached its ${acct.risk_limits.daily_loss_limit} limit`,
        at: new Date(nowMs).toISOString(),
      });
    } else if (lossRatio >= WARNING_RATIO) {
      alerts.push({
        key: `daily_loss_warning:${acct.account.id}`,
        condition: "daily_loss_warning",
        severity: "warning",
        title: "Daily Loss Limit Warning",
        message: `${label} daily P&L ${acct.daily_net_pnl} is at ${(lossRatio * 100).toFixed(0)}% of its ${acct.risk_limits.daily_loss_limit} limit`,
        at: new Date(nowMs).toISOString(),
      });
    }

    // 6. Unhedged Notional Warning
    const unhedgedRatio = ratio(acct.total_unhedged_notional, acct.risk_limits.max_unhedged_notional);
    if (unhedgedRatio >= WARNING_RATIO) {
      alerts.push({
        key: `unhedged_notional:${acct.account.id}`,
        condition: "unhedged_notional_warning",
        severity: "warning",
        title: "Unhedged Notional Warning",
        message: `${label} unhedged notional ${acct.total_unhedged_notional} is at ${(unhedgedRatio * 100).toFixed(0)}% of its ${acct.risk_limits.max_unhedged_notional} limit`,
        at: new Date(nowMs).toISOString(),
      });
    }

    // 7. Concurrent Trades At Capacity
    if (acct.concurrent_trades >= acct.risk_limits.max_concurrent_arb_trades) {
      alerts.push({
        key: `concurrent_trades:${acct.account.id}`,
        condition: "concurrent_trades_at_capacity",
        severity: "warning",
        title: "Concurrent Trades At Capacity",
        message: `${label} has ${acct.concurrent_trades}/${acct.risk_limits.max_concurrent_arb_trades} concurrent arb trades open`,
        at: new Date(nowMs).toISOString(),
      });
    }

    // 8. Open Orders At Capacity
    if (acct.open_orders >= acct.risk_limits.max_open_orders) {
      alerts.push({
        key: `open_orders:${acct.account.id}`,
        condition: "open_orders_at_capacity",
        severity: "warning",
        title: "Open Orders At Capacity",
        message: `${label} has ${acct.open_orders}/${acct.risk_limits.max_open_orders} open orders`,
        at: new Date(nowMs).toISOString(),
      });
    }
  }

  // 2. Risk Check Rejected (most recent failure only)
  const latestFailedCheck = state.riskChecks.find((rc) => !rc.passed);
  if (latestFailedCheck) {
    alerts.push({
      key: `risk_check_rejected:${latestFailedCheck.at}:${latestFailedCheck.relationship_id}`,
      condition: "risk_check_rejected",
      severity: "warning",
      title: "Risk Check Rejected",
      message: `${latestFailedCheck.relationship_id}: ${latestFailedCheck.reason ?? "pre-trade check failed"}`,
      at: latestFailedCheck.at,
    });
  }

  // 3. Reconciliation Mismatch (most recent dirty result only)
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

  // 9. Opportunity Rejection Spike
  const recentOpportunities = state.opportunities.slice(0, OPPORTUNITY_SPIKE_WINDOW);
  const recentRejections = recentOpportunities.filter((o) => o.type === "OpportunityRejected").length;
  if (recentOpportunities.length >= OPPORTUNITY_SPIKE_WINDOW && recentRejections >= OPPORTUNITY_SPIKE_REJECT_COUNT) {
    alerts.push({
      key: "opportunity_rejection_spike",
      condition: "opportunity_rejection_spike",
      severity: "warning",
      title: "Opportunity Rejection Spike",
      message: `${recentRejections}/${recentOpportunities.length} of the most recent opportunities were rejected`,
      at: recentOpportunities[0].at,
    });
  }

  // 10. Order Book Feed Stale
  const maxAgeMs = state.snapshot?.strategy_thresholds.max_book_age_ms ?? null;
  if (maxAgeMs !== null) {
    for (const book of Object.values(state.books)) {
      const ageMs = nowMs - new Date(book.at).getTime();
      if (ageMs > maxAgeMs) {
        alerts.push({
          key: `book_stale:${book.token_id}`,
          condition: "book_feed_stale",
          severity: "warning",
          title: "Order Book Feed Stale",
          message: `${book.token_id.slice(0, 12)} last updated ${(ageMs / 1000).toFixed(0)}s ago (max ${(maxAgeMs / 1000).toFixed(0)}s)`,
          at: book.at,
        });
      }
    }
  }

  return alerts;
}
