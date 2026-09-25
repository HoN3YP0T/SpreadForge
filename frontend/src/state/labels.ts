import type { RelationshipCatalog, TokenId } from "../types";
import { shortId } from "../format";

export interface TokenLabel {
  market: string;
  outcome: string;
}

export type TokenLabels = Record<TokenId, TokenLabel>;

// Human-readable market/outcome for every token the trading loop watches,
// taken from the relationships file the bridge loaded (GET /relationships).
export function buildTokenLabels(catalog: RelationshipCatalog | null): TokenLabels {
  const labels: TokenLabels = {};
  if (!catalog) return labels;
  for (const rel of catalog.relationships) {
    for (const leg of rel.legs) {
      if (!labels[leg.token_id]) {
        labels[leg.token_id] = {
          market: leg.market_slug ?? shortId(leg.market_condition_id, 12),
          outcome: leg.outcome,
        };
      }
    }
  }
  return labels;
}

// `maxMarket` truncates only the market part, so the outcome (the part
// that tells YES from NO) is never cut off.
export function tokenLabel(labels: TokenLabels, token: TokenId, maxMarket = 64): string {
  const l = labels[token];
  if (!l) return shortId(token, 14);
  const market = l.market.length > maxMarket ? `${l.market.slice(0, maxMarket - 1)}…` : l.market;
  return `${market} · ${l.outcome}`;
}

export function relationshipLabel(catalog: RelationshipCatalog | null, relationshipId: string): string {
  const rel = catalog?.relationships.find((r) => r.id === relationshipId);
  if (!rel) return relationshipId;
  const slugs = [...new Set(rel.legs.map((l) => l.market_slug).filter(Boolean))];
  return slugs.length === 1 ? (slugs[0] as string) : slugs.length ? `${slugs.length} markets` : relationshipId;
}
