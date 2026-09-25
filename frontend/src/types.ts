// Mirrors the wire types produced by rust/events/src/event.rs (bus events),
// rust/dashboard-bridge/src/snapshot.rs (GET /state, /status, /books),
// rust/orchestrator/src/lib.rs (GET /relationships), and
// rust/dashboard-bridge/src/command.rs (DashboardCommand, CommandOutcome).
// Every decimal/money field crosses the wire as a JSON string (rust_decimal's
// serde behavior) - never parse them with `Number()` for anything that needs
// exact precision; format for display only.

export type AccountId = string;
export type TokenId = string;

export type AccountMode = "PAPER" | "LIVE";
export type TradingStatus = "RUNNING" | "PAUSED" | "STOPPED_NEW";
export type BalanceSource = "PAPER_LEDGER" | "UNAVAILABLE";

// ---- Bus events (GET /ws/events) ----------------------------------------

interface EventBase {
  at: string; // RFC3339
}

export interface BookUpdateEvent extends EventBase {
  type: "BookUpdate";
  token_id: TokenId;
  best_bid: string | null;
  best_ask: string | null;
  best_bid_size?: string | null;
  best_ask_size?: string | null;
}

export interface OpportunityLegDetail {
  token_id: TokenId;
  outcome: string;
  market_slug: string | null;
  avg_price: string;
  best_ask: string | null;
  size: string;
  cost: string;
  fee: string;
  fee_rate_bps: number;
  book_age_ms: number;
}

// net_edge = settlement_value_total - total_cost - fees - slippage_buffer - safety_buffer
export interface OpportunityDetail {
  config_version: string;
  relationship_type: string;
  settlement_value_total: string;
  total_cost: string;
  fees: string;
  slippage_buffer: string;
  safety_buffer: string;
  gross_edge: string;
  legs: OpportunityLegDetail[];
}

export interface OpportunityFoundEvent extends EventBase {
  type: "OpportunityFound";
  opportunity_id: string;
  relationship_id: string;
  account_id: AccountId | null;
  probe_size: string;
  net_edge: string;
  detail?: OpportunityDetail | null;
}

export type RejectionStage = "data" | "strategy" | "capacity" | "risk" | "execution";

export interface OpportunityRejectedEvent extends EventBase {
  type: "OpportunityRejected";
  relationship_id: string;
  reason: string;
  stage?: RejectionStage | null;
  account_id?: AccountId | null;
  net_edge?: string | null;
}

