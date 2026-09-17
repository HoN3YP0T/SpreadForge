import type { OpportunityFoundEvent, OpportunityRejectedEvent } from "../types";
import { fmtTime, shortId } from "../format";
import { Panel } from "./Panel";

export function OpportunityScannerPanel({
  opportunities,
}: {
  opportunities: Array<OpportunityFoundEvent | OpportunityRejectedEvent>;
}) {
  return (
    <Panel title="Opportunity Scanner" area="opp" action={<span className="dim">{opportunities.length} recent</span>}>
      {opportunities.length === 0 ? (
        <div className="empty">Waiting for opportunities…</div>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Time</th>
              <th>Relationship</th>
              <th>Net Edge</th>
              <th>Probe Size</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {opportunities.map((op, i) => (
              <tr key={i}>
                <td>{fmtTime(op.at)}</td>
                <td>{shortId(op.relationship_id, 20)}</td>
                {op.type === "OpportunityFound" ? (
                  <>
                    <td className="pos">{op.net_edge}</td>
                    <td>{op.probe_size}</td>
                    <td>
                      <span className="badge badge-green">FOUND</span>
                    </td>
                  </>
                ) : (
                  <>
                    <td className="dim">-</td>
                    <td className="dim">-</td>
                    <td title={op.reason}>
                      <span className="badge badge-gray">REJECTED</span>
                    </td>
                  </>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Panel>
  );
}
