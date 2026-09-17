import { useState } from "react";
import { useCommand } from "../state/useCommand";
import type { FillEvent, StateTransitionEvent } from "../types";
import { fmtTime, shortId } from "../format";
import { Panel } from "./Panel";

export function LiveExecutionPanel({
  executions,
}: {
  executions: Array<StateTransitionEvent | FillEvent>;
}) {
  const [tradeId, setTradeId] = useState("");
  const cancel = useCommand();
  const hedge = useCommand();
  const unwind = useCommand();

  return (
    <Panel title="Live Execution" area="exec" action={<span className="dim">{executions.length} recent</span>}>
      <form
        className="inline"
        onSubmit={(e) => e.preventDefault()}
      >
        <input
          placeholder="trade id"
          value={tradeId}
          onChange={(e) => setTradeId(e.target.value)}
          style={{ width: 160 }}
        />
        <button
          disabled={cancel.pending}
          onClick={() => cancel.run({ type: "Cancel", trade_id: tradeId || null })}
        >
          Cancel
        </button>
        <button
          disabled={hedge.pending || !tradeId}
          onClick={() => hedge.run({ type: "EmergencyHedge", trade_id: tradeId })}
        >
          Emergency Hedge
        </button>
        <button
          className="danger"
          disabled={unwind.pending || !tradeId}
          onClick={() => unwind.run({ type: "EmergencyUnwind", trade_id: tradeId })}
        >
          Emergency Unwind
        </button>
        {(cancel.lastReason || hedge.lastReason || unwind.lastReason) && (
          <span className="badge badge-red">{cancel.lastReason ?? hedge.lastReason ?? unwind.lastReason}</span>
        )}
      </form>

      {executions.length === 0 ? (
        <div className="empty">No state transitions or fills yet</div>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Time</th>
              <th>Trade</th>
              <th>Detail</th>
            </tr>
          </thead>
          <tbody>
            {executions.map((ev, i) => (
              <tr key={i}>
                <td>{fmtTime(ev.at)}</td>
                <td className="mono">{shortId(ev.trade_id)}</td>
                {ev.type === "StateTransition" ? (
                  <td>
                    <span className="badge badge-gray">{ev.from}</span>
                    {" → "}
                    <span className="badge badge-green">{ev.to}</span>
                    <span className="dim"> via {ev.event}</span>
                  </td>
                ) : (
                  <td>
                    <span className={`badge ${ev.side === "BUY" ? "badge-green" : "badge-red"}`}>
                      {ev.side}
                    </span>{" "}
                    {ev.size} @ {ev.price}{" "}
                    <span className="dim">leg{ev.leg} {shortId(ev.token_id, 10)}</span>
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Panel>
  );
}
