//! The orchestrator loop `docs/complete-guide.md` Section 4 describes:
//! wires the live feed, arb detection, the risk gate, and the execution
//! state machine into one running process. Every order goes through
//! `spreadforge_execution::PaperGateway` - no real order is ever
//! submitted, no real credentials are needed.
//!
//! Two entry points share one loop (`run_embedded`):
//! - `run()` - standalone (`bin/hotpath`): a private registry holding one
//!   synthetic PAPER account, no dashboard.
//! - `run_embedded()` - driven by `dashboard-bridge`: trades against the
//!   bridge's real account registry and publishes every opportunity, fill
//!   and rejection onto the shared `EventBus`.
//!
//! What the loop does for each batch of feed updates:
//! 1. Evaluates only the relationships touching tokens that changed, using
//!    the *live* strategy settings (`strategy.rs` - dashboard threshold
//!    changes apply immediately) and an effective book that excludes
//!    liquidity earlier paper fills already consumed (`paper.rs`).
//! 2. Refuses to believe an opportunity whose data isn't trustworthy - an
//!    unhealthy feed, a stale or crossed book, a probe below the exchange's
//!    minimum order size, or one that would take too much of the visible
//!    depth (`gates.rs`) - and says exactly why.
//! 3. Throttles identical repeats so a persisting condition doesn't flood
//!    the dashboard (or the database) with the same row every update.
//! 4. When trading is enabled, routes the trade to the first enabled PAPER
//!    account with enough cash and an un-tripped kill switch, and runs it
//!    through `execute.rs`'s approve -> legs -> settle phases without ever
//!    taking the account out of the registry.
//!
//! Scope: only 2-leg relationships are executable - the execution state
//! machine is a Leg1/Leg2 model. Larger relationships are counted and
//! reported as not executable, never silently dropped. Every trade is a
//! synchronous FOK sequence that resolves (filled, rejected, or unwound)
//! within one pass, so there is never a resting order for
//! Cancel/EmergencyHedge/EmergencyUnwind to target.

pub mod execute;
pub mod gates;
pub mod paper;
pub mod strategy;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use spreadforge_accounts::{
    Account, AccountBalances, AccountContext, AccountMode, AccountRegistry,
};
use spreadforge_arb::{
    detect_relationship_opportunity, ArbParams, FeeSchedule, Opportunity, Relationship,
    RelationshipConfig, RelationshipIndex, RelationshipType,
};
use spreadforge_book::BookStore;
use spreadforge_common::{ConditionId, Side, Size, TokenId};
use spreadforge_events::{AccountId, Event, EventBus, OpportunityDetail, OpportunityLegDetail};
use spreadforge_feed::{FeedEngine, FeedEngineConfig, FeedEvent, FeedStatus};
use spreadforge_risk::{RiskLimits, SignedRiskLimits};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use uuid::Uuid;

pub use execute::{
    approve_trade, execute_legs, execute_opportunity, settle_trade, ApprovedTrade, LegFill,
    TradeOutcome,
};
pub use strategy::{shared_strategy, SharedStrategy, StrategySettings};

// Re-exported so a caller building a `ws_url`/`rest_url` default (`bin/hotpath`,
// `dashboard-bridge`) doesn't need its own direct `spreadforge-feed` dependency.
pub use spreadforge_feed::rest::DEFAULT_CLOB_REST_URL;
pub use spreadforge_feed::ws::DEFAULT_CLOB_WS_URL;
pub use spreadforge_feed::{FeedStatus as SharedFeedStatus, FeedStatusSnapshot};

/// Fee rate assumed for a market the relationships file carries no rate
/// for. Deliberately the *highest* documented Polymarket category rate
/// (crypto, 7% - see docs/polymarket-api-notes.md): an unknown fee must
/// never make an edge look bigger than it could really be.
pub const CONSERVATIVE_DEFAULT_FEE_RATE_BPS: u32 = 700;

/// Polymarket's market channel lives at `/ws/market`; a bare `/ws` (what an
/// older `.env.example` documented) is rejected by the server with HTTP 404,
/// which would leave the feed failing forever. Append the channel when a
/// URL names only the `/ws` root.
pub fn normalize_market_ws_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.ends_with("/ws") {
        tracing::warn!(
            url,
            "market WS URL has no channel path; using {trimmed}/market"
        );
        format!("{trimmed}/market")
    } else {
        trimmed.to_string()
    }
}

/// How long an identical opportunity/rejection for the same relationship
/// is suppressed before being reported (and persisted) again.
const REPEAT_SUPPRESSION: Duration = Duration::from_secs(5);
/// Upper bound on feed events folded into one evaluation batch.
const MAX_BATCH: usize = 512;

/// A relationships file plus the extras the arb crate's schema doesn't
/// model: when it was generated and each market's own taker fee rate.
#[derive(Debug, Clone)]
pub struct LoadedRelationships {
    pub config: RelationshipConfig,
    pub generated_at: Option<DateTime<Utc>>,
    /// Per-market taker fee rate (bps) as reported by Polymarket at
    /// discovery time (`fee_rate_bps` on each leg).
    pub fee_rate_bps: HashMap<ConditionId, u32>,
}

impl LoadedRelationships {
    pub fn from_config(config: RelationshipConfig) -> Self {
        Self {
            config,
            generated_at: None,
            fee_rate_bps: HashMap::new(),
        }
    }
}

#[derive(serde::Deserialize)]
struct RawRelationshipsFile {
    #[serde(default)]
    generated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    relationships: Vec<RawRelationship>,
}

#[derive(serde::Deserialize)]
struct RawRelationship {
    #[serde(default)]
    legs: Vec<RawLeg>,
}

#[derive(serde::Deserialize)]
struct RawLeg {
    market_condition_id: String,
    #[serde(default)]
    fee_rate_bps: Option<u32>,
}

