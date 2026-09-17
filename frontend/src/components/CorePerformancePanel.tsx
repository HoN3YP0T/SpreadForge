import { useEffect, useState } from "react";
import { getAnalyticsSummary, getDailyPnl } from "../api/client";
import { useCommand } from "../state/useCommand";
import type { AnalyticsSummary, DailyPnl, StrategyThresholds } from "../types";
import { fmtNum, fmtPct } from "../format";
import { Panel } from "./Panel";

// Historical analytics are cold-path figures computed by
// python/spreadforge/analytics/metrics.py against Postgres - fetched once
// on mount and re-fetched only when a trade-relevant event suggests they
// may have changed (see refreshKey in App.tsx), never on a timer.
export function CorePerformancePanel({
  thresholds,
  refreshKey,
}: {
  thresholds: StrategyThresholds | undefined;
  refreshKey: number;
}) {
  const [summary, setSummary] = useState<AnalyticsSummary | null>(null);
  const [daily, setDaily] = useState<DailyPnl[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [form, setForm] = useState<StrategyThresholds | null>(null);
  const thresholdsCmd = useCommand();

  useEffect(() => {
    Promise.all([getAnalyticsSummary(), getDailyPnl(30)])
      .then(([s, d]) => {
        setSummary(s);
        setDaily(d);
        setError(null);
      })
      .catch((err) => setError((err as Error).message));
  }, [refreshKey]);

  useEffect(() => {
    if (thresholds && !form) setForm(thresholds);
  }, [thresholds, form]);

  const maxAbsPnl = Math.max(1, ...daily.map((d) => Math.abs(Number(d.realized_pnl))));

  return (
    <Panel title="Core Performance" area="perf">
      {error && <div className="error-banner">{error}</div>}

      <div className="metric-tiles">
        <div className="tile">
          <div className="tile-label">Net Edge (mean)</div>
          <div className="tile-value">{fmtNum(summary?.net_edge.mean)}</div>
        </div>
        <div className="tile">
          <div className="tile-label">Paired Exec Rate</div>
          <div className="tile-value">{fmtPct(summary?.paired_execution_rate)}</div>
        </div>
        <div className="tile">
          <div className="tile-label">Partial Fill Rate</div>
          <div className="tile-value">{fmtPct(summary?.partial_fill_rate)}</div>
        </div>
        <div className="tile">
          <div className="tile-label">Avg Captured Edge</div>
          <div className="tile-value">{fmtNum(summary?.avg_captured_edge)}</div>
        </div>
        <div className="tile">
          <div className="tile-label">Leg Loss Rate</div>
          <div className="tile-value">{fmtPct(summary?.leg_loss_rate)}</div>
        </div>
        <div className="tile">
          <div className="tile-label">Opportunities</div>
          <div className="tile-value">{summary?.net_edge.count ?? 0}</div>
        </div>
      </div>

      <div className="panel-title" style={{ marginBottom: 6 }}>
        Daily P&amp;L (30d)
      </div>
      {daily.length === 0 ? (
        <div className="empty">No trades recorded yet</div>
      ) : (
        <div className="spark">
          {daily.map((d) => {
            const v = Number(d.realized_pnl);
            const height = Math.max(2, (Math.abs(v) / maxAbsPnl) * 36);
            return (
              <div
                key={d.trade_date}
                className="spark-bar"
                title={`${d.trade_date}: ${d.realized_pnl}`}
                style={{
                  height,
                  background: v >= 0 ? "var(--green)" : "var(--red)",
                  alignSelf: v >= 0 ? "flex-end" : "flex-start",
                }}
              />
            );
          })}
        </div>
      )}

      <div className="panel-title" style={{ marginTop: 12, marginBottom: 6 }}>
        Strategy Thresholds
      </div>
      {form && (
        <form
          className="stack"
          onSubmit={(e) => {
            e.preventDefault();
            if (form) thresholdsCmd.run({ type: "StrategySetThresholds", ...form });
          }}
        >
          <div className="field-grid">
            <ThresholdField
              label="min_net_edge"
              value={form.min_net_edge}
              onChange={(v) => setForm({ ...form, min_net_edge: v })}
            />
            <ThresholdField
              label="min_ev"
              value={form.min_ev}
              onChange={(v) => setForm({ ...form, min_ev: v })}
            />
            <ThresholdField
              label="min_fill_probability"
              value={form.min_fill_probability}
              onChange={(v) => setForm({ ...form, min_fill_probability: v })}
            />
            <ThresholdField
              label="max_slippage_bps"
              value={String(form.max_slippage_bps)}
              onChange={(v) => setForm({ ...form, max_slippage_bps: Number(v) })}
            />
            <ThresholdField
              label="max_book_age_ms"
              value={String(form.max_book_age_ms)}
              onChange={(v) => setForm({ ...form, max_book_age_ms: Number(v) })}
            />
            <ThresholdField
              label="max_unhedged_time_s"
              value={String(form.max_unhedged_time_s)}
              onChange={(v) => setForm({ ...form, max_unhedged_time_s: Number(v) })}
            />
            <ThresholdField
              label="max_order_size"
              value={form.max_order_size}
              onChange={(v) => setForm({ ...form, max_order_size: v })}
            />
            <ThresholdField
              label="max_participation_pct"
              value={form.max_participation_pct}
              onChange={(v) => setForm({ ...form, max_participation_pct: v })}
            />
          </div>
          <div className="row">
            <button type="submit" className="primary" disabled={thresholdsCmd.pending}>
              Apply Thresholds
            </button>
            {thresholdsCmd.lastReason && <span className="badge badge-red">{thresholdsCmd.lastReason}</span>}
          </div>
        </form>
      )}
    </Panel>
  );
}

function ThresholdField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
}) {
  return (
    <>
      <span className="k">{label}</span>
      <input value={value} onChange={(e) => onChange(e.target.value)} />
    </>
  );
}
