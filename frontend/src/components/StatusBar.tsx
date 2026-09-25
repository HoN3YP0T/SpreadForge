import { useState } from "react";
import { useCommand } from "../state/useCommand";
import type { StreamConnection } from "../state/useEventStream";
import { STREAM_STALE_MS } from "../state/alerts";
import type { SystemStatus, TradingStatus } from "../types";
import { fmtAge, fmtTime } from "../format";

function streamIndicator(conn: StreamConnection, nowMs: number): { color: string; text: string; title: string } {
  if (conn.status === "open") {
    const age = conn.lastFrameAt === null ? null : nowMs - conn.lastFrameAt;
    if (age !== null && age > STREAM_STALE_MS) {
      return { color: "var(--amber)", text: `stale ${fmtAge(age)}`, title: "Connected, but no heartbeat recently" };
    }
    return { color: "var(--green)", text: "live", title: `Last frame ${fmtAge(age)} ago` };
  }
  if (conn.status === "connecting") {
    return { color: "var(--amber)", text: "connecting…", title: "Connecting to the live event stream" };
  }
  return { color: "var(--red)", text: "disconnected", title: "Live event stream down - showing last known values" };
}

export function StatusBar({
  connection,
  system,
  nowMs,
  onRefresh,
}: {
  connection: StreamConnection;
  system: SystemStatus | null;
  nowMs: number;
  onRefresh: () => void;
}) {
  const [reason, setReason] = useState("");
  const trading = useCommand(onRefresh);
  const killSwitch = useCommand(onRefresh);
  const stream = streamIndicator(connection, nowMs);

  // Never default to a plausible-looking value: with no status from the
  // bridge, the trading status is unknown.
  const status: TradingStatus | null = system?.trading_status ?? null;
  const statusBadge =
    status === "RUNNING" ? "badge-green" : status === "PAUSED" ? "badge-gray" : status ? "badge-amber" : "badge-red";
  const globalKill = system?.global_kill_switch ?? null;
  const lastError = trading.lastReason ?? killSwitch.lastReason;

  return (
    <div className="status-bar">
      <div className="row" style={{ gap: 14, flexWrap: "wrap" }}>
        <strong style={{ letterSpacing: "0.05em" }}>SPREADFORGE</strong>
        <span className="row" title={stream.title}>
          <span className="dot" style={{ background: stream.color }} />
          <span className="dim">{stream.text}</span>
        </span>
        <span className={`badge ${statusBadge}`} title="Trading status reported by the bridge">
          {status ?? "STATUS UNKNOWN"}
        </span>
        {system && (
          <span className={`badge ${system.live_mode_unlocked ? "badge-amber" : "badge-gray"}`}>
            {system.live_mode_unlocked ? "LIVE UNLOCKED" : "PAPER ONLY"}
          </span>
        )}
        {globalKill && (
          <span className="badge badge-red" title={`${globalKill.reason} - by ${globalKill.actor}`}>
            GLOBAL KILL SWITCH · {fmtTime(globalKill.tripped_at)}
          </span>
        )}
      </div>

      <div className="row" style={{ gap: 6, flexWrap: "wrap" }}>
        <button
          onClick={() => trading.run({ type: "Start" })}
          disabled={trading.pending || !!globalKill}
          title={globalKill ? "Reset the global kill switch first" : "Allow the loop to act on opportunities"}
        >
          Start
        </button>
        <button onClick={() => trading.run({ type: "Pause" })} disabled={trading.pending}>
          Pause
        </button>
        <button onClick={() => trading.run({ type: "StopNew" })} disabled={trading.pending}>
          Stop New
        </button>
        <input
          placeholder="kill-switch reason (required)"
          value={reason}
          maxLength={500}
          onChange={(e) => setReason(e.target.value)}
          style={{ width: 190 }}
        />
        <button
          className="danger"
          disabled={killSwitch.pending || !reason.trim()}
          onClick={() => killSwitch.run({ type: "GlobalKillSwitch", reason: reason.trim() })}
        >
          Trip All
        </button>
        <button
          disabled={killSwitch.pending || !reason.trim()}
          onClick={() => {
            if (window.confirm("Reset the kill switch on EVERY account? Trading stays paused until you press Start.")) {
              void killSwitch.run({ type: "GlobalKillSwitchReset", reason: reason.trim() });
            }
          }}
        >
          Reset All
        </button>
        <span className="dim mono" title="Commands applied by the bridge">
          v{system?.command_version ?? "—"}
        </span>
        <span className="dim mono">{fmtTime(nowMs)}</span>
      </div>
      {lastError && (
        <span className="badge badge-red status-error" title={lastError}>
          {lastError}
        </span>
      )}
    </div>
  );
}
