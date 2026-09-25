import { useMemo, useState } from "react";
import type { BookRow } from "../state/reducer";
import { tokenLabel, type TokenLabels } from "../state/labels";
import { fmtAge, fmtCompact, fmtDec } from "../format";
import { Panel } from "./Panel";

const MAX_ROWS = 300;

export function OrderBookPanel({
  books,
  labels,
  feedHealthy,
  nowMs,
}: {
  books: Record<string, BookRow>;
  labels: TokenLabels;
  // null: no feed at all (no orchestrator)
  feedHealthy: boolean | null;
  nowMs: number;
}) {
  const [query, setQuery] = useState("");
  const rows = useMemo(() => {
    const q = query.trim().toLowerCase();
    return Object.values(books)
      .map((row) => ({ row, label: tokenLabel(labels, row.token_id, 24), full: tokenLabel(labels, row.token_id, 500) }))
      .filter(({ row, full }) => !q || full.toLowerCase().includes(q) || row.token_id.includes(q))
      .sort((a, b) => a.full.localeCompare(b.full));
  }, [books, labels, query]);
  const total = Object.keys(books).length;

  return (
    <Panel
      title="Order Book (top of book)"
      area="book"
      action={
        <span className="row">
          <input placeholder="filter market…" value={query} onChange={(e) => setQuery(e.target.value)} style={{ width: 130 }} />
          <span className="dim">
            {rows.length > MAX_ROWS ? `${MAX_ROWS} of ${rows.length}` : rows.length}
            {rows.length !== total && ` / ${total}`}
          </span>
        </span>
      }
    >
      {feedHealthy === false && (
        <div className="error-banner">Market data feed is not healthy - prices below are the last known values.</div>
      )}
      {total === 0 ? (
        <div className="empty">
          {feedHealthy === null ? "No market data: the bridge has no trading loop running." : "Waiting for book data…"}
        </div>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Market · Outcome</th>
              <th>Bid · size</th>
              <th>Ask · size</th>
              <th>Spread</th>
              <th title="Time since this book last changed. Quiet books under a live feed are still current.">
                Changed
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.slice(0, MAX_ROWS).map(({ row, label, full }) => {
              const bid = row.best_bid !== null ? Number(row.best_bid) : null;
              const ask = row.best_ask !== null ? Number(row.best_ask) : null;
              const crossed = bid !== null && ask !== null && bid >= ask;
              const spread = bid !== null && ask !== null ? (ask - bid).toFixed(4) : "—";
              // The UI clock ticks once a second, so a just-updated book can
              // read as a few hundred ms "in the future" - clamp to zero.
              const age = Math.max(0, nowMs - new Date(row.at).getTime());
              return (
                <tr key={row.token_id} className={crossed ? "row-bad" : undefined}>
                  <td title={`${full}\n${row.token_id}`}>{label}</td>
                  <td className="pos" title={row.best_bid_size ? `${fmtDec(row.best_bid_size)} shares` : undefined}>
                    {fmtDec(row.best_bid)}
                    {row.best_bid_size && <span className="dim"> {fmtCompact(row.best_bid_size)}</span>}
                  </td>
                  <td className="neg" title={row.best_ask_size ? `${fmtDec(row.best_ask_size)} shares` : undefined}>
                    {fmtDec(row.best_ask)}
                    {row.best_ask_size && <span className="dim"> {fmtCompact(row.best_ask_size)}</span>}
                  </td>
                  <td className={crossed ? "neg" : "dim"}>{crossed ? "CROSSED" : spread}</td>
                  <td className="dim">{fmtAge(age)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </Panel>
  );
}