pub fn load_relationships(path: &Path) -> Result<LoadedRelationships> {
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read relationships file {}", path.display()))?;
    let config: RelationshipConfig = serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse relationships file {}", path.display()))?;
    let raw: RawRelationshipsFile = serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse relationships file {}", path.display()))?;
    let mut fee_rate_bps = HashMap::new();
    for rel in raw.relationships {
        for leg in rel.legs {
            if let Some(bps) = leg.fee_rate_bps {
                fee_rate_bps.insert(ConditionId::from(leg.market_condition_id), bps);
            }
        }
    }
    Ok(LoadedRelationships {
        config,
        generated_at: raw.generated_at,
        fee_rate_bps,
    })
}

pub fn load_relationship_config(path: &Path) -> Result<RelationshipConfig> {
    Ok(load_relationships(path)?.config)
}

/// `path` points at the same `SignedRiskLimits` JSON shape
/// `SPREADFORGE_RISK_LIMITS_FILE`/`rust/risk/examples/sign.rs` produce -
/// only the `.limits` field is used here, since PAPER/MONITOR mode never
/// checks the signature (that's LIVE-mode-only, in `live_gate`).
pub fn load_risk_limits(path: Option<&Path>) -> Result<RiskLimits> {
    match path {
        Some(p) => {
            let contents = std::fs::read_to_string(p)
                .with_context(|| format!("failed to read risk-limits file {}", p.display()))?;
            let signed: SignedRiskLimits = serde_json::from_str(&contents)
                .with_context(|| format!("failed to parse risk-limits file {}", p.display()))?;
            Ok(signed.limits)
        }
        None => Ok(default_risk_limits()),
    }
}

/// Conservative built-in ceilings, used only when no risk-limits file is
/// supplied - mirrors `dashboard-bridge`'s `default_ceilings()`.
pub fn default_risk_limits() -> RiskLimits {
    RiskLimits {
        max_order_size: Size::new(Decimal::from(1000)).unwrap(),
        max_per_market_exposure: Decimal::from(5000),
        max_per_event_exposure: Decimal::from(15000),
        max_unhedged_notional: Decimal::from(10000),
        max_unhedged_seconds: 30,
        max_concurrent_arb_trades: 5,
        max_open_orders: 20,
        daily_loss_limit: Decimal::from(2000),
    }
}

/// Kept for callers that build static `ArbParams` directly (tests,
/// backtests); the running loop derives its params from `StrategySettings`.
pub fn default_arb_params(min_net_edge: Decimal, fee_rate_bps: u32) -> ArbParams {
    ArbParams {
        fee_schedule: FeeSchedule::flat(fee_rate_bps),
        slippage_bps: 50,
        safety_buffer_bps: strategy::SAFETY_BUFFER_BPS,
        min_net_edge,
    }
}

pub fn relationship_type_name(kind: RelationshipType) -> &'static str {
    match kind {
        RelationshipType::YesNoComplement => "YES_NO_COMPLEMENT",
        RelationshipType::MultiOutcomeExhaustive => "MULTI_OUTCOME_EXHAUSTIVE",
        RelationshipType::VerifiedEquivalent => "VERIFIED_EQUIVALENT",
        RelationshipType::VerifiedConditional => "VERIFIED_CONDITIONAL",
    }
}

