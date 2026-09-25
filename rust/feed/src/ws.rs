//! Persistent WebSocket client for the Polymarket CLOB market channel.
//!
//! Verified against Polymarket's production market channel (see
//! `docs/polymarket-api-notes.md`): message shapes in `wire.rs` come from
//! real captures, and the `price_change` best-bid/ask consistency check
//! below was validated against a live capture before being relied on.
//!
//! Gap handling: Polymarket's market channel exposes no monotonic sequence
//! number (see docs/polymarket-api-notes.md), so "resync on gap" here means:
//! - REST-snapshot everything on startup and after every disconnect;
//! - REST-snapshot any token whose delta arrives before its book exists
//!   (`UnknownToken`);
//! - REST-snapshot any token whose locally rebuilt best bid/ask disagrees
//!   with the best bid/ask the exchange reports alongside that very delta
//!   (a missed or misapplied update) - the book is dropped rather than
//!   kept if that resync fails, so nothing downstream trades on it;
//! - REST-refresh books that have been quiet for a while (the staleness
//!   watchdog), never overwriting data a WS message delivered meanwhile.
//!
//! Liveness: the client pings every 10s and treats a connection that has
//! produced no frame at all (not even a `PONG`) for `READ_IDLE_TIMEOUT` as
//! dead, rather than waiting forever on a half-open TCP connection. Every
//! state change is reflected in the shared `FeedStatus` (see `status.rs`).

use crate::backoff::{backoff_delay, BackoffConfig};
use crate::convert;
use crate::rest::RestSnapshotClient;
use crate::status::FeedStatus;
use crate::wire::{parse_exchange_ts, MarketEvent};
use futures_util::{SinkExt, StreamExt};
use rand::{rngs::StdRng, SeedableRng};
use rust_decimal::Decimal;
use spreadforge_book::{BookStore, OrderBook};
use spreadforge_common::{FeedTimestamp, Price, TokenId};
use spreadforge_events::EventBus;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tokio::time::interval;
use tokio_tungstenite::tungstenite::Message;

pub const DEFAULT_CLOB_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";
const PING_INTERVAL: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// No frame at all for this long (three missed ping round-trips) means the
/// connection is dead even if the socket hasn't said so.
const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// A session that stayed up at least this long and delivered data counts
/// as "healthy" - the reconnect backoff restarts from its base delay after
/// one, instead of staying pinned at its maximum forever after a few early
/// failures.
const HEALTHY_SESSION: Duration = Duration::from_secs(30);
const STALENESS_MAX_AGE: chrono::Duration = chrono::Duration::seconds(30);
const STALENESS_CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum spacing between two single-token REST resyncs of the same token
/// (desync or unknown-token), so a book that keeps disagreeing with the
/// exchange can't turn every delta into a REST request.
const TOKEN_RESYNC_MIN_INTERVAL: Duration = Duration::from_secs(2);
/// `BookUpdate` bus events are coalesced per token and flushed at this
/// cadence: at most ~4 events/token/s regardless of how busy the market
/// is, and the latest state is always the one published (trailing edge).
const BOOK_UPDATE_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedEventKind {
    Snapshot,
    LevelUpdate,
    LastTrade,
    TickSizeChange,
}

#[derive(Debug, Clone)]
pub struct FeedEvent {
    pub token_id: TokenId,
    pub received_at: FeedTimestamp,
    pub kind: FeedEventKind,
}

pub struct FeedEngineConfig {
    pub ws_url: String,
    pub rest_url: String,
    pub backoff: BackoffConfig,
}

impl Default for FeedEngineConfig {
    fn default() -> Self {
        Self {
            ws_url: DEFAULT_CLOB_WS_URL.to_string(),
            rest_url: crate::rest::DEFAULT_CLOB_REST_URL.to_string(),
            backoff: BackoffConfig::default(),
        }
    }
}

#[derive(Debug, Default)]
struct TokenSync {
    /// Exchange timestamp of the last full snapshot applied for this token
    /// (WS `book` or REST). Deltas stamped earlier than this are already
    /// reflected in it and must not be re-applied on top.
    snapshot_exchange_ts: Option<i64>,
    last_single_resync: Option<Instant>,
}

/// How a single WS session ended - used to decide whether the reconnect
/// backoff should restart from its base delay.
struct SessionOutcome {
    messages: u64,
    error: Option<String>,
}

