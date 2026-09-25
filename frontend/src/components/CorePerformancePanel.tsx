import { useEffect, useMemo, useState } from "react";
import { getAnalyticsSummary, getDailyPnl } from "../api/client";
import { useCommand } from "../state/useCommand";
import type { AnalyticsSummary, DailyPnl, StrategyThresholds } from "../types";
import { NA, fmtNum, fmtPct, fmtSigned } from "../format";
import { Panel } from "./Panel";

const WINDOWS = [1, 7, 30, 90];

type FieldKind = "decimal" | "int";
const THRESHOLD_FIELDS: Array<{ key: keyof StrategyThresholds; kind: FieldKind; help: string }> = [
  { key: "min_net_edge", kind: "decimal", help: "USDC, after fees and buffers" },
  { key: "max_slippage_bps", kind: "int", help: "slippage buffer, bps of notional" },
  { key: "max_book_age_ms", kind: "int", help: "for books not confirmed by the live feed" },
  { key: "max_order_size", kind: "decimal", help: "caps the probe/trade size (shares)" },
  { key: "max_participation_pct", kind: "decimal", help: "% of visible depth walked" },
  { key: "min_ev", kind: "decimal", help: "no EV model exists" },
  { key: "min_fill_probability", kind: "decimal", help: "no fill-probability model exists" },
  { key: "max_unhedged_time_s", kind: "int", help: "trades never stay unhedged across passes" },
];

function validField(kind: FieldKind, value: string): boolean {
  return kind === "int" ? /^\d+$/.test(value.trim()) : /^\d+(\.\d+)?$/.test(value.trim());
}