export interface StateTransitionEvent extends EventBase {
  type: "StateTransition";
  trade_id: string;
  account_id: AccountId;
  relationship_id: string;
  from: string;
  to: string;
  event: string;
  realized_pnl?: string | null;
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
  fee?: string | null;
  notional?: string | null;
  simulated?: boolean;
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

// Periodic heartbeat (every ~2s) carrying the same object /state returns as
// `system` - its absence means the event stream itself is stale.
export interface SystemStatusEvent extends EventBase {
  type: "SystemStatus";
  status: SystemStatus;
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
  | ReconciliationResultEvent
  | SystemStatusEvent;

// Control frames injected by the relays (not bus events):
// - StreamLagged: the bridge dropped `skipped` events for this client, so
//   the client must re-sync from /api/state.
// - StreamError: dashboard-api lost its connection to the bridge.
export interface StreamLaggedNotice {
  type: "StreamLagged";
  skipped: number;
  at: string;
}

export interface StreamErrorNotice {
  type: "StreamError";
  message: string;
  at: string;
}

export type StreamNotice = StreamLaggedNotice | StreamErrorNotice;
export type StreamFrame = BusEvent | StreamNotice;

// ---- GET /api/state --------------------------------------------------------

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

export interface KillSwitchInfo {
  trigger: string;
  tripped_at: string;
}

export interface AccountSnapshot {
  account: Account;
  // UNAVAILABLE (LIVE accounts): no exchange balance sync exists, so the
  // balance fields below are not real balances and must not be shown as such.
  balance_source: BalanceSource;
  cash_balance: string;
  equity: string; // cash + position_value + unrealized_pnl
  position_value: string; // booked value of held positions
  realized_pnl_today: string;
  realized_pnl_total: string;
  fees_paid: string;
  unrealized_pnl: string; // always 0: positions are not marked to market
  positions: Record<TokenId, string>;
  concurrent_trades: number;
  open_orders: number;
  total_unhedged_notional: string;
  daily_net_pnl: string; // what the risk module's daily loss limit checks
  kill_switch_global_tripped: boolean;
  kill_switch: KillSwitchInfo | null;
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

export interface LoopInfo {
  config_version: string;
  relationships_generated_at: string | null;
  relationships_in_file: number;
  tradable: number;
  executable: number;
  not_executable: number;
  invalid: number;
  tokens_watched: number;
  probe_size: string;
  default_fee_rate_bps: number;
  markets_with_known_fee_rate: number;
  mode: string;
}

export interface OrchestratorSnapshot {
  // false => started without --relationships-file: every counter is zero
  // because nothing runs, not because nothing happened.
  configured: boolean;
  execute_enabled: boolean;
  running: boolean;
  started_at_ms: number | null;
  feed_events_processed: number;
  evaluations: number;
  opportunities_found: number;
  opportunities_rejected: number;
  opportunities_suppressed: number;
  trades_rejected: number;
  trades_complete: number;
  trades_unwound: number;
  trades_unwind_failed: number;
  persist_dropped: number;
  last_opportunity_ms: number | null;
  last_trade_ms: number | null;
  total_realized_pnl: string;
  total_fees: string;
  info: LoopInfo | null;
  last_error: string | null;
}

export interface FeedStatus {
  connected: boolean;
  healthy: boolean;
  connected_since_ms: number | null;
  last_message_ms: number | null;
  last_message_age_ms: number | null;
  last_market_data_ms: number | null;
  last_market_data_age_ms: number | null;
  last_exchange_latency_ms: number | null;
  messages_received: number;
  parse_errors: number;
  reconnects: number;
  resyncs_ok: number;
  resync_failures: number;
  last_resync_ok_ms: number | null;
  desyncs_detected: number;
  subscribed_tokens: number;
  last_error: string | null;
}

export interface PersistenceStatus {
  enabled: boolean;
  rows_written: number;
  write_failures: number;
  last_success_ms: number | null;
  last_error: string | null;
}

export interface GlobalKillSwitchState {
  reason: string;
  actor: string;
  tripped_at: string;
}

export interface SystemStatus {
  server_time: string;
  bridge_started_at: string;
  trading_status: TradingStatus;
  execute_enabled: boolean;
  live_mode_unlocked: boolean;
  global_kill_switch: GlobalKillSwitchState | null;
  orchestrator: OrchestratorSnapshot;
  feed: FeedStatus | null;
  persistence: PersistenceStatus;
  credential_storage_available: boolean;
  event_subscribers: number;
  command_version: number;
}

export interface StateSnapshot {
  trading_status: TradingStatus;
  strategy_thresholds: StrategyThresholds;
  enforced_thresholds: string[];
  live_mode_unlocked: boolean;
  command_version: number;
  accounts: AccountSnapshot[];
  orchestrator: OrchestratorSnapshot;
  system: SystemStatus;
}

// ---- GET /api/books, /api/relationships ------------------------------------

export interface BookTop {
  token_id: TokenId;
  best_bid: string | null;
  best_bid_size: string | null;
  best_ask: string | null;
  best_ask_size: string | null;
  bid_levels: number;
  ask_levels: number;
  tick_size: string;
  min_order_size: string;
  crossed: boolean;
  last_update: string;
  age_ms: number;
}

export interface LegSummary {
  token_id: TokenId;
  outcome: string;
  market_condition_id: string;
  market_slug: string | null;
  fee_rate_bps: number;
  fee_rate_source: "market" | "default";
}

export interface RelationshipSummary {
  id: string;
  kind: string;
  settlement_value: string;
  legs: LegSummary[];
  executable: boolean;
  not_executable_reason: string | null;
}

export interface RelationshipCatalog {
  config_version: string;
  generated_at: string | null;
  relationships: RelationshipSummary[];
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
  database: boolean;
}

// ---- Analytics (GET /api/analytics/*) ---------------------------------------
// A rate with no denominator is null ("no data"), never 0.

export interface NetEdgeStats {
  count: number;
  mean: number | null;
  median: number | null;
  total: number | null;
}

export interface AnalyticsSummary {
  window_days: number;
  sample: {
    opportunities: number;
    trades: number;
    trades_entered: number;
    trades_complete: number;
    orders: number;
  };
  net_edge: NetEdgeStats;
  paired_execution_rate: number | null;
  partial_fill_rate: number | null;
  avg_captured_edge: number | null;
  leg_loss_rate: number | null;
  total_realized_pnl: string;
  fees_total: string;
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
  account_label: string | null;
  fees: string;
}