pub struct FeedEngine {
    cfg: FeedEngineConfig,
    rest: RestSnapshotClient,
    store: Arc<RwLock<BookStore>>,
    /// Optional publish target for `spreadforge_events::Event::BookUpdate`.
    /// Purely additive observability - absent (`None`) by default, and
    /// nothing in the feed/resync/reconnect logic reads or branches on it.
    event_bus: Option<EventBus>,
    status: Arc<FeedStatus>,
    sync: Mutex<HashMap<TokenId, TokenSync>>,
    pending_book_updates: Arc<Mutex<HashSet<TokenId>>>,
    level_removals: Option<LevelRemovalSink>,
}

/// Every price level a `price_change` removed (size 0), in arrival order,
/// for a consumer that must observe removals as they happen rather than
/// infer them from the book's state later - a level removed and re-posted
/// between two reads is otherwise invisible. The consumer drains it.
pub type LevelRemovalSink = Arc<Mutex<Vec<(TokenId, spreadforge_book::BookSide, Price)>>>;

/// Upper bound on undrained removals kept, so a sink nobody drains can't
/// grow without limit.
const MAX_PENDING_REMOVALS: usize = 100_000;

impl FeedEngine {
    pub fn new(cfg: FeedEngineConfig, store: Arc<RwLock<BookStore>>) -> Self {
        let rest = RestSnapshotClient::new(cfg.rest_url.clone());
        Self {
            cfg,
            rest,
            store,
            event_bus: None,
            status: Arc::new(FeedStatus::new()),
            sync: Mutex::new(HashMap::new()),
            pending_book_updates: Arc::new(Mutex::new(HashSet::new())),
            level_removals: None,
        }
    }

    pub fn with_level_removal_sink(mut self, sink: LevelRemovalSink) -> Self {
        self.level_removals = Some(sink);
        self
    }

    pub fn with_event_bus(mut self, bus: EventBus) -> Self {
        self.event_bus = Some(bus);
        self
    }

    /// Share an externally owned status handle (e.g. one `dashboard-bridge`
    /// reports on `GET /state`) instead of the engine's private one.
    pub fn with_status(mut self, status: Arc<FeedStatus>) -> Self {
        self.status = status;
        self
    }

    pub fn store(&self) -> Arc<RwLock<BookStore>> {
        self.store.clone()
    }

    pub fn status(&self) -> Arc<FeedStatus> {
        self.status.clone()
    }

    /// Immediate (uncoalesced) publish - the hot path uses
    /// `queue_book_update` instead; kept for tests that assert on the
    /// event shape directly.
    #[cfg(test)]
    async fn publish_book_update(&self, token_id: &TokenId, received_at: FeedTimestamp) {
        let Some(bus) = &self.event_bus else { return };
        let store = self.store.read().await;
        let Some(book) = store.get(token_id) else {
            return;
        };
        bus.publish(book_update_event(book, received_at));
    }

    /// Hot-path side of `BookUpdate` publishing: just marks the token dirty
    /// for the flusher task (`spawn_book_update_flusher`).
    fn queue_book_update(&self, token_id: &TokenId) {
        if self.event_bus.is_some() {
            self.pending_book_updates
                .lock()
                .unwrap()
                .insert(token_id.clone());
        }
    }

    fn spawn_book_update_flusher(&self) {
        let Some(bus) = self.event_bus.clone() else {
            return;
        };
        let pending = self.pending_book_updates.clone();
        let store = self.store.clone();
        tokio::spawn(async move {
            let mut ticker = interval(BOOK_UPDATE_FLUSH_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let tokens: Vec<TokenId> = pending.lock().unwrap().drain().collect();
                if tokens.is_empty() {
                    continue;
                }
                let store = store.read().await;
                for token in tokens {
                    if let Some(book) = store.get(&token) {
                        bus.publish(book_update_event(book, book.last_update));
                    }
                }
            }
        });
    }

    fn snapshot_ts(&self, token: &TokenId) -> Option<i64> {
        self.sync
            .lock()
            .unwrap()
            .get(token)
            .and_then(|s| s.snapshot_exchange_ts)
    }