// Historical analytics are computed by python/spreadforge/analytics/metrics.py
// over the paper-trade history dashboard-bridge persists - fetched on mount
// and re-fetched only when a trade completes (refreshKey), never on a timer.
export function CorePerformancePanel({
  thresholds,
  enforced,
  persistenceEnabled,
  refreshKey,
}: {
  thresholds: StrategyThresholds | undefined;
  enforced: string[];
  persistenceEnabled: boolean | undefined;
  refreshKey: number;
}) {
  const [days, setDays] = useState(30);
  const [summary, setSummary] = useState<AnalyticsSummary | null>(null);
  const [daily, setDaily] = useState<DailyPnl[]>([]);
  const [error, setError] = useState<string | null>(null);
  // Pending edits only; with none, the form shows exactly what the bridge
  // reports as applied (so it always tracks changes made elsewhere).
  const [edits, setEdits] = useState<Record<string, string> | null>(null);
  const thresholdsCmd = useCommand();
  const applied = useMemo(
    () => (thresholds ? Object.fromEntries(Object.entries(thresholds).map(([k, v]) => [k, String(v)])) : null),
    [thresholds],
  );
  const form = edits ?? applied;
  const dirty = edits !== null;

  useEffect(() => {
    let cancelled = false;
    Promise.all([getAnalyticsSummary(days), getDailyPnl(days)])
      .then(([s, d]) => {
        if (cancelled) return;
        setSummary(s);
        setDaily(d);
        setError(null);
      })
      .catch((err) => !cancelled && setError((err as Error).message));
    return () => {
      cancelled = true;
    };
  }, [refreshKey, days]);

  const invalid = useMemo(
    () => (form ? THRESHOLD_FIELDS.filter((f) => !validField(f.kind, form[f.key] ?? "")).map((f) => f.key) : []),
    [form],
  );

  const maxAbsPnl = Math.max(1e-9, ...daily.map((d) => Math.abs(Number(d.realized_pnl))));
  const s = summary;
  const noTrades = s !== null && s.sample.trades_entered === 0;

  const submit = () => {
    if (!form || invalid.length) return;
    const cmd: StrategyThresholds = {
      min_net_edge: form.min_net_edge.trim(),
      min_ev: form.min_ev.trim(),
      min_fill_probability: form.min_fill_probability.trim(),
      max_slippage_bps: Number(form.max_slippage_bps),
      max_book_age_ms: Number(form.max_book_age_ms),
      max_unhedged_time_s: Number(form.max_unhedged_time_s),
      max_order_size: form.max_order_size.trim(),
      max_participation_pct: form.max_participation_pct.trim(),
    };
    void thresholdsCmd.run({ type: "StrategySetThresholds", ...cmd }).then((res) => {
      if (res?.accepted) setEdits(null);
    });
  };

  return (
    <Panel
      title="Core Performance"
      area="perf"
      action={
        <span className="row">
          {WINDOWS.map((w) => (
            <button key={w} className={w === days ? "primary" : undefined} onClick={() => setDays(w)}>
              {w}d
            </button>
          ))}
        </span>
      }
    >
      {persistenceEnabled === false && (
        <div className="note">
          Trade history is not being saved (bridge has no database) - these figures only cover what was persisted
          before.
        </div>
      )}
      {error && <div className="error-banner">analytics unavailable: {error}</div>}

      <div className="metric-tiles">
        <Tile label="Realized P&L" value={s ? fmtSigned(s.total_realized_pnl, 4) : NA} sub={s ? `fees ${fmtNum(s.fees_total, 4)}` : undefined} />
        <Tile
          label="Paired Exec Rate"
          value={fmtPct(s?.paired_execution_rate)}
          sub={s ? `${s.sample.trades_complete}/${s.sample.trades_entered} entered` : undefined}
        />
        <Tile label="Leg Loss Rate" value={fmtPct(s?.leg_loss_rate)} sub={s ? `n=${s.sample.trades_entered}` : undefined} />
        <Tile
          label="Avg Captured Edge"
          value={s?.avg_captured_edge === null || !s ? NA : fmtNum(s.avg_captured_edge, 4)}
          sub={s ? `n=${s.sample.trades_complete} complete` : undefined}
        />
        <Tile
          label="Net Edge (mean, detected)"
          value={s?.net_edge.mean === null || !s ? NA : fmtNum(s.net_edge.mean, 4)}
          sub={s ? `${s.net_edge.count} opportunities` : undefined}
        />
        <Tile label="Partial Fill Rate" value={fmtPct(s?.partial_fill_rate)} sub={s ? `n=${s.sample.orders} orders` : undefined} />
      </div>
      {noTrades && <div className="note">No trades in the last {days}d - rates are shown as "{NA}", not 0%.</div>}

      <div className="panel-title" style={{ marginBottom: 6 }}>
        Daily realized P&amp;L ({days}d, UTC)
      </div>
      {daily.length === 0 ? (
        <div className="empty">No closed trades in this window</div>
      ) : (
        <div className="spark">
          {daily.map((d) => {
            const v = Number(d.realized_pnl);
            const height = Math.max(2, (Math.abs(v) / maxAbsPnl) * 36);
            return (
              <div
                key={d.trade_date}
                className="spark-bar"
                title={`${d.trade_date}: ${d.realized_pnl} over ${d.trade_count} trades (${d.win_count} up / ${d.loss_count} down)`}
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

      <div className="row" style={{ marginTop: 12, marginBottom: 6, justifyContent: "space-between" }}>
        <span className="panel-title">Strategy Thresholds (live)</span>
        {dirty && (
          <button onClick={() => setEdits(null)} title="Discard edits and show the applied values">
            Revert
          </button>
        )}
      </div>
      {form ? (
        <form
          className="stack"
          onSubmit={(e) => {
            e.preventDefault();
            submit();
          }}
        >
          <div className="field-grid threshold-grid">
            {THRESHOLD_FIELDS.map((f) => {
              const isEnforced = enforced.includes(f.key);
              const applied = thresholds ? String(thresholds[f.key]) : undefined;
              const changed = applied !== undefined && applied !== form[f.key];
              return (
                <label key={f.key} className="threshold-field" title={f.help}>
                  <span className={`k ${isEnforced ? "" : "strike"}`}>
                    {f.key}
                    {!isEnforced && <span className="badge badge-gray tiny">not enforced</span>}
                    {changed && <span className="badge badge-amber tiny">edited</span>}
                  </span>
                  <input
                    className={invalid.includes(f.key) ? "invalid" : undefined}
                    value={form[f.key] ?? ""}
                    onChange={(e) => setEdits({ ...form, [f.key]: e.target.value })}
                  />
                </label>
              );
            })}
          </div>
          <div className="row">
            <button type="submit" className="primary" disabled={thresholdsCmd.pending || !dirty || invalid.length > 0}>
              Apply Thresholds
            </button>
            {invalid.length > 0 && <span className="neg">invalid: {invalid.join(", ")}</span>}
            {thresholdsCmd.lastReason && <span className="badge badge-red">{thresholdsCmd.lastReason}</span>}
          </div>
        </form>
      ) : (
        <div className="empty">Thresholds unavailable until the bridge responds</div>
      )}
    </Panel>
  );
}

function Tile({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div className="tile">
      <div className="tile-label">{label}</div>
      <div className="tile-value">{value}</div>
      {sub && <div className="tile-sub">{sub}</div>}
    </div>
  );
}
