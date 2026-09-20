// Mirrors the wire types produced by rust/events/src/event.rs (bus events),
// rust/dashboard-bridge/src/snapshot.rs (GET /state), and
// rust/dashboard-bridge/src/command.rs (DashboardCommand, CommandOutcome).
// Every decimal/money field crosses the wire as a JSON string (rust_decimal's
// default serde behavior) - never parse them with `Number()` for anything
// that needs exact precision; format for display only.

export type AccountId = string;
export type TokenId = string;

export type AccountMode = "PAPER" | "LIVE";
export type TradingStatus = "RUNNING" | "PAUSED" | "STOPPED_NEW";

// ---- Bus events (GET /ws/events) ----------------------------------------

interface EventBase {
  at: string; // RFC3339
}

export interface BookUpdateEvent extends EventBase {
  type: "BookUpdate";
  token_id: TokenId;
  best_bid: string | null;
  best_ask: string | null;
}

export interface OpportunityFoundEvent extends EventBase {
  type: "OpportunityFound";
  opportunity_id: string;
  relationship_id: string;
  account_id: AccountId | null;
  probe_size: string;
  net_edge: string;
}

export interface OpportunityRejectedEvent extends EventBase {
  type: "OpportunityRejected";
  relationship_id: string;
  reason: string;
}

export interface StateTransitionEvent extends EventBase {
  type: "StateTransition";
  trade_id: string;
  account_id: AccountId;
  relationship_id: string;
  from: string;
  to: string;
  event: string;
}

export interface FillEvent extends EventBase {
  type: "Fill";
  trade_id: string;
  account_id: AccountId;
  token_id: TokenId;
  side: string;
  price: string;
  size: string;
  leg: number;
}

export interface RiskCheckEvent extends EventBase {
  type: "RiskCheck";
  account_id: AccountId;
  relationship_id: string;
  passed: boolean;
  reason: string | null;
}

export interface KillSwitchTriggeredEvent extends EventBase {
  type: "KillSwitchTriggered";
  account_id: AccountId | null;
  token_id: TokenId | null;
  trigger: string;
  scope: string;
}

export interface KillSwitchResetEvent extends EventBase {
  type: "KillSwitchReset";
  account_id: AccountId | null;
  token_id: TokenId | null;
  operator: string;
  reason: string;
}

export interface ReconciliationResultEvent extends EventBase {
  type: "ReconciliationResult";
  account_id: AccountId;
  corrections: number;
  clean: boolean;
}

export type BusEvent =
  | BookUpdateEvent
  | OpportunityFoundEvent
  | OpportunityRejectedEvent
  | StateTransitionEvent
  | FillEvent
  | RiskCheckEvent
  | KillSwitchTriggeredEvent
  | KillSwitchResetEvent
  | ReconciliationResultEvent;

// ---- GET /api/state -------------------------------------------------------

export interface Account {
  id: AccountId;
  label: string;
  mode: AccountMode;
  enabled: boolean;
  capital_allocation: string;
  created_at: string;
}

// Present once AccountSetCredentials has succeeded for this account - only
// ever the masked identifier, never ciphertext or plaintext.
export interface AccountCredentialsMasked {
  account_id: AccountId;
  api_key_masked: string;
}

export interface AccountSnapshot {
  account: Account;
  cash_balance: string;
  equity: string;
  realized_pnl_today: string;
  unrealized_pnl: string;
  positions: Record<TokenId, string>;
  concurrent_trades: number;
  open_orders: number;
  total_unhedged_notional: string;
  daily_net_pnl: string;
  kill_switch_global_tripped: boolean;
  risk_limits: RiskLimits;
  credentials_masked: AccountCredentialsMasked | null;
}

export interface StrategyThresholds {
  min_net_edge: string;
  min_ev: string;
  min_fill_probability: string;
  max_slippage_bps: number;
  max_book_age_ms: number;
  max_unhedged_time_s: number;
  max_order_size: string;
  max_participation_pct: string;
}

// Live counters from the embedded PAPER-mode orchestrator loop (see
// rust/orchestrator/src/lib.rs::run_embedded, spawned by dashboard-bridge
// when started with --relationships-file). Stays at its all-zero,
// running:false default when the bridge was started without that flag.
export interface OrchestratorSnapshot {
  running: boolean;
  execute_enabled: boolean;
  feed_events_processed: number;
  opportunities_found: number;
  trades_complete: number;
  trades_unwound: number;
  trades_unwind_failed: number;
  total_realized_pnl: string;
}

export interface StateSnapshot {
  trading_status: TradingStatus;
  strategy_thresholds: StrategyThresholds;
  live_mode_unlocked: boolean;
  command_version: number;
  accounts: AccountSnapshot[];
  orchestrator: OrchestratorSnapshot;
}

// ---- Commands (POST /api/command) -----------------------------------------

export interface RiskLimits {
  max_order_size: string;
  max_per_market_exposure: string;
  max_per_event_exposure: string;
  max_unhedged_notional: string;
  max_unhedged_seconds: number;
  max_concurrent_arb_trades: number;
  max_open_orders: number;
  daily_loss_limit: string;
}

export type DashboardCommand =
  | { type: "Start" }
  | { type: "Pause" }
  | { type: "StopNew" }
  | { type: "Cancel"; trade_id: string | null }
  | { type: "EmergencyHedge"; trade_id: string }
  | { type: "EmergencyUnwind"; trade_id: string }
  | { type: "GlobalKillSwitch"; reason: string }
  | { type: "GlobalKillSwitchReset"; reason: string }
  | { type: "AccountCreate"; label: string; mode: AccountMode; capital_allocation: string }
  | { type: "AccountEnable"; account_id: AccountId }
  | { type: "AccountDisable"; account_id: AccountId }
  | { type: "AccountSetMode"; account_id: AccountId; mode: AccountMode }
  | { type: "AccountSetLimits"; account_id: AccountId; limits: RiskLimits }
  | { type: "AccountKillSwitchReset"; account_id: AccountId; reason: string }
  | {
      type: "AccountSetCredentials";
      account_id: AccountId;
      api_key: string;
      api_secret: string;
      api_passphrase: string;
    }
  | { type: "AllocateCapitalManual"; total_capital: string; allocations: Record<AccountId, string> }
  | { type: "AllocateCapitalAutomatic"; total_capital: string }
  | ({ type: "StrategySetThresholds" } & StrategyThresholds);

export interface CommandResponse {
  command_version: number;
  accepted: boolean;
  reason: string | null;
  account_id: AccountId | null;
}

export interface HealthResponse {
  api: boolean;
  bridge: boolean;
}

// ---- Analytics --------------------------------------------------------------

export interface NetEdgeStats {
  count: number;
  mean: number;
  median: number;
  total: number;
}

export interface AnalyticsSummary {
  net_edge: NetEdgeStats;
  paired_execution_rate: number;
  partial_fill_rate: number;
  avg_captured_edge: number;
  leg_loss_rate: number;
}

export interface DailyPnl {
  trade_date: string;
  realized_pnl: string;
  trade_count: number;
  win_count: number;
  loss_count: number;
}

export interface RecentTrade {
  id: string;
  relationship_id: string;
  mode: string;
  final_state: string;
  notional: string;
  realized_pnl: string | null;
  opened_at: string;
  closed_at: string | null;
  account_id: AccountId | null;
}