    fn record_snapshot_ts(&self, token: &TokenId, ts: Option<i64>) {
        let mut sync = self.sync.lock().unwrap();
        let entry = sync.entry(token.clone()).or_default();
        // A snapshot without an exchange timestamp can't be ordered against
        // deltas - clear the filter rather than keep an older one.
        entry.snapshot_exchange_ts = ts;
    }

    /// True (and records the attempt) if a single-token REST resync for
    /// `token` is allowed right now under `TOKEN_RESYNC_MIN_INTERVAL`.
    fn claim_single_resync(&self, token: &TokenId) -> bool {
        let mut sync = self.sync.lock().unwrap();
        let entry = sync.entry(token.clone()).or_default();
        let allowed = entry
            .last_single_resync
            .map(|t| t.elapsed() >= TOKEN_RESYNC_MIN_INTERVAL)
            .unwrap_or(true);
        if allowed {
            entry.last_single_resync = Some(Instant::now());
        }
        allowed
    }

    /// Bootstraps every token via REST, then runs the WS loop forever,
    /// reconnecting with backoff and always re-snapshotting on reconnect.
    /// Transient WS/REST failures are retried internally, logged, and
    /// reflected in `status()`.
    pub async fn run(
        &self,
        token_ids: Vec<TokenId>,
        event_tx: tokio::sync::mpsc::Sender<FeedEvent>,
    ) {
        self.status.set_subscribed_tokens(token_ids.len());
        self.resync_all(&token_ids).await;
        self.spawn_staleness_watchdog(token_ids.clone());
        self.spawn_book_update_flusher();

        let mut attempt: u32 = 0;
        // StdRng, not ThreadRng: ThreadRng is !Send (thread-local Rc
        // internally), and this rng is held across .await points in the
        // loop below, so the whole `run` future must be Send for callers
        // that tokio::spawn it onto a multi-threaded runtime.
        let mut rng = StdRng::from_entropy();
        loop {
            let started = Instant::now();
            let outcome = self.connect_and_stream(&token_ids, &event_tx).await;
            match &outcome.error {
                None => tracing::warn!("market WS stream ended cleanly; reconnecting"),
                Some(e) => tracing::error!(error = %e, "market WS stream failed; reconnecting"),
            }
            self.status.mark_disconnected(outcome.error.clone());
            self.status.mark_reconnect();

            if outcome.messages > 0 && started.elapsed() >= HEALTHY_SESSION {
                attempt = 0;
            }

            // Any disconnect means we may have missed deltas - resync before resuming.
            self.resync_all(&token_ids).await;

            let delay = backoff_delay(&self.cfg.backoff, attempt, &mut rng);
            attempt = attempt.saturating_add(1);
            tokio::time::sleep(delay).await;
        }
    }

    async fn resync_all(&self, token_ids: &[TokenId]) {
        if token_ids.is_empty() {
            return;
        }
        match self.rest.get_books(token_ids).await {
            Ok(summaries) => {
                let now = FeedTimestamp::now();
                let mut applied = Vec::with_capacity(summaries.len());
                {
                    let mut store = self.store.write().await;
                    for summary in &summaries {
                        match apply_snapshot_summary(&mut store, summary, now) {
                            Ok(()) => applied.push((
                                TokenId::from(summary.asset_id.clone()),
                                parse_exchange_ts(summary.timestamp.as_deref()),
                            )),
                            Err(e) => {
                                self.status.mark_parse_error();
                                tracing::warn!(error = %e, asset_id = %summary.asset_id, "failed to apply resync snapshot");
                            }
                        }
                    }
                }
                for (token, ts) in &applied {
                    self.record_snapshot_ts(token, *ts);
                    self.queue_book_update(token);
                }
                let returned: HashSet<&str> =
                    summaries.iter().map(|s| s.asset_id.as_str()).collect();
                let missing = token_ids
                    .iter()
                    .filter(|t| !returned.contains(t.as_str()))
                    .count();
                if missing > 0 {
                    tracing::warn!(
                        missing,
                        "REST batch resync returned no book for some tokens"
                    );
                }
                self.status.mark_resync_ok();
            }
            Err(e) => {
                self.status
                    .mark_resync_failure(format!("batch resync: {e}"));
                tracing::error!(error = %e, "batch resync failed");
            }
        }
    }