// ---------------------------------------------------------------------------
// Relationship catalog (what the loop is watching, for display)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct LegSummary {
    pub token_id: String,
    pub outcome: String,
    pub market_condition_id: String,
    pub market_slug: Option<String>,
    pub fee_rate_bps: u32,
    pub fee_rate_source: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelationshipSummary {
    pub id: String,
    pub kind: &'static str,
    pub settlement_value: String,
    pub legs: Vec<LegSummary>,
    pub executable: bool,
    /// Why this TRADABLE relationship isn't executed, if it isn't.
    pub not_executable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelationshipCatalog {
    pub config_version: String,
    pub generated_at: Option<DateTime<Utc>>,
    pub relationships: Vec<RelationshipSummary>,
}

// ---------------------------------------------------------------------------
// Stats
// ---------------------------------------------------------------------------

/// Static facts about what the running loop loaded.
#[derive(Debug, Clone, Serialize, Default)]
pub struct LoopInfo {
    pub config_version: String,
    pub relationships_generated_at: Option<DateTime<Utc>>,
    pub relationships_in_file: usize,
    pub tradable: usize,
    pub executable: usize,
    pub not_executable: usize,
    pub invalid: usize,
    pub tokens_watched: usize,
    pub probe_size: String,
    pub default_fee_rate_bps: u32,
    pub markets_with_known_fee_rate: usize,
    pub mode: &'static str,
}

/// Live counters, readable from any thread. Counters only ever increase.
#[derive(Default)]
pub struct OrchestratorStats {
    pub running: AtomicBool,
    pub started_at_ms: AtomicI64,
    pub feed_events_processed: AtomicU64,
    pub evaluations: AtomicU64,
    pub opportunities_found: AtomicU64,
    pub opportunities_rejected: AtomicU64,
    pub opportunities_suppressed: AtomicU64,
    pub trades_rejected: AtomicU64,
    pub trades_complete: AtomicU64,
    pub trades_unwound: AtomicU64,
    pub trades_unwind_failed: AtomicU64,
    pub persist_dropped: AtomicU64,
    pub last_opportunity_ms: AtomicI64,
    pub last_trade_ms: AtomicI64,
    total_realized_pnl: Mutex<Decimal>,
    total_fees: Mutex<Decimal>,
    info: Mutex<Option<LoopInfo>>,
    last_error: Mutex<Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrchestratorStatsSnapshot {
    pub running: bool,
    pub started_at_ms: Option<i64>,
    pub feed_events_processed: u64,
    pub evaluations: u64,
    pub opportunities_found: u64,
    pub opportunities_rejected: u64,
    pub opportunities_suppressed: u64,
    pub trades_rejected: u64,
    pub trades_complete: u64,
    pub trades_unwound: u64,
    pub trades_unwind_failed: u64,
    pub persist_dropped: u64,
    pub last_opportunity_ms: Option<i64>,
    pub last_trade_ms: Option<i64>,
    pub total_realized_pnl: Decimal,
    pub total_fees: Decimal,
    pub info: Option<LoopInfo>,
    pub last_error: Option<String>,
}

fn opt_ms(v: i64) -> Option<i64> {
    (v > 0).then_some(v)
}

impl OrchestratorStats {
    pub fn total_realized_pnl(&self) -> Decimal {
        *self.total_realized_pnl.lock().unwrap()
    }

    fn add_trade_result(&self, pnl: Decimal, fees: Decimal) {
        *self.total_realized_pnl.lock().unwrap() += pnl;
        *self.total_fees.lock().unwrap() += fees;
    }

    pub fn set_error(&self, error: impl Into<String>) {
        *self.last_error.lock().unwrap() = Some(error.into());
    }

    pub fn info(&self) -> Option<LoopInfo> {
        self.info.lock().unwrap().clone()
    }

    pub fn snapshot(&self) -> OrchestratorStatsSnapshot {
        OrchestratorStatsSnapshot {
            running: self.running.load(Ordering::SeqCst),
            started_at_ms: opt_ms(self.started_at_ms.load(Ordering::Relaxed)),
            feed_events_processed: self.feed_events_processed.load(Ordering::Relaxed),
            evaluations: self.evaluations.load(Ordering::Relaxed),
            opportunities_found: self.opportunities_found.load(Ordering::Relaxed),
            opportunities_rejected: self.opportunities_rejected.load(Ordering::Relaxed),
            opportunities_suppressed: self.opportunities_suppressed.load(Ordering::Relaxed),
            trades_rejected: self.trades_rejected.load(Ordering::Relaxed),
            trades_complete: self.trades_complete.load(Ordering::Relaxed),
            trades_unwound: self.trades_unwound.load(Ordering::Relaxed),
            trades_unwind_failed: self.trades_unwind_failed.load(Ordering::Relaxed),
            persist_dropped: self.persist_dropped.load(Ordering::Relaxed),
            last_opportunity_ms: opt_ms(self.last_opportunity_ms.load(Ordering::Relaxed)),
            last_trade_ms: opt_ms(self.last_trade_ms.load(Ordering::Relaxed)),
            total_realized_pnl: self.total_realized_pnl(),
            total_fees: *self.total_fees.lock().unwrap(),
            info: self.info(),
            last_error: self.last_error.lock().unwrap().clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Persistence records (consumed by dashboard-bridge's Postgres writer)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct OpportunityRecord {
    pub id: Uuid,
    pub relationship_id: String,
    pub config_version: String,
    pub detected_at: DateTime<Utc>,
    pub probe_size: Decimal,
    pub total_leg_cost: Decimal,
    pub fees: Decimal,
    pub slippage_buffer: Decimal,
    pub safety_buffer: Decimal,
    pub settlement_value_total: Decimal,
    pub net_edge: Decimal,
    pub acted_on: bool,
}

#[derive(Debug, Clone)]
pub struct TradeRecord {
    pub trade_id: Uuid,
    pub opportunity_id: Uuid,
    pub account_id: AccountId,
    pub relationship_id: String,
    pub config_version: String,
    pub final_state: &'static str,
    pub notional: Decimal,
    pub realized_pnl: Option<Decimal>,
    pub opened_at: DateTime<Utc>,
    pub closed_at: DateTime<Utc>,
    pub fills: Vec<LegFill>,
}

#[derive(Debug, Clone)]
pub enum PersistRecord {
    ConfigVersion {
        version: String,
        generated_at: Option<DateTime<Utc>>,
        relationship_count: usize,
        tradable_count: usize,
    },
    Opportunity(OpportunityRecord),
    Trade(TradeRecord),
}

pub type PersistSink = tokio::sync::mpsc::Sender<PersistRecord>;

fn persist(sink: &Option<PersistSink>, stats: &OrchestratorStats, record: PersistRecord) {
    if let Some(tx) = sink {
        if tx.try_send(record).is_err() {
            // Full or closed: never block the trading loop on the database.
            stats.persist_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// Bus + ledger recording
// ---------------------------------------------------------------------------

fn side_str(side: Side) -> &'static str {
    match side {
        Side::Buy => "BUY",
        Side::Sell => "SELL",
    }
}

fn apply_and_publish_fill(
    bus: &EventBus,
    account_id: AccountId,
    balances: &mut AccountBalances,
    trade_id: Uuid,
    fill: &LegFill,
) {
    let signed_size = match fill.side {
        Side::Buy => fill.size.raw(),
        Side::Sell => -fill.size.raw(),
    };
    balances.apply_fill(fill.token_id.clone(), signed_size, fill.cash_delta());
    balances.record_fee(fill.fee);
    bus.publish(Event::Fill {
        trade_id,
        account_id,
        token_id: fill.token_id.clone(),
        side: side_str(fill.side).to_string(),
        price: fill.avg_price.to_string(),
        size: fill.size.to_string(),
        leg: fill.leg,
        fee: Some(fill.fee.to_string()),
        notional: Some(fill.total_cost.to_string()),
        simulated: true,
        at: fill.filled_at,
    });
}

/// Turns one post-approval `TradeOutcome` into the account's ledger entries
/// and the dashboard-visible record of it: every fill applied to `balances`
/// (cash moves by notional and fee), realized P&L booked, a completed
/// set's locked settlement value added to `position_value`, and one
/// terminal `StateTransition` (carrying the realized P&L) per trade.
#[allow(clippy::too_many_arguments)]
pub fn record_outcome(
    bus: &EventBus,
    account_id: AccountId,
    balances: &mut AccountBalances,
    relationship_id: &str,
    trade_id: Uuid,
    outcome: &TradeOutcome,
    settlement_value_total: Decimal,
    now: DateTime<Utc>,
) {
    for fill in outcome.fills() {
        apply_and_publish_fill(bus, account_id, balances, trade_id, fill);
    }
    let (to, description) = match outcome {
        TradeOutcome::RejectedPreTrade { reason } => {
            bus.publish(Event::OpportunityRejected {
                relationship_id: relationship_id.to_string(),
                reason: reason.clone(),
                stage: Some("execution".into()),
                account_id: Some(account_id),
                net_edge: None,
                at: now,
            });
            ("RejectedPreTrade", reason.clone())
        }
        TradeOutcome::Complete { .. } => {
            balances.position_value += settlement_value_total;
            (
                "Complete",
                "both legs filled; complete set held".to_string(),
            )
        }
        TradeOutcome::Unwound { .. } => ("Unwound", "leg2 failed; leg1 sold back".to_string()),
        TradeOutcome::UnwindFailed { .. } => (
            "UnwindFailed",
            "unwind failed - residual exposure booked at zero".to_string(),
        ),
    };
    if let Some(pnl) = outcome.realized_pnl() {
        balances.record_realized(pnl, now);
    }
    bus.publish(Event::StateTransition {
        trade_id,
        account_id,
        relationship_id: relationship_id.to_string(),
        from: "Found".into(),
        to: to.into(),
        event: description,
        realized_pnl: outcome.realized_pnl().map(|p| p.to_string()),
        at: now,
    });
    if matches!(outcome, TradeOutcome::UnwindFailed { .. }) {
        bus.publish(Event::KillSwitchTriggered {
            account_id: Some(account_id),
            token_id: None,
            trigger: execute::unwind_failed_context(trade_id),
            scope: "account".into(),
            at: now,
        });
    }
}

// ---------------------------------------------------------------------------
// Account selection
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum SelectionError {
    /// No account could take the trade at all (stage "capacity").
    Capacity(String),
    /// An account was chosen but its own risk check refused (stage "risk").
    Risk {
        account_id: AccountId,
        trade_id: Uuid,
        reason: String,
    },
}

/// Picks the account a trade is routed to - the first (oldest, then by id)
/// enabled PAPER account whose kill switch doesn't block these tokens and
/// whose cash covers the full cost including fees - and runs its risk
/// check (phase 1). Called with the registry lock held.
fn select_and_approve(
    registry: &mut AccountRegistry,
    relationship: &Relationship,
    opp: &Opportunity,
    now: DateTime<Utc>,
) -> Result<(AccountId, ApprovedTrade), SelectionError> {
    let required = opp.total_leg_cost + opp.fees;
    let mut candidates: Vec<(DateTime<Utc>, AccountId)> = registry
        .all()
        .filter(|c| c.account.enabled && c.account.mode == AccountMode::Paper)
        .map(|c| (c.account.created_at, c.account.id))
        .collect();
    if candidates.is_empty() {
        return Err(SelectionError::Capacity(
            "no enabled PAPER account to trade with".into(),
        ));
    }
    candidates.sort();

    let tokens: Vec<&TokenId> = relationship.legs.iter().map(|l| &l.token_id).collect();
    let mut blocked = 0usize;
    let mut best_cash: Option<Decimal> = None;
    for (_, id) in &candidates {
        let ctx = registry.get(id).expect("listed above");
        if tokens.iter().any(|t| ctx.kill_switch.blocks_leg1(t)) {
            blocked += 1;
            continue;
        }
        let cash = ctx.balances.cash_balance;
        if cash < required {
            best_cash = Some(best_cash.map_or(cash, |b: Decimal| b.max(cash)));
            continue;
        }
        let ctx = registry.get_mut(id).expect("listed above");
        return match approve_trade(
            relationship,
            opp,
            &ctx.risk_limits,
            &mut ctx.risk_state,
            &ctx.kill_switch,
            now,
        ) {
            Ok(approved) => Ok((*id, approved)),
            Err((trade_id, reason)) => Err(SelectionError::Risk {
                account_id: *id,
                trade_id,
                reason,
            }),
        };
    }
    if blocked == candidates.len() {
        return Err(SelectionError::Capacity(
            "kill switch tripped on every enabled PAPER account".into(),
        ));
    }
    Err(SelectionError::Capacity(format!(
        "insufficient paper cash: trade needs {} (cost {} + fees {}), best available {}",
        required.round_dp(6),
        opp.total_leg_cost.round_dp(6),
        opp.fees.round_dp(6),
        best_cash.unwrap_or_default().round_dp(6)
    )))
}

// ---------------------------------------------------------------------------
// Repeat suppression
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RepeatSuppressor {
    last: HashMap<String, (Instant, String)>,
}

impl RepeatSuppressor {
    /// True if `fingerprint` for `relationship_id` should be reported now.
    fn allow(&mut self, relationship_id: &str, fingerprint: String) -> bool {
        let now = Instant::now();
        if let Some((at, fp)) = self.last.get(relationship_id) {
            if *fp == fingerprint && now.duration_since(*at) < REPEAT_SUPPRESSION {
                return false;
            }
        }
        self.last
            .insert(relationship_id.to_string(), (now, fingerprint));
        true
    }

    /// After a trade the book it traded against has changed (at least in
    /// the paper ledger's view): an identical-looking opportunity next is
    /// new liquidity, not a repeat, and must not be suppressed.
    fn forget(&mut self, relationship_id: &str) {
        self.last.remove(relationship_id);
    }
}

// ---------------------------------------------------------------------------
// The loop
// ---------------------------------------------------------------------------

pub struct EmbeddedConfig {
    pub relationships: LoadedRelationships,
    pub probe_size: Size,
    /// Fee rate for markets the relationships file carries no rate for.
    pub default_fee_rate_bps: u32,
    pub ws_url: String,
    pub rest_url: String,
}

/// Shared state the loop reads and writes - owned by the caller so it can
/// also be reported (e.g. on `dashboard-bridge`'s `GET /state`).
#[derive(Clone)]
pub struct EmbeddedHandles {
    pub registry: Arc<Mutex<AccountRegistry>>,
    pub bus: EventBus,
    /// Gate for acting on opportunities (detection always runs).
    pub execute_enabled: Arc<AtomicBool>,
    pub stats: Arc<OrchestratorStats>,
    pub strategy: SharedStrategy,
    pub store: Arc<RwLock<BookStore>>,
    pub feed_status: Arc<FeedStatus>,
    pub persist: Option<PersistSink>,
}

impl EmbeddedHandles {
    pub fn new(
        registry: Arc<Mutex<AccountRegistry>>,
        bus: EventBus,
        strategy: SharedStrategy,
    ) -> Self {
        Self {
            registry,
            bus,
            execute_enabled: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(OrchestratorStats::default()),
            strategy,
            store: Arc::new(RwLock::new(BookStore::new())),
            feed_status: Arc::new(FeedStatus::new()),
            persist: None,
        }
    }
}

/// What the loop will watch, derived from a relationships file: the valid,
/// executable relationships indexed by token, plus the catalog/metadata
/// used for display and fee lookup.
pub struct PreparedRelationships {
    pub index: RelationshipIndex,
    pub catalog: RelationshipCatalog,
    pub info: LoopInfo,
    pub fee_schedule: FeeSchedule,
    pub tokens: Vec<TokenId>,
}

pub fn prepare_relationships(
    loaded: LoadedRelationships,
    probe_size: Size,
    default_fee_rate_bps: u32,
) -> Result<PreparedRelationships> {
    let LoadedRelationships {
        config,
        generated_at,
        fee_rate_bps,
    } = loaded;
    let in_file = config.relationships.len();
    let version = config.version.clone();

    let mut fee_schedule = FeeSchedule::flat(default_fee_rate_bps);
    fee_schedule.overrides_bps = fee_rate_bps;

    let mut summaries = Vec::new();
    let mut executable_rels = Vec::new();
    let (mut tradable, mut invalid, mut not_executable) = (0usize, 0usize, 0usize);
    for rel in config.relationships {
        if !rel.is_tradable() {
            continue;
        }
        tradable += 1;
        let reason = match gates::validate_relationship(&rel) {
            Err(e) => {
                invalid += 1;
                tracing::warn!(relationship_id = %rel.id, reason = %e, "invalid TRADABLE relationship ignored");
                Some(format!("invalid: {e}"))
            }
            Ok(()) if rel.legs.len() != 2 => {
                not_executable += 1;
                Some(format!(
                    "{} legs - the execution state machine only trades 2-leg relationships",
                    rel.legs.len()
                ))
            }
            Ok(()) => None,
        };
        summaries.push(RelationshipSummary {
            id: rel.id.clone(),
            kind: relationship_type_name(rel.kind),
            settlement_value: rel.settlement_value.clone(),
            legs: rel
                .legs
                .iter()
                .map(|l| {
                    let known = fee_schedule
                        .overrides_bps
                        .get(&l.market_condition_id)
                        .copied();
                    LegSummary {
                        token_id: l.token_id.to_string(),
                        outcome: l.outcome.clone(),
                        market_condition_id: l.market_condition_id.to_string(),
                        market_slug: l.market_slug.clone(),
                        fee_rate_bps: known.unwrap_or(default_fee_rate_bps),
                        fee_rate_source: if known.is_some() { "market" } else { "default" },
                    }
                })
                .collect(),
            executable: reason.is_none(),
            not_executable_reason: reason.clone(),
        });
        if reason.is_none() {
            executable_rels.push(rel);
        }
    }

    let executable = executable_rels.len();
    let index = RelationshipIndex::from_config(RelationshipConfig {
        version: version.clone(),
        relationships: executable_rels,
    });
    let mut tokens: Vec<TokenId> = index
        .all()
        .flat_map(|r| r.legs.iter().map(|l| l.token_id.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    tokens.sort();
    if tokens.is_empty() {
        anyhow::bail!(
            "no executable relationships to watch ({tradable} TRADABLE in file, {invalid} invalid, \
             {not_executable} with more than 2 legs)"
        );
    }
    if let Some(generated) = generated_at {
        let age = Utc::now() - generated;
        if age > chrono::Duration::hours(24) {
            tracing::warn!(
                generated_at = %generated,
                age_hours = age.num_hours(),
                "relationships file is more than a day old - markets may have closed or changed; \
                 re-run discovery"
            );
        }
    }
    let info = LoopInfo {
        config_version: version.clone(),
        relationships_generated_at: generated_at,
        relationships_in_file: in_file,
        tradable,
        executable,
        not_executable,
        invalid,
        tokens_watched: tokens.len(),
        probe_size: probe_size.to_string(),
        default_fee_rate_bps,
        markets_with_known_fee_rate: fee_schedule.overrides_bps.len(),
        mode: "PAPER",
    };
    Ok(PreparedRelationships {
        index,
        catalog: RelationshipCatalog {
            config_version: version,
            generated_at,
            relationships: summaries,
        },
        info,
        fee_schedule,
        tokens,
    })
}

fn fee_rate_for(schedule: &FeeSchedule, condition: &ConditionId) -> u32 {
    schedule
        .overrides_bps
        .get(condition)
        .copied()
        .unwrap_or(schedule.default_fee_rate_bps)
}

fn build_detail(
    relationship: &Relationship,
    opp: &Opportunity,
    store: &BookStore,
    leg_states: &[gates::LegBookState],
    schedule: &FeeSchedule,
    config_version: &str,
) -> OpportunityDetail {
    let legs = relationship
        .legs
        .iter()
        .zip(&opp.leg_fills)
        .enumerate()
        .map(|(i, (leg, fill))| OpportunityLegDetail {
            token_id: leg.token_id.clone(),
            outcome: leg.outcome.clone(),
            market_slug: leg.market_slug.clone(),
            avg_price: fill.avg_price.raw().round_dp(6).to_string(),
            best_ask: store
                .get(&leg.token_id)
                .and_then(|b| b.best_ask())
                .map(|(p, _)| p.to_string()),
            size: fill.filled_size.to_string(),
            cost: fill.total_cost.to_string(),
            fee: schedule
                .taker_fee(
                    Some(&leg.market_condition_id),
                    fill.avg_price,
                    fill.filled_size,
                )
                .to_string(),
            fee_rate_bps: fee_rate_for(schedule, &leg.market_condition_id),
            book_age_ms: leg_states.get(i).map(|s| s.age_ms).unwrap_or(-1),
        })
        .collect();
    OpportunityDetail {
        config_version: config_version.to_string(),
        relationship_type: relationship_type_name(relationship.kind).to_string(),
        settlement_value_total: opp.settlement_value_total.to_string(),
        total_cost: opp.total_leg_cost.to_string(),
        fees: opp.fees.to_string(),
        slippage_buffer: opp.slippage_buffer.round_dp(6).to_string(),
        safety_buffer: opp.safety_buffer.round_dp(6).to_string(),
        gross_edge: (opp.settlement_value_total - opp.total_leg_cost).to_string(),
        legs,
    }
}

/// Data + strategy gates for one detected opportunity. `Err((stage,
/// reason))` on the first failure.
#[allow(clippy::too_many_arguments)]
fn check_gates(
    relationship: &Relationship,
    opp: &Opportunity,
    real_store: &BookStore,
    eval_store: &BookStore,
    feed_gate: &Result<(), String>,
    feed: &FeedStatus,
    settings: &StrategySettings,
    now: DateTime<Utc>,
) -> Result<Vec<gates::LegBookState>, (&'static str, String)> {
    feed_gate.clone().map_err(|e| ("data", e))?;
    let mut states = Vec::with_capacity(relationship.legs.len());
    for leg in &relationship.legs {
        let state = gates::leg_book_check(
            real_store,
            &leg.token_id,
            feed,
            now,
            settings.max_book_age_ms,
            opp.probe_size,
        )
        .map_err(|e| {
            let stage = if e.contains("minimum order size") {
                "strategy"
            } else {
                "data"
            };
            (stage, e)
        })?;
        states.push(state);
    }
    gates::participation_gate(eval_store, opp, settings.max_participation_pct)
        .map_err(|e| ("strategy", e))?;
    Ok(states)
}

struct LoopState {
    prepared: PreparedRelationships,
    probe_size: Size,
    paper: paper::PaperLiquidity,
    suppressor: RepeatSuppressor,
    /// Level removals observed by the feed since the last batch.
    level_removals: Option<spreadforge_feed::LevelRemovalSink>,
}

impl LoopState {
    /// Relationships touched by `batch`, each once, in first-touched order.
    fn touched<'a>(&'a self, batch: &[FeedEvent]) -> Vec<&'a Relationship> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for ev in batch {
            for rel in self.prepared.index.relationships_for_token(&ev.token_id) {
                if seen.insert(rel.id.as_str()) {
                    out.push(rel);
                }
            }
        }
        out
    }
}

async fn process_batch(state: &mut LoopState, h: &EmbeddedHandles, batch: &[FeedEvent]) {
    let settings = h.strategy.read().unwrap().clone();
    let params = settings.arb_params(&state.prepared.fee_schedule);
    let Some(probe) = settings.effective_probe_size(state.probe_size) else {
        h.stats
            .set_error("max_order_size threshold leaves no size to probe - detection paused");
        return;
    };
    let now = Utc::now();
    let feed_gate = gates::feed_gate(&h.feed_status, now.timestamp_millis());
    let store_guard = h.store.read().await;
    // Drained only once the read guard is held: the feed records removals
    // under the store's write lock, so exactly the removals this snapshot
    // reflects are released - one landing between a drain and the snapshot
    // would otherwise release liquidity this batch is about to consume.
    if let Some(sink) = &state.level_removals {
        let removals: Vec<_> = std::mem::take(&mut *sink.lock().unwrap());
        for (token, side, price) in removals {
            state.paper.release_level(&token, side, price);
        }
    }

    // Cloned (they're small) so `state` can be mutated while iterating.
    let touched: Vec<Relationship> = state.touched(batch).into_iter().cloned().collect();
    for relationship in touched {
        h.stats.evaluations.fetch_add(1, Ordering::Relaxed);

        let tokens: Vec<&TokenId> = relationship.legs.iter().map(|l| &l.token_id).collect();
        let effective = state.paper.effective_store(&store_guard, &tokens);
        let eval_store: &BookStore = effective.as_ref().unwrap_or(&store_guard);

        let Some(opp) = detect_relationship_opportunity(&relationship, eval_store, &params, probe)
        else {
            continue;
        };

        let leg_states = match check_gates(
            &relationship,
            &opp,
            &store_guard,
            eval_store,
            &feed_gate,
            &h.feed_status,
            &settings,
            now,
        ) {
            Ok(states) => states,
            Err((stage, reason)) => {
                if state
                    .suppressor
                    .allow(&relationship.id, format!("R:{stage}:{reason}"))
                {
                    h.stats
                        .opportunities_rejected
                        .fetch_add(1, Ordering::Relaxed);
                    h.bus.publish(Event::OpportunityRejected {
                        relationship_id: relationship.id.clone(),
                        reason,
                        stage: Some(stage.into()),
                        account_id: None,
                        net_edge: Some(opp.net_edge.to_string()),
                        at: now,
                    });
                } else {
                    h.stats
                        .opportunities_suppressed
                        .fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
        };

        let execute = h.execute_enabled.load(Ordering::SeqCst);
        let fingerprint = format!(
            "F:{}:{}:{}:{execute}",
            opp.net_edge.normalize(),
            opp.total_leg_cost.normalize(),
            opp.probe_size
        );
        if !state.suppressor.allow(&relationship.id, fingerprint) {
            h.stats
                .opportunities_suppressed
                .fetch_add(1, Ordering::Relaxed);
            continue;
        }

        h.stats.opportunities_found.fetch_add(1, Ordering::Relaxed);
        h.stats
            .last_opportunity_ms
            .store(now.timestamp_millis(), Ordering::Relaxed);
        let config_version = state.prepared.catalog.config_version.clone();
        let detail = build_detail(
            &relationship,
            &opp,
            eval_store,
            &leg_states,
            &state.prepared.fee_schedule,
            &config_version,
        );
        let opportunity_id = Uuid::new_v4();
        let mut opp_record = OpportunityRecord {
            id: opportunity_id,
            relationship_id: relationship.id.clone(),
            config_version: config_version.clone(),
            detected_at: now,
            probe_size: opp.probe_size.raw(),
            total_leg_cost: opp.total_leg_cost,
            fees: opp.fees,
            slippage_buffer: opp.slippage_buffer,
            safety_buffer: opp.safety_buffer,
            settlement_value_total: opp.settlement_value_total,
            net_edge: opp.net_edge,
            acted_on: false,
        };

        if !execute {
            h.bus.publish(Event::OpportunityFound {
                opportunity_id: opportunity_id.to_string(),
                relationship_id: relationship.id.clone(),
                account_id: None,
                probe_size: opp.probe_size.to_string(),
                net_edge: opp.net_edge.to_string(),
                detail: Some(detail),
                at: now,
            });
            persist(&h.persist, &h.stats, PersistRecord::Opportunity(opp_record));
            continue;
        }

        // Phase 1: route + approve under the registry lock.
        let selection = {
            let mut reg = h.registry.lock().unwrap();
            select_and_approve(&mut reg, &relationship, &opp, now)
        };
        let selected_account = match &selection {
            Ok((id, _)) => Some(*id),
            Err(SelectionError::Risk { account_id, .. }) => Some(*account_id),
            Err(SelectionError::Capacity(_)) => None,
        };
        opp_record.acted_on = selection.is_ok();
        h.bus.publish(Event::OpportunityFound {
            opportunity_id: opportunity_id.to_string(),
            relationship_id: relationship.id.clone(),
            account_id: selected_account,
            probe_size: opp.probe_size.to_string(),
            net_edge: opp.net_edge.to_string(),
            detail: Some(detail),
            at: now,
        });
        persist(&h.persist, &h.stats, PersistRecord::Opportunity(opp_record));

        let (account_id, mut approved) = match selection {
            Ok(v) => v,
            Err(SelectionError::Capacity(reason)) => {
                h.stats
                    .opportunities_rejected
                    .fetch_add(1, Ordering::Relaxed);
                h.bus.publish(Event::OpportunityRejected {
                    relationship_id: relationship.id.clone(),
                    reason,
                    stage: Some("capacity".into()),
                    account_id: None,
                    net_edge: Some(opp.net_edge.to_string()),
                    at: now,
                });
                continue;
            }
            Err(SelectionError::Risk {
                account_id,
                trade_id,
                reason,
            }) => {
                h.stats.trades_rejected.fetch_add(1, Ordering::Relaxed);
                h.bus.publish(Event::RiskCheck {
                    account_id,
                    relationship_id: relationship.id.clone(),
                    passed: false,
                    reason: Some(reason.clone()),
                    at: now,
                });
                h.bus.publish(Event::OpportunityRejected {
                    relationship_id: relationship.id.clone(),
                    reason: reason.clone(),
                    stage: Some("risk".into()),
                    account_id: Some(account_id),
                    net_edge: Some(opp.net_edge.to_string()),
                    at: now,
                });
                persist(
                    &h.persist,
                    &h.stats,
                    PersistRecord::Trade(TradeRecord {
                        trade_id,
                        opportunity_id,
                        account_id,
                        relationship_id: relationship.id.clone(),
                        config_version,
                        final_state: "REJECTED_PRE_TRADE",
                        notional: opp.total_leg_cost,
                        realized_pnl: None,
                        opened_at: now,
                        closed_at: now,
                        fills: vec![],
                    }),
                );
                continue;
            }
        };
        h.bus.publish(Event::RiskCheck {
            account_id,
            relationship_id: relationship.id.clone(),
            passed: true,
            reason: None,
            at: now,
        });

        // Phase 2: legs, no account lock held.
        let outcome = execute_legs(&mut approved, &relationship, &opp, eval_store, &params).await;
        for fill in outcome.fills() {
            state.paper.record(&fill.token_id, fill.side, &fill.levels);
        }
        if !outcome.fills().is_empty() {
            state.suppressor.forget(&relationship.id);
        }

        // Phase 3: settle + book under the registry lock.
        let closed_at = Utc::now();
        {
            let mut reg = h.registry.lock().unwrap();
            match reg.get_mut(&account_id) {
                Some(ctx) => {
                    settle_trade(
                        approved.trade_id,
                        &outcome,
                        &mut ctx.risk_state,
                        &mut ctx.kill_switch,
                        closed_at,
                    );
                    record_outcome(
                        &h.bus,
                        account_id,
                        &mut ctx.balances,
                        &relationship.id,
                        approved.trade_id,
                        &outcome,
                        opp.settlement_value_total,
                        closed_at,
                    );
                }
                None => {
                    // No command removes accounts, so this should be
                    // impossible - but never lose a trade's record over it.
                    tracing::error!(%account_id, trade_id = %approved.trade_id, "account vanished mid-trade; outcome not booked to a ledger");
                    h.stats
                        .set_error(format!("account {account_id} vanished mid-trade"));
                }
            }
        }

        let fees: Decimal = outcome.fills().iter().map(|f| f.fee).sum();
        match &outcome {
            TradeOutcome::Complete { realized_pnl, .. } => {
                h.stats.trades_complete.fetch_add(1, Ordering::Relaxed);
                h.stats.add_trade_result(*realized_pnl, fees);
            }
            TradeOutcome::Unwound { realized_pnl, .. } => {
                h.stats.trades_unwound.fetch_add(1, Ordering::Relaxed);
                h.stats.add_trade_result(*realized_pnl, fees);
            }
            TradeOutcome::UnwindFailed { realized_pnl, .. } => {
                h.stats.trades_unwind_failed.fetch_add(1, Ordering::Relaxed);
                h.stats.add_trade_result(*realized_pnl, fees);
                tracing::error!(%account_id, "kill switch tripped after a failed unwind");
            }
            TradeOutcome::RejectedPreTrade { .. } => {
                h.stats.trades_rejected.fetch_add(1, Ordering::Relaxed);
            }
        }
        h.stats
            .last_trade_ms
            .store(closed_at.timestamp_millis(), Ordering::Relaxed);
        persist(
            &h.persist,
            &h.stats,
            PersistRecord::Trade(TradeRecord {
                trade_id: approved.trade_id,
                opportunity_id,
                account_id,
                relationship_id: relationship.id.clone(),
                config_version,
                final_state: outcome.final_state(),
                notional: opp.total_leg_cost,
                realized_pnl: outcome.realized_pnl(),
                opened_at: approved.opened_at,
                closed_at,
                fills: outcome.fills().to_vec(),
            }),
        );
    }
}

/// The loop `dashboard-bridge` drives (and `run()` wraps). Runs until the
/// feed channel closes; its caller owns its lifetime.
pub async fn run_embedded(config: EmbeddedConfig, h: EmbeddedHandles) -> Result<()> {
    let prepared = match prepare_relationships(
        config.relationships,
        config.probe_size,
        config.default_fee_rate_bps,
    ) {
        Ok(p) => p,
        Err(e) => {
            h.stats.set_error(e.to_string());
            return Err(e);
        }
    };
    run_prepared(
        prepared,
        config.probe_size,
        config.ws_url,
        config.rest_url,
        h,
    )
    .await
}

/// Same as `run_embedded`, for a caller that already prepared (and e.g.
/// published the catalog of) its relationships.
pub async fn run_prepared(
    prepared: PreparedRelationships,
    probe_size: Size,
    ws_url: String,
    rest_url: String,
    h: EmbeddedHandles,
) -> Result<()> {
    let info = prepared.info.clone();
    tracing::info!(
        config_version = %info.config_version,
        tradable = info.tradable,
        executable = info.executable,
        not_executable = info.not_executable,
        invalid = info.invalid,
        tokens = info.tokens_watched,
        markets_with_known_fee_rate = info.markets_with_known_fee_rate,
        "orchestrator starting"
    );
    *h.stats.info.lock().unwrap() = Some(info.clone());
    persist(
        &h.persist,
        &h.stats,
        PersistRecord::ConfigVersion {
            version: info.config_version.clone(),
            generated_at: info.relationships_generated_at,
            relationship_count: info.relationships_in_file,
            tradable_count: info.tradable,
        },
    );

    let level_removals: spreadforge_feed::LevelRemovalSink = Default::default();
    let engine = FeedEngine::new(
        FeedEngineConfig {
            ws_url: normalize_market_ws_url(&ws_url),
            rest_url,
            backoff: Default::default(),
        },
        h.store.clone(),
    )
    .with_event_bus(h.bus.clone())
    .with_status(h.feed_status.clone())
    .with_level_removal_sink(level_removals.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel::<FeedEvent>(4096);
    let feed_tokens = prepared.tokens.clone();
    tokio::spawn(async move {
        engine.run(feed_tokens, tx).await;
    });

    h.stats.running.store(true, Ordering::SeqCst);
    h.stats
        .started_at_ms
        .store(Utc::now().timestamp_millis(), Ordering::Relaxed);
    let mut state = LoopState {
        prepared,
        probe_size,
        paper: paper::PaperLiquidity::new(),
        suppressor: RepeatSuppressor::default(),
        level_removals: Some(level_removals),
    };
    let mut heartbeat = tokio::time::interval(Duration::from_secs(60));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                let s = h.stats.snapshot();
                let f = h.feed_status.snapshot();
                tracing::info!(
                    feed_connected = f.connected,
                    feed_healthy = f.healthy,
                    feed_messages = f.messages_received,
                    feed_events_processed = s.feed_events_processed,
                    opportunities_found = s.opportunities_found,
                    opportunities_rejected = s.opportunities_rejected,
                    trades_complete = s.trades_complete,
                    trades_unwound = s.trades_unwound,
                    trades_unwind_failed = s.trades_unwind_failed,
                    total_realized_pnl = %s.total_realized_pnl,
                    "orchestrator heartbeat"
                );
            }
            maybe_event = rx.recv() => {
                let Some(first) = maybe_event else {
                    h.stats.running.store(false, Ordering::SeqCst);
                    h.stats.set_error("feed engine channel closed unexpectedly");
                    anyhow::bail!("feed engine channel closed unexpectedly");
                };
                let mut batch = vec![first];
                while batch.len() < MAX_BATCH {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                h.stats
                    .feed_events_processed
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
                process_batch(&mut state, &h, &batch).await;
            }
        }
    }
}

/// Standalone configuration (`bin/hotpath`).
pub struct OrchestratorConfig {
    pub relationships: LoadedRelationships,
    pub risk_limits: RiskLimits,
    pub strategy: StrategySettings,
    pub default_fee_rate_bps: u32,
    pub probe_size: Size,
    pub ws_url: String,
    pub rest_url: String,
    /// `false` for MONITOR (detect and report only); `true` for PAPER/SHADOW.
    pub execute_trades: bool,
    /// Simulated capital for the standalone loop's one PAPER account.
    pub paper_capital: Decimal,
}

/// The standalone loop: the same `run_embedded` loop against a private
/// registry holding one synthetic PAPER account. Runs until Ctrl-C.
pub async fn run(config: OrchestratorConfig) -> Result<()> {
    let registry = Arc::new(Mutex::new(AccountRegistry::new()));
    let now = Utc::now();
    registry
        .lock()
        .unwrap()
        .add(AccountContext::new(
            Account {
                id: AccountId::new_v4(),
                label: "standalone-paper".into(),
                mode: AccountMode::Paper,
                enabled: true,
                capital_allocation: config.paper_capital,
                created_at: now,
            },
            config.risk_limits.clone(),
            now,
        ))
        .expect("fresh registry");
    let handles = EmbeddedHandles::new(
        registry.clone(),
        EventBus::default(),
        shared_strategy(config.strategy),
    );
    handles
        .execute_enabled
        .store(config.execute_trades, Ordering::SeqCst);
    let stats = handles.stats.clone();

    let embedded = EmbeddedConfig {
        relationships: config.relationships,
        probe_size: config.probe_size,
        default_fee_rate_bps: config.default_fee_rate_bps,
        ws_url: config.ws_url,
        rest_url: config.rest_url,
    };
    tokio::select! {
        result = run_embedded(embedded, handles) => result,
        _ = tokio::signal::ctrl_c() => {
            let s = stats.snapshot();
            let (cash, equity) = registry
                .lock()
                .unwrap()
                .all()
                .next()
                .map(|c| (c.balances.cash_balance, c.balances.equity()))
                .unwrap_or_default();
            tracing::info!(
                opportunities_found = s.opportunities_found,
                trades_complete = s.trades_complete,
                trades_unwound = s.trades_unwound,
                trades_unwind_failed = s.trades_unwind_failed,
                total_realized_pnl = %s.total_realized_pnl,
                total_fees = %s.total_fees,
                paper_cash = %cash,
                paper_equity = %equity,
                "shutting down"
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
