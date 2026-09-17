import { useEffect, useState } from "react";
import { useCommand } from "../state/useCommand";
import type { StateSnapshot } from "../types";
import { fmtTime } from "../format";

export function StatusBar({
  connected,
  snapshot,
  globalKillSwitchTripped,
  onRefresh,
}: {
  connected: boolean;
  snapshot: StateSnapshot | null;
  globalKillSwitchTripped: boolean;
  onRefresh: () => void;
}) {
  const [now, setNow] = useState(() => new Date());
  const [reason, setReason] = useState("");
  const trading = useCommand(onRefresh);
  const killSwitch = useCommand(onRefresh);

  // A clock tick is UI chrome, not a state poll - it never touches the API.
  useEffect(() => {
    const id = setInterval(() => setNow(new Date()), 1000);
    return () => clearInterval(id);
  }, []);

  const status = snapshot?.trading_status ?? "PAUSED";
  const statusBadge =
    status === "RUNNING" ? "badge-green" : status === "PAUSED" ? "badge-gray" : "badge-amber";

  return (
    <div className="status-bar">
      <div className="row" style={{ gap: 14 }}>
        <strong style={{ letterSpacing: "0.05em" }}>SPREADFORGE</strong>
        <span className="row">
          <span className="dot" style={{ background: connected ? "var(--green)" : "var(--red)" }} />
          <span className="dim">{connected ? "live" : "reconnecting…"}</span>
        </span>
        <span className={`badge ${statusBadge}`}>{status}</span>
        <span className={`badge ${snapshot?.live_mode_unlocked ? "badge-amber" : "badge-gray"}`}>
          {snapshot?.live_mode_unlocked ? "LIVE UNLOCKED" : "PAPER ONLY"}
        </span>
        {globalKillSwitchTripped && <span className="badge badge-red">KILL SWITCH TRIPPED</span>}
      </div>

      <div className="row" style={{ gap: 6 }}>
        <button onClick={() => trading.run({ type: "Start" })} disabled={trading.pending}>
          Start
        </button>
        <button onClick={() => trading.run({ type: "Pause" })} disabled={trading.pending}>
          Pause
        </button>
        <button onClick={() => trading.run({ type: "StopNew" })} disabled={trading.pending}>
          Stop New
        </button>
        <input
          placeholder="kill-switch reason"
          value={reason}
          onChange={(e) => setReason(e.target.value)}
          style={{ width: 160 }}
        />
        <button
          className="danger"
          disabled={killSwitch.pending || !reason}
          onClick={() => killSwitch.run({ type: "GlobalKillSwitch", reason })}
        >
          Trip All
        </button>
        <button
          disabled={killSwitch.pending || !reason}
          onClick={() => killSwitch.run({ type: "GlobalKillSwitchReset", reason })}
        >
          Reset All
        </button>
        <span className="dim mono">v{snapshot?.command_version ?? 0}</span>
        <span className="dim mono">{fmtTime(now.toISOString())}</span>
      </div>
      {(trading.lastReason || killSwitch.lastReason) && (
        <span className="badge badge-red" style={{ position: "absolute", right: 14, top: 44 }}>
          {trading.lastReason ?? killSwitch.lastReason}
        </span>
      )}
    </div>
  );
}