    /// Single-token REST resync. On failure the token's book is removed
    /// from the store when `drop_on_failure` is set (it was just found to be
    /// inconsistent - better no book than a wrong one), so the next delta
    /// for it re-enters the `UnknownToken` path.
    async fn resync_one(&self, token: &TokenId, drop_on_failure: bool) {
        match self.rest.get_book(token).await {
            Ok(summary) => {
                let applied = {
                    let mut store = self.store.write().await;
                    apply_snapshot_summary(&mut store, &summary, FeedTimestamp::now())
                };
                match applied {
                    Ok(()) => {
                        self.record_snapshot_ts(
                            token,
                            parse_exchange_ts(summary.timestamp.as_deref()),
                        );
                        self.status.mark_resync_ok();
                        self.queue_book_update(token);
                    }
                    Err(e) => {
                        self.status.mark_parse_error();
                        self.status
                            .mark_resync_failure(format!("resync {token}: invalid snapshot: {e}"));
                        if drop_on_failure {
                            self.store.write().await.remove(token);
                        }
                    }
                }
            }
            Err(e) => {
                self.status
                    .mark_resync_failure(format!("resync {token}: {e}"));
                if drop_on_failure {
                    self.store.write().await.remove(token);
                    self.queue_book_update(token);
                }
            }
        }
    }

    fn spawn_staleness_watchdog(&self, token_ids: Vec<TokenId>) {
        let store = self.store.clone();
        let status = self.status.clone();
        let pending = self.pending_book_updates.clone();
        let publish = self.event_bus.is_some();
        let rest = RestSnapshotClient::new(self.cfg.rest_url.clone());
        let watched: HashSet<TokenId> = token_ids.into_iter().collect();
        tokio::spawn(async move {
            let mut ticker = interval(STALENESS_CHECK_INTERVAL);
            loop {
                ticker.tick().await;
                // Remember each stale book's local sequence number so a REST
                // response that lands *after* a newer WS message for the same
                // token is discarded instead of overwriting it.
                let stale: Vec<(TokenId, u64)> = {
                    let store = store.read().await;
                    store
                        .stale_tokens(FeedTimestamp::now(), STALENESS_MAX_AGE)
                        .into_iter()
                        .filter(|t| watched.contains(t))
                        .filter_map(|t| store.get(&t).map(|b| (t, b.local_seq)))
                        .collect()
                };
                if stale.is_empty() {
                    continue;
                }
                tracing::debug!(
                    count = stale.len(),
                    "quiet books detected; refreshing via REST"
                );
                let tokens: Vec<TokenId> = stale.iter().map(|(t, _)| t.clone()).collect();
                match rest.get_books(&tokens).await {
                    Ok(summaries) => {
                        let seq_at_request: HashMap<TokenId, u64> = stale.into_iter().collect();
                        let now = FeedTimestamp::now();
                        let mut refreshed = Vec::new();
                        {
                            let mut store = store.write().await;
                            for summary in summaries {
                                let token = TokenId::from(summary.asset_id.clone());
                                let unchanged =
                                    match (store.get(&token), seq_at_request.get(&token)) {
                                        (Some(book), Some(seq)) => book.local_seq == *seq,
                                        _ => false,
                                    };
                                if !unchanged {
                                    continue;
                                }
                                if apply_snapshot_summary(&mut store, &summary, now).is_ok() {
                                    refreshed.push(token);
                                }
                            }
                        }
                        status.mark_resync_ok();
                        if publish {
                            pending.lock().unwrap().extend(refreshed);
                        }
                    }
                    Err(e) => {
                        status.mark_resync_failure(format!("staleness refresh: {e}"));
                    }
                }
            }
        });
    }

    async fn connect_and_stream(
        &self,
        token_ids: &[TokenId],
        event_tx: &tokio::sync::mpsc::Sender<FeedEvent>,
    ) -> SessionOutcome {
        let mut outcome = SessionOutcome {
            messages: 0,
            error: None,
        };
        let connected = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async(&self.cfg.ws_url),
        )
        .await;
        let ws_stream = match connected {
            Ok(Ok((ws, _resp))) => ws,
            Ok(Err(e)) => {
                outcome.error = Some(format!("connect: {e}"));
                return outcome;
            }
            Err(_) => {
                outcome.error = Some(format!("connect: timed out after {CONNECT_TIMEOUT:?}"));
                return outcome;
            }
        };
        let (mut write, mut read) = ws_stream.split();

