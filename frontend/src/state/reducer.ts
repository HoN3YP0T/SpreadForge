import type {
  AccountSnapshot,
  BookTop,
  FillEvent,
  KillSwitchResetEvent,
  KillSwitchTriggeredEvent,
  OpportunityFoundEvent,
  OpportunityRejectedEvent,
  ReconciliationResultEvent,
  RelationshipCatalog,
  RiskCheckEvent,
  StateSnapshot,
  StateTransitionEvent,
  StreamFrame,
  SystemStatus,
  TokenId,
} from "../types";

const FEED_CAP = 200;

export interface BookRow {
  token_id: TokenId;
  best_bid: string | null;
  best_ask: string | null;
  best_bid_size: string | null;
  best_ask_size: string | null;
  // Time of the book's last change as reported by the bridge.
  at: string;
}

export interface StreamHealth {
  lagEvents: number;
  lastLagAt: string | null;
  lastError: string | null;
  lastErrorAt: string | null;
}

export interface DashboardState {
  snapshot: StateSnapshot | null;
  // Freshest system status we have (snapshot or heartbeat) and the local
  // time it arrived - lets the UI tell "fresh" from "last known".
  system: SystemStatus | null;
  systemReceivedAt: number | null;
  // Authoritative per-account state: only ever replaced from /api/state
  // (bus events only flip the kill-switch flag ahead of the next refresh).
  accounts: Record<string, AccountSnapshot>;
  books: Record<TokenId, BookRow>;
  relationships: RelationshipCatalog | null;
  opportunities: Array<OpportunityFoundEvent | OpportunityRejectedEvent>;
  executions: Array<StateTransitionEvent | FillEvent>;
  riskChecks: RiskCheckEvent[];
  killSwitchEvents: Array<KillSwitchTriggeredEvent | KillSwitchResetEvent>;
  reconciliations: ReconciliationResultEvent[];
  lastEventAt: string | null;
  stream: StreamHealth;
}

export const initialDashboardState: DashboardState = {
  snapshot: null,
  system: null,
  systemReceivedAt: null,
  accounts: {},
  books: {},
  relationships: null,
  opportunities: [],
  executions: [],
  riskChecks: [],
  killSwitchEvents: [],
  reconciliations: [],
  lastEventAt: null,
  stream: { lagEvents: 0, lastLagAt: null, lastError: null, lastErrorAt: null },
};

export type DashboardAction =
  | { kind: "snapshot"; snapshot: StateSnapshot; receivedAt: number }
  | { kind: "frames"; frames: StreamFrame[]; receivedAt: number }
  | { kind: "books"; books: BookTop[] }
  | { kind: "relationships"; catalog: RelationshipCatalog | null };

function prependAll<T>(list: T[], items: T[]): T[] {
  if (items.length === 0) return list;
  return [...items.reverse(), ...list].slice(0, FEED_CAP);
}

export function dashboardReducer(state: DashboardState, action: DashboardAction): DashboardState {
  switch (action.kind) {
    case "snapshot": {
      const accounts: Record<string, AccountSnapshot> = {};
      for (const acct of action.snapshot.accounts) accounts[acct.account.id] = acct;
      return {
        ...state,
        snapshot: action.snapshot,
        accounts,
        system: action.snapshot.system,
        systemReceivedAt: action.receivedAt,
      };
    }
    case "books": {
      const books: Record<TokenId, BookRow> = {};
      for (const b of action.books) {
        books[b.token_id] = {
          token_id: b.token_id,
          best_bid: b.best_bid,
          best_ask: b.best_ask,
          best_bid_size: b.best_bid_size,
          best_ask_size: b.best_ask_size,
          at: b.last_update,
        };
      }
      // Rows already updated by live events are at least as new.
      for (const [token, row] of Object.entries(state.books)) {
        const fetched = books[token];
        if (!fetched || new Date(row.at).getTime() >= new Date(fetched.at).getTime()) books[token] = row;
      }
      return { ...state, books };
    }
    case "relationships":
      return { ...state, relationships: action.catalog };
    case "frames":
      return applyFrames(state, action.frames, action.receivedAt);
  }
}

function applyFrames(state: DashboardState, frames: StreamFrame[], receivedAt: number): DashboardState {
  let books = state.books;
  let accounts = state.accounts;
  let system = state.system;
  let systemReceivedAt = state.systemReceivedAt;
  let stream = state.stream;
  let lastEventAt = state.lastEventAt;
  const opportunities: DashboardState["opportunities"] = [];
  const executions: DashboardState["executions"] = [];
  const riskChecks: RiskCheckEvent[] = [];
  const killSwitchEvents: DashboardState["killSwitchEvents"] = [];
  const reconciliations: ReconciliationResultEvent[] = [];

  const touchAccount = (id: string, patch: Partial<AccountSnapshot>) => {
    const existing = accounts[id];
    if (!existing) return;
    if (accounts === state.accounts) accounts = { ...accounts };
    accounts[id] = { ...existing, ...patch };
  };

  for (const frame of frames) {
    switch (frame.type) {
      case "StreamLagged":
        stream = { ...stream, lagEvents: stream.lagEvents + frame.skipped, lastLagAt: frame.at };
        continue;
      case "StreamError":
        stream = { ...stream, lastError: frame.message, lastErrorAt: frame.at };
        continue;
      case "SystemStatus":
        system = frame.status;
        systemReceivedAt = receivedAt;
        continue;
      default:
        break;
    }
    lastEventAt = frame.at;
    switch (frame.type) {
      case "BookUpdate":
        if (books === state.books) books = { ...books };
        books[frame.token_id] = {
          token_id: frame.token_id,
          best_bid: frame.best_bid,
          best_ask: frame.best_ask,
          best_bid_size: frame.best_bid_size ?? null,
          best_ask_size: frame.best_ask_size ?? null,
          at: frame.at,
        };
        break;
      case "OpportunityFound":
      case "OpportunityRejected":
        opportunities.push(frame);
        break;
      case "StateTransition":
      case "Fill":
        executions.push(frame);
        break;
      case "RiskCheck":
        riskChecks.push(frame);
        break;
      case "KillSwitchTriggered":
        killSwitchEvents.push(frame);
        if (frame.account_id) {
          touchAccount(frame.account_id, {
            kill_switch_global_tripped: true,
            kill_switch: { trigger: frame.trigger, tripped_at: frame.at },
          });
        }
        break;
      case "KillSwitchReset":
        killSwitchEvents.push(frame);
        if (frame.account_id) touchAccount(frame.account_id, { kill_switch_global_tripped: false, kill_switch: null });
        break;
      case "ReconciliationResult":
        reconciliations.push(frame);
        break;
    }
  }

  return {
    ...state,
    books,
    accounts,
    system,
    systemReceivedAt,
    stream,
    lastEventAt,
    opportunities: prependAll(state.opportunities, opportunities),
    executions: prependAll(state.executions, executions),
    riskChecks: prependAll(state.riskChecks, riskChecks),
    killSwitchEvents: prependAll(state.killSwitchEvents, killSwitchEvents),
    reconciliations: prependAll(state.reconciliations, reconciliations),
  };
}

// Events after which the bridge's authoritative account state (balances,
// positions, risk counters, kill switches) has changed and should be
// re-fetched - an event-triggered refresh, never a timer.
export function framesChangeAccountState(frames: StreamFrame[]): boolean {
  return frames.some(
    (f) =>
      f.type === "Fill" ||
      f.type === "StateTransition" ||
      f.type === "KillSwitchTriggered" ||
      f.type === "KillSwitchReset" ||
      f.type === "StreamLagged",
  );
}
