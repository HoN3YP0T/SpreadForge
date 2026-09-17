import type {
  AccountSnapshot,
  BusEvent,
  FillEvent,
  KillSwitchResetEvent,
  KillSwitchTriggeredEvent,
  OpportunityFoundEvent,
  OpportunityRejectedEvent,
  ReconciliationResultEvent,
  RiskCheckEvent,
  StateSnapshot,
  StateTransitionEvent,
  TokenId,
} from "../types";

const FEED_CAP = 200;

export interface BookRow {
  token_id: TokenId;
  best_bid: string | null;
  best_ask: string | null;
  at: string;
}

export interface DashboardState {
  snapshot: StateSnapshot | null;
  accounts: Record<string, AccountSnapshot>;
  books: Record<TokenId, BookRow>;
  opportunities: Array<OpportunityFoundEvent | OpportunityRejectedEvent>;
  executions: Array<StateTransitionEvent | FillEvent>;
  riskChecks: RiskCheckEvent[];
  killSwitchEvents: Array<KillSwitchTriggeredEvent | KillSwitchResetEvent>;
  reconciliations: ReconciliationResultEvent[];
  lastEventAt: string | null;
}

export const initialDashboardState: DashboardState = {
  snapshot: null,
  accounts: {},
  books: {},
  opportunities: [],
  executions: [],
  riskChecks: [],
  killSwitchEvents: [],
  reconciliations: [],
  lastEventAt: null,
};

export type DashboardAction =
  | { kind: "snapshot"; snapshot: StateSnapshot }
  | { kind: "event"; event: BusEvent };

function prepend<T>(list: T[], item: T): T[] {
  return [item, ...list].slice(0, FEED_CAP);
}

// Best-effort optimistic display delta only - not authoritative. The
// bridge's real per-account balances are re-synced by re-fetching /state
// (see useDashboardState.refreshSnapshot), since no orchestrator currently
// writes fills back into AccountContext.balances on its own.
function applyFillOptimistically(account: AccountSnapshot, fill: FillEvent): AccountSnapshot {
  const signedSize = fill.side === "BUY" ? Number(fill.size) : -Number(fill.size);
  const cashDelta = fill.side === "BUY" ? -Number(fill.price) * Number(fill.size) : Number(fill.price) * Number(fill.size);
  const prevPosition = Number(account.positions[fill.token_id] ?? "0");
  return {
    ...account,
    cash_balance: (Number(account.cash_balance) + cashDelta).toString(),
    positions: {
      ...account.positions,
      [fill.token_id]: (prevPosition + signedSize).toString(),
    },
  };
}

export function dashboardReducer(state: DashboardState, action: DashboardAction): DashboardState {
  if (action.kind === "snapshot") {
    const accounts: Record<string, AccountSnapshot> = {};
    for (const acct of action.snapshot.accounts) {
      accounts[acct.account.id] = acct;
    }
    return { ...state, snapshot: action.snapshot, accounts };
  }

  const event = action.event;
  const next: DashboardState = { ...state, lastEventAt: event.at };

  switch (event.type) {
    case "BookUpdate":
      return {
        ...next,
        books: {
          ...state.books,
          [event.token_id]: {
            token_id: event.token_id,
            best_bid: event.best_bid,
            best_ask: event.best_ask,
            at: event.at,
          },
        },
      };

    case "OpportunityFound":
    case "OpportunityRejected":
      return { ...next, opportunities: prepend(state.opportunities, event) };

    case "StateTransition":
      return { ...next, executions: prepend(state.executions, event) };

    case "Fill": {
      const executions = prepend(state.executions, event);
      const existing = state.accounts[event.account_id];
      if (!existing) {
        return { ...next, executions };
      }
      return {
        ...next,
        executions,
        accounts: {
          ...state.accounts,
          [event.account_id]: applyFillOptimistically(existing, event),
        },
      };
    }

    case "RiskCheck":
      return { ...next, riskChecks: prepend(state.riskChecks, event) };

    case "KillSwitchTriggered": {
      const killSwitchEvents = prepend(state.killSwitchEvents, event);
      if (!event.account_id) {
        return { ...next, killSwitchEvents };
      }
      const existing = state.accounts[event.account_id];
      if (!existing) return { ...next, killSwitchEvents };
      return {
        ...next,
        killSwitchEvents,
        accounts: {
          ...state.accounts,
          [event.account_id]: { ...existing, kill_switch_global_tripped: true },
        },
      };
    }

    case "KillSwitchReset": {
      const killSwitchEvents = prepend(state.killSwitchEvents, event);
      if (!event.account_id) {
        return { ...next, killSwitchEvents };
      }
      const existing = state.accounts[event.account_id];
      if (!existing) return { ...next, killSwitchEvents };
      return {
        ...next,
        killSwitchEvents,
        accounts: {
          ...state.accounts,
          [event.account_id]: { ...existing, kill_switch_global_tripped: false },
        },
      };
    }

    case "ReconciliationResult":
      return { ...next, reconciliations: prepend(state.reconciliations, event) };

    default:
      return next;
  }
}