        let subscribe = serde_json::json!({
            "assets_ids": token_ids.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
            "type": "market",
        });
        match tokio::time::timeout(
            WRITE_TIMEOUT,
            write.send(Message::Text(subscribe.to_string())),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                outcome.error = Some(format!("subscribe: {e}"));
                return outcome;
            }
            Err(_) => {
                outcome.error = Some("subscribe: write timed out".into());
                return outcome;
            }
        }
        self.status.mark_connected();
        tracing::info!(
            tokens = token_ids.len(),
            "market WS connected and subscribed"
        );

        let mut ping_ticker = interval(PING_INTERVAL);
        let mut last_frame = Instant::now();
        loop {
            tokio::select! {
                _ = ping_ticker.tick() => {
                    if last_frame.elapsed() > READ_IDLE_TIMEOUT {
                        outcome.error = Some(format!(
                            "no frame from exchange for {}s - connection presumed dead",
                            last_frame.elapsed().as_secs()
                        ));
                        return outcome;
                    }
                    match tokio::time::timeout(WRITE_TIMEOUT, write.send(Message::Text("PING".into()))).await {
                        Ok(Ok(())) => {}
                        _ => {
                            outcome.error = Some("ping failed".into());
                            return outcome;
                        }
                    }
                }
                msg = read.next() => {
                    let received_at = FeedTimestamp::now();
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            last_frame = Instant::now();
                            outcome.messages += 1;
                            self.status.mark_message();
                            self.handle_text_message(&text, received_at, event_tx).await;
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            last_frame = Instant::now();
                            self.status.mark_message();
                            let _ = write.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(_))) | None => {
                            return outcome;
                        }
                        Some(Err(e)) => {
                            outcome.error = Some(format!("read: {e}"));
                            return outcome;
                        }
                        Some(Ok(_)) => {
                            last_frame = Instant::now();
                            self.status.mark_message();
                        }
                    }
                }
            }
        }
    }

    async fn handle_text_message(
        &self,
        text: &str,
        received_at: FeedTimestamp,
        event_tx: &tokio::sync::mpsc::Sender<FeedEvent>,
    ) {
        if text == "PONG" {
            return;
        }
        let events = match try_parse_message_envelope(text) {
            Ok(events) => events,
            Err(e) => {
                self.status.mark_parse_error();
                tracing::warn!(error = %e, raw = %truncate(text, 512), "failed to parse market event");
                return;
            }
        };
        for event in events {
            self.apply_market_event(event, received_at, event_tx).await;
        }
    }

    async fn apply_market_event(
        &self,
        event: MarketEvent,
        received_at: FeedTimestamp,
        event_tx: &tokio::sync::mpsc::Sender<FeedEvent>,
    ) {
        match event {
            MarketEvent::Book(b) => {
                let token_id = TokenId::from(b.asset_id.clone());
                let exchange_ts = parse_exchange_ts(b.timestamp.as_deref());
                let applied = {
                    let mut store = self.store.write().await;
                    apply_book_event(&mut store, &b, received_at)
                };
                if let Err(e) = applied {
                    self.status.mark_parse_error();
                    tracing::warn!(error = %e, asset_id = %b.asset_id, "failed to apply book event");
                    return;
                }
                self.record_snapshot_ts(&token_id, exchange_ts);
                self.status.mark_market_data(exchange_ts);
                self.queue_book_update(&token_id);
                let _ = event_tx
                    .send(FeedEvent {
                        token_id,
                        received_at,
                        kind: FeedEventKind::Snapshot,
                    })
                    .await;
            }
            MarketEvent::PriceChange(p) => {
                let msg_ts = parse_exchange_ts(p.timestamp.as_deref());
                let mut touched: Vec<TokenId> = Vec::new();
                let mut unknown: Vec<TokenId> = Vec::new();
                // Per token, whether the book agreed with the exchange's
                // reported best bid/ask after the *last* item for it.
                let mut consistent_after: HashMap<TokenId, bool> = HashMap::new();
                {
                    let mut store = self.store.write().await;
                    for item in &p.price_changes {
                        let (price, size, side) = match (
                            convert::parse_price(&item.price),
                            convert::parse_size(&item.size),
                            convert::parse_book_side(&item.side),
                        ) {
                            (Ok(p), Ok(s), Ok(side)) => (p, s, side),
                            _ => {
                                self.status.mark_parse_error();
                                tracing::warn!(asset_id = %item.asset_id, "failed to parse price_change item");
                                continue;
                            }
                        };
                        let token_id = TokenId::from(item.asset_id.clone());
                        if let (Some(ts), Some(snap)) = (msg_ts, self.snapshot_ts(&token_id)) {
                            if ts < snap {
                                // Already reflected in a newer snapshot.
                                continue;
                            }
                        }
                        let outcome = store.apply_level_update(
                            &token_id,
                            side,
                            price,
                            size,
                            item.hash.clone(),
                            received_at,
                        );
                        match outcome {
                            spreadforge_book::ApplyOutcome::UnknownToken => {
                                if !unknown.contains(&token_id) {
                                    unknown.push(token_id.clone());
                                }
                            }
                            spreadforge_book::ApplyOutcome::Applied => {
                                if size.is_zero() {
                                    if let Some(sink) = &self.level_removals {
                                        let mut removals = sink.lock().unwrap();
                                        if removals.len() < MAX_PENDING_REMOVALS {
                                            removals.push((token_id.clone(), side, price));
                                        }
                                    }
                                }
                                let book = store.get(&token_id).expect("just applied");
                                consistent_after.insert(
                                    token_id.clone(),
                                    book_matches_reported_top(
                                        book,
                                        item.best_bid.as_deref(),
                                        item.best_ask.as_deref(),
                                    ),
                                );
                            }
                        }
                        if !touched.contains(&token_id) {
                            touched.push(token_id);
                        }
                    }
                }
                self.status.mark_market_data(msg_ts);

                for token in &unknown {
                    if self.claim_single_resync(token) {
                        tracing::info!(asset_id = %token, "unknown token in price_change; fetching snapshot");
                        self.resync_one(token, false).await;
                    }
                }
                for (token, consistent) in &consistent_after {
                    if *consistent {
                        continue;
                    }
                    self.status.mark_desync();
                    tracing::warn!(
                        asset_id = %token,
                        "local book disagrees with exchange-reported best bid/ask; resyncing"
                    );
                    if self.claim_single_resync(token) {
                        self.resync_one(token, true).await;
                    } else {
                        // Resynced too recently to try again - drop the book
                        // rather than keep one known to be wrong.
                        self.store.write().await.remove(token);
                    }
                }

                for token_id in touched {
                    self.queue_book_update(&token_id);
                    let _ = event_tx
                        .send(FeedEvent {
                            token_id,
                            received_at,
                            kind: FeedEventKind::LevelUpdate,
                        })
                        .await;
                }
            }
            MarketEvent::LastTradePrice(t) => {
                let _ = event_tx
                    .send(FeedEvent {
                        token_id: TokenId::from(t.asset_id),
                        received_at,
                        kind: FeedEventKind::LastTrade,
                    })
                    .await;
            }
            MarketEvent::TickSizeChange(t) => {
                let _ = event_tx
                    .send(FeedEvent {
                        token_id: TokenId::from(t.asset_id),
                        received_at,
                        kind: FeedEventKind::TickSizeChange,
                    })
                    .await;
            }
            MarketEvent::Unknown => {}
        }
    }
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn book_update_event(book: &OrderBook, at: FeedTimestamp) -> spreadforge_events::Event {
    let best_bid = book.best_bid();
    let best_ask = book.best_ask();
    spreadforge_events::Event::BookUpdate {
        token_id: book.token_id.clone(),
        best_bid: best_bid.map(|(p, _)| p.to_string()),
        best_ask: best_ask.map(|(p, _)| p.to_string()),
        best_bid_size: best_bid.map(|(_, s)| s.to_string()),
        best_ask_size: best_ask.map(|(_, s)| s.to_string()),
        at: at.inner(),
    }
}

