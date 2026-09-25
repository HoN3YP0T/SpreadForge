import { Fragment, useState } from "react";
import type { AccountSnapshot, OpportunityFoundEvent, OpportunityRejectedEvent, RelationshipCatalog } from "../types";
import { relationshipLabel } from "../state/labels";
import { bpsToPct, fmtAge, fmtDec, fmtNum, fmtTime } from "../format";
import { Panel } from "./Panel";

type Row = OpportunityFoundEvent | OpportunityRejectedEvent;

const STAGE_LABEL: Record<string, string> = {
  data: "BAD DATA",
  strategy: "THRESHOLD",
  capacity: "NO CAPACITY",
  risk: "RISK",
  execution: "NOT FILLED",
};

export function OpportunityScannerPanel({
  opportunities,
  catalog,
  accounts,
}: {
  opportunities: Row[];
  catalog: RelationshipCatalog | null;
  accounts: Record<string, AccountSnapshot>;
}) {
  const [expanded, setExpanded] = useState<string | null>(null);
  const [showRejected, setShowRejected] = useState(true);
  const rows = showRejected ? opportunities : opportunities.filter((o) => o.type === "OpportunityFound");

  return (
    <Panel
      title="Opportunity Scanner"
      area="opp"
      action={
        <span className="row">
          <label className="row dim" style={{ fontSize: 11 }}>
            <input type="checkbox" checked={showRejected} onChange={(e) => setShowRejected(e.target.checked)} />
            rejected
          </label>
          <span className="dim">{rows.length} recent</span>
        </span>
      }
    >
      {rows.length === 0 ? (
        <div className="empty">
          No opportunities yet. On efficient markets this is the normal, honest result - check the System strip to
          confirm the loop is running and the feed is live.
        </div>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Time</th>
              <th>Market</th>
              <th>Net Edge</th>
              <th>Size</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((op, i) => {
              const key = op.type === "OpportunityFound" ? op.opportunity_id : `${op.relationship_id}:${op.at}:${i}`;
              const isOpen = expanded === key;
              const label = relationshipLabel(catalog, op.relationship_id);
              return (
                <Fragment key={key}>
                  <tr className="clickable" onClick={() => setExpanded(isOpen ? null : key)}>
                    <td>{fmtTime(op.at)}</td>
                    <td title={op.relationship_id}>{label.length > 34 ? `${label.slice(0, 33)}…` : label}</td>
                    {op.type === "OpportunityFound" ? (
                      <>
                        <td className="pos">{fmtNum(op.net_edge, 4)}</td>
                        <td>{fmtDec(op.probe_size)}</td>
                        <td>
                          {op.account_id ? (
                            <span className="badge badge-green">
                              → {accounts[op.account_id]?.account.label ?? op.account_id.slice(0, 8)}
                            </span>
                          ) : (
                            <span className="badge badge-gray" title="Detected while trading is paused">
                              DETECTED
                            </span>
                          )}
                        </td>
                      </>
                    ) : (
                      <>
                        <td className="dim">{op.net_edge ? fmtNum(op.net_edge, 4) : "—"}</td>
                        <td className="dim">—</td>
                        <td title={op.reason}>
                          <span className={`badge ${op.stage === "data" ? "badge-amber" : "badge-gray"}`}>
                            {STAGE_LABEL[op.stage ?? ""] ?? "REJECTED"}
                          </span>
                        </td>
                      </>
                    )}
                  </tr>
                  {isOpen && (
                    <tr className="detail-row">
                      <td colSpan={5}>
                        {op.type === "OpportunityRejected" ? (
                          <div className="detail">
                            <b>Why:</b> {op.reason}
                          </div>
                        ) : op.detail ? (
                          <OpportunityBreakdown op={op} />
                        ) : (
                          <div className="detail dim">No cost breakdown was published for this opportunity.</div>
                        )}
                      </td>
                    </tr>
                  )}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      )}
    </Panel>
  );
}

function OpportunityBreakdown({ op }: { op: OpportunityFoundEvent }) {
  const d = op.detail!;
  return (
    <div className="detail">
      <div className="mono">
        settlement {fmtDec(d.settlement_value_total)} − cost {fmtDec(d.total_cost)} − fees {fmtDec(d.fees)} − slippage{" "}
        {fmtNum(d.slippage_buffer, 4)} − safety {fmtNum(d.safety_buffer, 4)} ={" "}
        <b className="pos">{fmtNum(op.net_edge, 4)}</b> <span className="dim">(gross {fmtDec(d.gross_edge)})</span>
      </div>
      <table className="inner">
        <thead>
          <tr>
            <th>Leg</th>
            <th>Best ask</th>
            <th>VWAP</th>
            <th>Size</th>
            <th>Cost</th>
            <th>Fee</th>
            <th>Book age</th>
          </tr>
        </thead>
        <tbody>
          {d.legs.map((l) => (
            <tr key={l.token_id}>
              <td title={l.token_id}>
                {l.market_slug ?? l.token_id.slice(0, 10)} · {l.outcome}
              </td>
              <td>{fmtDec(l.best_ask)}</td>
              <td>{fmtDec(l.avg_price)}</td>
              <td>{fmtDec(l.size)}</td>
              <td>{fmtDec(l.cost)}</td>
              <td title={`taker rate ${bpsToPct(l.fee_rate_bps)}`}>{fmtDec(l.fee)}</td>
              <td>{fmtAge(l.book_age_ms)}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <div className="dim">
        {d.relationship_type} · config {d.config_version} · prices are depth-walked (VWAP) from the live book, never
        midpoints
      </div>
    </div>
  );
}
