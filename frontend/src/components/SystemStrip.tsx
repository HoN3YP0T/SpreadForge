import type { ReactNode } from "react";
import type { SystemStatus } from "../types";
import { fmtAge, fmtDateTime, fmtSigned, shortId } from "../format";

type Tone = "green" | "amber" | "red" | "gray";

function Cell({ title, tone, state, children, hint }: {
  title: string;
  tone: Tone;
  state: string;
  children?: ReactNode;
  hint?: string;
}) {
  return (
    <div className="sys-cell" title={hint}>
      <div className="sys-head">
        <span className="dot" style={{ background: `var(--${tone === "gray" ? "text-2" : tone})` }} />
        <span className="tile-label">{title}</span>
        <span className={`sys-state tone-${tone}`}>{state}</span>
      </div>
      {children && <div className="sys-body dim">{children}</div>}
    </div>
  );
}

// Where every number on the dashboard comes from, and whether it's current.
export function SystemStrip({
  system,
  receivedAt,
  nowMs,
}: {
  system: SystemStatus | null;
  receivedAt: number | null;
  nowMs: number;
}) {
  if (!system) {
    return (
      <div className="system-strip">
        <Cell title="Bridge" tone="red" state="NO STATUS">
          No status received from dashboard-bridge yet - nothing on this page is verified.
        </Cell>
      </div>
    );
  }
  const orch = system.orchestrator;
  const feed = system.feed;
  const info = orch.info;
  // Clamped: the 1s UI clock can trail a just-received heartbeat.
  const statusAge = receivedAt === null ? null : Math.max(0, nowMs - receivedAt);

  let feedCell: ReactNode;
  if (!orch.configured || !feed) {
    feedCell = (
      <Cell title="Market data" tone="gray" state="NOT RUNNING">
        Bridge started without --relationships-file: no live prices.
      </Cell>
    );
  } else {
    const tone: Tone = feed.healthy ? "green" : feed.connected ? "amber" : "red";
    feedCell = (
      <Cell
        title="Market data"
        tone={tone}
        state={feed.healthy ? "LIVE" : feed.connected ? "SILENT" : "DISCONNECTED"}
        hint={feed.last_error ?? undefined}
      >
        Polymarket CLOB WS · {feed.subscribed_tokens} tokens · last msg {fmtAge(feed.last_message_age_ms)} ago ·{" "}
        {feed.messages_received.toLocaleString()} msgs · {feed.reconnects} reconnects · {feed.desyncs_detected} desyncs
        caught
        {feed.last_exchange_latency_ms !== null && <> · exch→local {fmtAge(feed.last_exchange_latency_ms)}</>}
        {feed.parse_errors > 0 && <span className="neg"> · {feed.parse_errors} parse errors</span>}
        {feed.resync_failures > 0 && <span className="neg"> · {feed.resync_failures} resync failures</span>}
      </Cell>
    );
  }

  let loopCell: ReactNode;
  if (!orch.configured) {
    loopCell = (
      <Cell title="Trading loop" tone="gray" state="NOT CONFIGURED">
        Control plane only - counters stay at zero because nothing runs.
      </Cell>
    );
  } else {
    const tone: Tone = !orch.running ? "red" : orch.execute_enabled ? "green" : "amber";
    const genAge = info?.relationships_generated_at ? nowMs - new Date(info.relationships_generated_at).getTime() : null;
    loopCell = (
      <Cell
        title="Trading loop (PAPER)"
        tone={tone}
        state={!orch.running ? "STOPPED" : orch.execute_enabled ? "TRADING" : "DETECT ONLY"}
        hint={orch.last_error ?? undefined}
      >
        {info && (
          <>
            {info.executable} relationships ({info.tokens_watched} tokens) · config {shortId(info.config_version, 16)}{" "}
            <span title={fmtDateTime(info.relationships_generated_at)}>({fmtAge(genAge)} old)</span> ·{" "}
          </>
        )}
        since start: {orch.evaluations.toLocaleString()} evals · {orch.opportunities_found} found /{" "}
        {orch.opportunities_rejected} rejected · trades {orch.trades_complete} ok / {orch.trades_unwound} unwound /{" "}
        {orch.trades_unwind_failed} failed ·
        P&amp;L <span className={Number(orch.total_realized_pnl) < 0 ? "neg" : "pos"}>{fmtSigned(orch.total_realized_pnl, 4)}</span>{" "}
        (fees {fmtSigned(orch.total_fees, 4)})
        {!orch.running && orch.last_error && <span className="neg"> · {orch.last_error}</span>}
      </Cell>
    );
  }

  const p = system.persistence;
  const persistCell = !p.enabled ? (
    <Cell title="History" tone="gray" state="NOT SAVED" hint="Start dashboard-bridge with DATABASE_URL to persist">
      No database: trades, audit and analytics are not persisted.
    </Cell>
  ) : (
    <Cell
      title="History"
      tone={p.write_failures > 0 ? "amber" : "green"}
      state={p.write_failures > 0 ? "DEGRADED" : "SAVED"}
      hint={p.last_error ?? undefined}
    >
      Postgres · {p.rows_written.toLocaleString()} rows · {p.write_failures} failures
      {orch.persist_dropped > 0 && <span className="neg"> · {orch.persist_dropped} dropped</span>}
    </Cell>
  );

  return (
    <div className="system-strip">
      {feedCell}
      {loopCell}
      {persistCell}
      <Cell
        title="Status"
        tone={statusAge !== null && statusAge < 10_000 ? "green" : "amber"}
        state={`as of ${fmtAge(statusAge)} ago`}
        hint={`bridge up since ${fmtDateTime(system.bridge_started_at)}`}
      >
        bridge time {fmtDateTime(system.server_time)}
      </Cell>
    </div>
  );
}