/// Whether `book`'s best bid/ask match what the exchange reported alongside
/// the delta just applied. An absent/unparseable report can't be checked
/// and counts as consistent; an empty local side matches the exchange's
/// empty-side sentinel (`"0"` for bids, `"1"` for asks - see
/// `wire::PriceChangeItem`).
pub fn book_matches_reported_top(
    book: &OrderBook,
    reported_bid: Option<&str>,
    reported_ask: Option<&str>,
) -> bool {
    side_matches(book.best_bid().map(|(p, _)| p), reported_bid, Decimal::ZERO)
        && side_matches(book.best_ask().map(|(p, _)| p), reported_ask, Decimal::ONE)
}

fn side_matches(local: Option<Price>, reported: Option<&str>, empty_sentinel: Decimal) -> bool {
    let Some(reported) = reported.and_then(|r| Decimal::from_str(r.trim()).ok()) else {
        return true;
    };
    match local {
        Some(p) => p.raw() == reported,
        None => reported == empty_sentinel,
    }
}

/// The market channel sends either a single JSON object or (observed on
/// some initial-snapshot payloads) a JSON array of objects. Try array
/// first, fall back to a single object.
pub fn try_parse_message_envelope(text: &str) -> Result<Vec<MarketEvent>, serde_json::Error> {
    if let Ok(events) = serde_json::from_str::<Vec<MarketEvent>>(text) {
        return Ok(events);
    }
    serde_json::from_str::<MarketEvent>(text).map(|event| vec![event])
}

