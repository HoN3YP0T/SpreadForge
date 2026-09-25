import { useEffect, useState } from "react";
import { getRecentTrades } from "../api/client";
import type { AccountSnapshot, FillEvent, RecentTrade, StateTransitionEvent } from "../types";
import { tokenLabel, type TokenLabels } from "../state/labels";
import { fmtDec, fmtSigned, fmtTime, shortId } from "../format";
import { Panel } from "./Panel";

const OUTCOME_BADGE: Record<string, string> = {
  Complete: "badge-green",
  COMPLETE: "badge-green",
  Unwound: "badge-amber",
  UNWOUND: "badge-amber",
  UnwindFailed: "badge-red",
  UNWIND_FAILED: "badge-red",
};

export function LiveExecutionPanel({
  executions,
  accounts,
  labels,
  historyKey,
}: {
  executions: Array<StateTransitionEvent | FillEvent>;
  accounts: Record<string, AccountSnapshot>;
  labels: TokenLabels;
  historyKey: number;
}) {
  const [tab, setTab] = useState<"live" | "history">("live");

  return (
    <Panel
      title="Execution"
      area="exec"
      action={
        <span className="row">
          <button className={tab === "live" ? "primary" : undefined} onClick={() => setTab("live")}>
            Live ({executions.length})
          </button>
          <button className={tab === "history" ? "primary" : undefined} onClick={() => setTab("history")}>
            History
          </button>
        </span>
      }
    >
      <div className="note">
        Every PAPER trade resolves (filled, unwound, or refused) synchronously, so there is never a resting order to
        cancel, hedge, or unwind by hand - use Pause or the kill switch to stop new trades. All fills here are simulated
        against the live book.
      </div>
      {tab === "live" ? <LiveFeed executions={executions} accounts={accounts} labels={labels} /> : <History refreshKey={historyKey} />}
    </Panel>
  );
}

function LiveFeed({
  executions,
  accounts,
  labels,
}: {
  executions: Array<StateTransitionEvent | FillEvent>;
  accounts: Record<string, AccountSnapshot>;
  labels: TokenLabels;
}) {
  if (executions.length === 0) return <div className="empty">No trades or fills since this page loaded</div>;
  return (
    <table>
      <thead>
        <tr>
          <th>Time</th>
          <th>Trade</th>
          <th>Account</th>
          <th>Detail</th>
        </tr>
      </thead>
      <tbody>
        {executions.map((ev, i) => (
          <tr key={`${ev.trade_id}:${ev.type}:${ev.at}:${i}`}>
            <td>{fmtTime(ev.at)}</td>
            <td className="mono" title={ev.trade_id}>
              {shortId(ev.trade_id)}
            </td>
            <td>{accounts[ev.account_id]?.account.label ?? shortId(ev.account_id)}</td>
            {ev.type === "StateTransition" ? (
              <td title={ev.event}>
                <span className={`badge ${OUTCOME_BADGE[ev.to] ?? "badge-gray"}`}>{ev.to}</span>{" "}
                {ev.realized_pnl !== null && ev.realized_pnl !== undefined && (
                  <span className={Number(ev.realized_pnl) < 0 ? "neg" : "pos"}>P&amp;L {fmtSigned(ev.realized_pnl, 4)}</span>
                )}{" "}
                <span className="dim">{ev.event}</span>
              </td>
            ) : (
              <td>
                <span className={`badge ${ev.side === "BUY" ? "badge-green" : "badge-red"}`}>{ev.side}</span>{" "}
                {fmtDec(ev.size)} @ {fmtDec(ev.price)}
                {ev.fee && <span className="dim"> fee {fmtDec(ev.fee)}</span>}{" "}
                <span className="dim">
                  leg{ev.leg} {tokenLabel(labels, ev.token_id)}
                </span>
                {ev.simulated && <span className="badge badge-gray tiny">SIM</span>}
              </td>
            )}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function History({ refreshKey }: { refreshKey: number }) {
  const [trades, setTrades] = useState<RecentTrade[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    getRecentTrades(100)
      .then((t) => {
        if (!cancelled) {
          setTrades(t);
          setError(null);
        }
      })
      .catch((err) => !cancelled && setError((err as Error).message));
    return () => {
      cancelled = true;
    };
  }, [refreshKey]);

  if (error) return <div className="error-banner">trade history unavailable: {error}</div>;
  if (trades === null) return <div className="empty">Loading…</div>;
  if (trades.length === 0) return <div className="empty">No persisted trades (history needs the bridge's database)</div>;
  return (
    <table>
      <thead>
        <tr>
          <th>Opened</th>
          <th>Account</th>
          <th>Outcome</th>
          <th>Notional</th>
          <th>Fees</th>
          <th>P&amp;L</th>
        </tr>
      </thead>
      <tbody>
        {trades.map((t) => (
          <tr key={t.id} title={`${t.id} · ${t.relationship_id} · ${t.mode}`}>
            <td>{fmtTime(t.opened_at)}</td>
            <td>{t.account_label ?? shortId(t.account_id)}</td>
            <td>
              <span className={`badge ${OUTCOME_BADGE[t.final_state] ?? "badge-gray"}`}>{t.final_state}</span>
            </td>
            <td>{fmtDec(t.notional)}</td>
            <td>{fmtDec(t.fees)}</td>
            <td className={t.realized_pnl === null ? "dim" : Number(t.realized_pnl) < 0 ? "neg" : "pos"}>
              {t.realized_pnl === null ? "—" : fmtSigned(t.realized_pnl, 4)}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
