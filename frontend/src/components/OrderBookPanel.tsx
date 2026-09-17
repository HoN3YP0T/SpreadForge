import type { BookRow } from "../state/reducer";
import { fmtTime, shortId } from "../format";
import { Panel } from "./Panel";

export function OrderBookPanel({ books }: { books: Record<string, BookRow> }) {
  const rows = Object.values(books).sort((a, b) => a.token_id.localeCompare(b.token_id));

  return (
    <Panel title="Order Book" area="book" action={<span className="dim">{rows.length} tokens</span>}>
      {rows.length === 0 ? (
        <div className="empty">Waiting for book updates…</div>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Token</th>
              <th>Best Bid</th>
              <th>Best Ask</th>
              <th>Spread</th>
              <th>Updated</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const bid = row.best_bid !== null ? Number(row.best_bid) : null;
              const ask = row.best_ask !== null ? Number(row.best_ask) : null;
              const spread = bid !== null && ask !== null ? (ask - bid).toFixed(4) : "-";
              return (
                <tr key={row.token_id}>
                  <td title={row.token_id}>{shortId(row.token_id, 14)}</td>
                  <td className="pos">{row.best_bid ?? "-"}</td>
                  <td className="neg">{row.best_ask ?? "-"}</td>
                  <td className="dim">{spread}</td>
                  <td className="dim">{fmtTime(row.at)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </Panel>
  );
}