/// Lenient form of `try_parse_message_envelope`: drops anything that parses
/// as neither shape (logging it) rather than crashing the feed loop.
pub fn parse_message_envelope(text: &str) -> Vec<MarketEvent> {
    match try_parse_message_envelope(text) {
        Ok(events) => events,
        Err(e) => {
            tracing::warn!(error = %e, raw = %truncate(text, 512), "failed to parse market event");
            vec![]
        }
    }
}

pub fn apply_book_event(
    store: &mut BookStore,
    b: &crate::wire::BookEvent,
    received_at: FeedTimestamp,
) -> spreadforge_common::Result<()> {
    let bids = convert::parse_levels(&b.bids)?;
    let asks = convert::parse_levels(&b.asks)?;
    let tick_size = b
        .tick_size
        .as_deref()
        .map(convert::parse_price)
        .transpose()?
        .unwrap_or(spreadforge_common::Price::new_unchecked(
            rust_decimal::Decimal::new(1, 2),
        ));
    let min_order_size = b
        .min_order_size
        .as_deref()
        .map(convert::parse_size)
        .transpose()?
        .unwrap_or(spreadforge_common::Size::zero());
    store.apply_snapshot(
        TokenId::from(b.asset_id.clone()),
        tick_size,
        min_order_size,
        b.neg_risk,
        bids,
        asks,
        b.hash.clone(),
        received_at,
    );
    Ok(())
}

