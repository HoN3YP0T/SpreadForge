import { useState } from "react";
import type { Alert } from "../state/alerts";
import { fmtTime } from "../format";

export function AlertsBar({ alerts }: { alerts: Alert[] }) {
  const [expanded, setExpanded] = useState(false);
  const critical = alerts.filter((a) => a.severity === "critical");
  const warning = alerts.filter((a) => a.severity === "warning").length;

  if (alerts.length === 0) {
    return (
      <div className="alerts-bar alerts-bar-clear">
        <span className="dim">No active alerts</span>
      </div>
    );
  }

  const sorted = [...critical, ...alerts.filter((a) => a.severity === "warning")];
  return (
    <div className="alerts-bar">
      <button className="alerts-toggle" onClick={() => setExpanded((e) => !e)}>
        {critical.length > 0 && <span className="badge badge-red">{critical.length} critical</span>}
        {warning > 0 && <span className="badge badge-amber">{warning} warning</span>}
        {!expanded && critical[0] && (
          <span className="alert-message">
            {critical[0].title}: {critical[0].message}
          </span>
        )}
        <span className="dim">{expanded ? "hide" : "show all"}</span>
      </button>
      {expanded && (
        <div className="alerts-list">
          {sorted.map((a) => (
            <div key={a.key} className={`alert-row alert-${a.severity}`}>
              <span className={`badge ${a.severity === "critical" ? "badge-red" : "badge-amber"}`}>{a.title}</span>
              <span className="alert-message">{a.message}</span>
              <span className="dim mono">{fmtTime(a.at)}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