pub fn apply_snapshot_summary(
    store: &mut BookStore,
    summary: &crate::wire::OrderBookSummary,
    received_at: FeedTimestamp,
) -> spreadforge_common::Result<()> {
    let parsed = convert::parse_snapshot(summary)?;
    store.apply_snapshot(
        TokenId::from(summary.asset_id.clone()),
        parsed.tick_size,
        parsed.min_order_size,
        parsed.neg_risk,
        parsed.bids,
        parsed.asks,
        parsed.hash,
        received_at,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_parses_single_object() {
        let text = r#"{"event_type": "last_trade_price", "asset_id": "1", "price": "0.5", "size": "1", "side": "BUY"}"#;
        let events = parse_message_envelope(text);
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn envelope_parses_array() {
        let text = r#"[
            {"event_type": "last_trade_price", "asset_id": "1", "price": "0.5", "size": "1", "side": "BUY"},
            {"event_type": "last_trade_price", "asset_id": "2", "price": "0.5", "size": "1", "side": "BUY"}
        ]"#;
        let events = parse_message_envelope(text);
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn envelope_gracefully_drops_garbage() {
        let events = parse_message_envelope("not json at all");
        assert!(events.is_empty());
    }

    #[test]
    fn envelope_ignores_pong_like_text_via_caller() {
        // PONG isn't valid JSON, so the envelope parser drops it; the
        // caller (handle_text_message) special-cases it before parsing.
        assert!(parse_message_envelope("PONG").is_empty());
    }

    fn book_with(bid: Option<&str>, ask: Option<&str>) -> OrderBook {
        use spreadforge_common::Size;
        let mut store = BookStore::new();
        let lvl = |p: &str| {
            (
                Price::new(Decimal::from_str(p).unwrap()).unwrap(),
                Size::new(Decimal::from(10)).unwrap(),
            )
        };
        store.apply_snapshot(
            TokenId::from("t"),
            Price::new(Decimal::new(1, 2)).unwrap(),
            Size::zero(),
            false,
            bid.map(lvl).into_iter().collect::<Vec<_>>(),
            ask.map(lvl).into_iter().collect::<Vec<_>>(),
            None,
            FeedTimestamp::now(),
        );
        store.get(&TokenId::from("t")).unwrap().clone()
    }

    #[test]
    fn reported_top_of_book_matches_numerically_regardless_of_scale() {
        let book = book_with(Some("0.40"), Some("0.45"));
        assert!(book_matches_reported_top(&book, Some("0.4"), Some("0.450")));
        assert!(!book_matches_reported_top(
            &book,
            Some("0.41"),
            Some("0.45")
        ));
        assert!(!book_matches_reported_top(
            &book,
            Some("0.40"),
            Some("0.46")
        ));
    }

    #[test]
    fn empty_sides_match_the_exchange_sentinels_verified_live() {
        // Live capture: an empty ask side is reported as "1", an empty bid
        // side as "0".
        let no_asks = book_with(Some("0.999"), None);
        assert!(book_matches_reported_top(
            &no_asks,
            Some("0.999"),
            Some("1")
        ));
        let no_bids = book_with(None, Some("0.001"));
        assert!(book_matches_reported_top(
            &no_bids,
            Some("0"),
            Some("0.001")
        ));
        // ...but a local empty side against a real reported price is a desync.
        assert!(!book_matches_reported_top(
            &no_asks,
            Some("0.999"),
            Some("0.5")
        ));
    }

    #[test]
    fn unreported_or_unparseable_top_of_book_cannot_be_checked_and_passes() {
        let book = book_with(Some("0.40"), Some("0.45"));
        assert!(book_matches_reported_top(&book, None, None));
        assert!(book_matches_reported_top(&book, Some("n/a"), None));
    }

    #[test]
    fn strict_envelope_parse_reports_errors_instead_of_hiding_them() {
        assert!(try_parse_message_envelope("not json").is_err());
        assert_eq!(
            try_parse_message_envelope(r#"{"event_type":"something_new"}"#)
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn publish_book_update_is_a_silent_no_op_without_a_configured_bus() {
        let store = Arc::new(RwLock::new(BookStore::new()));
        let engine = FeedEngine::new(FeedEngineConfig::default(), store);
        // No bus configured - must not panic, must simply do nothing.
        engine
            .publish_book_update(&TokenId::from("tok"), FeedTimestamp::now())
            .await;
    }

    #[tokio::test]
    async fn publish_book_update_emits_best_bid_ask_when_a_bus_is_configured() {
        use rust_decimal_macros::dec;
        use spreadforge_common::{Price, Size};

        let store = Arc::new(RwLock::new(BookStore::new()));
        {
            let mut s = store.write().await;
            s.apply_snapshot(
                TokenId::from("tok"),
                Price::new(dec!(0.01)).unwrap(),
                Size::new(dec!(1)).unwrap(),
                false,
                vec![(
                    Price::new(dec!(0.40)).unwrap(),
                    Size::new(dec!(10)).unwrap(),
                )],
                vec![(
                    Price::new(dec!(0.45)).unwrap(),
                    Size::new(dec!(10)).unwrap(),
                )],
                None,
                FeedTimestamp::now(),
            );
        }

        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let engine = FeedEngine::new(FeedEngineConfig::default(), store).with_event_bus(bus);

        engine
            .publish_book_update(&TokenId::from("tok"), FeedTimestamp::now())
            .await;

        match rx.try_recv().unwrap() {
            spreadforge_events::Event::BookUpdate {
                token_id,
                best_bid,
                best_ask,
                ..
            } => {
                assert_eq!(token_id, TokenId::from("tok"));
                assert_eq!(best_bid.as_deref(), Some("0.40"));
                assert_eq!(best_ask.as_deref(), Some("0.45"));
            }
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[tokio::test]
    async fn publish_book_update_is_a_no_op_for_a_token_with_no_book_yet() {
        let store = Arc::new(RwLock::new(BookStore::new()));
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let engine = FeedEngine::new(FeedEngineConfig::default(), store).with_event_bus(bus);

        engine
            .publish_book_update(&TokenId::from("never-snapshotted"), FeedTimestamp::now())
            .await;
        assert!(rx.try_recv().is_err());
    }
}
