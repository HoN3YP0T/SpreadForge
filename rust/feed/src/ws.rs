//! Persistent WebSocket client for the Polymarket CLOB market channel.
//!
//! Not live-tested against Polymarket's production WS in this session (no
//! outbound WS connectivity was exercised) - the pure parsing/conversion
//! logic this module calls into (wire.rs, convert.rs) is fully unit
//! tested; this module's connect/reconnect/subscribe loop should be
//! exercised against a recorded capture in Phase 11's replay tests before
//! being trusted against real traffic.
//!
//! Gap handling: Polymarket's market channel exposes no monotonic sequence
//! number (see docs/polymarket-api-notes.md), so "resync on gap" here means:
//! always REST-snapshot on initial connect and on every reconnect, and
//! REST-snapshot any individual token whose book hasn't been bootstrapped
//! yet (an `UnknownToken` outcome from `BookStore::apply_level_update`), or
//! that the staleness watchdog flags as stalled.

use crate::backoff::{backoff_delay, BackoffConfig};
use crate::convert;
use crate::rest::RestSnapshotClient;
use crate::wire::MarketEvent;
use futures_util::{SinkExt, StreamExt};
use rand::{rngs::StdRng, SeedableRng};
use spreadforge_book::BookStore;
use spreadforge_common::{FeedTimestamp, TokenId};
use spreadforge_events::EventBus;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time::interval;
use tokio_tungstenite::tungstenite::Message;

pub const DEFAULT_CLOB_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";
const PING_INTERVAL: Duration = Duration::from_secs(10);
const STALENESS_MAX_AGE: chrono::Duration = chrono::Duration::seconds(30);
const STALENESS_CHECK_INTERVAL: Duration = Duration::from_secs(5);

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

pub struct FeedEngine {
    cfg: FeedEngineConfig,
    rest: RestSnapshotClient,
    store: Arc<RwLock<BookStore>>,
    /// Optional publish target for `spreadforge_events::Event::BookUpdate`.
    /// Purely additive observability - absent (`None`) by default, and
    /// nothing in the feed/resync/reconnect logic above reads or branches
    /// on it, so wiring a bus in never changes what the engine does, only
    /// what it also reports.
    event_bus: Option<EventBus>,
}

impl FeedEngine {
    pub fn new(cfg: FeedEngineConfig, store: Arc<RwLock<BookStore>>) -> Self {
        let rest = RestSnapshotClient::new(cfg.rest_url.clone());
        Self {
            cfg,
            rest,
            store,
            event_bus: None,
        }
    }

    pub fn with_event_bus(mut self, bus: EventBus) -> Self {
        self.event_bus = Some(bus);
        self
    }

    pub fn store(&self) -> Arc<RwLock<BookStore>> {
        self.store.clone()
    }

    async fn publish_book_update(&self, token_id: &TokenId, received_at: FeedTimestamp) {
        let Some(bus) = &self.event_bus else { return };
        let store = self.store.read().await;
        let Some(book) = store.get(token_id) else {
            return;
        };
        bus.publish(spreadforge_events::Event::BookUpdate {
            token_id: token_id.clone(),
            best_bid: book.best_bid().map(|(p, _)| p.to_string()),
            best_ask: book.best_ask().map(|(p, _)| p.to_string()),
            at: received_at.inner(),
        });
    }

    /// Bootstraps every token via REST, then runs the WS loop forever,
    /// reconnecting with backoff and always re-snapshotting on reconnect.
    /// Returns only on an unrecoverable setup error; transient WS/REST
    /// failures are retried internally and logged.
    pub async fn run(
        &self,
        token_ids: Vec<TokenId>,
        event_tx: tokio::sync::mpsc::Sender<FeedEvent>,
    ) {
        self.resync_all(&token_ids).await;
        self.spawn_staleness_watchdog(token_ids.clone());

        let mut attempt: u32 = 0;
        // StdRng, not ThreadRng: ThreadRng is !Send (thread-local Rc
        // internally), and this rng is held across .await points in the
        // loop below, so the whole `run` future must be Send for callers
        // that tokio::spawn it onto a multi-threaded runtime.
        let mut rng = StdRng::from_entropy();
        loop {
            match self.connect_and_stream(&token_ids, &event_tx).await {
                Ok(()) => {
                    tracing::warn!("market WS stream ended cleanly; reconnecting");
                }
                Err(e) => {
                    tracing::error!(error = %e, "market WS stream failed; reconnecting");
                }
            }
            // Any disconnect means we may have missed deltas - resync before resuming.
            self.resync_all(&token_ids).await;

            let delay = backoff_delay(&self.cfg.backoff, attempt, &mut rng);
            attempt = attempt.saturating_add(1);
            tokio::time::sleep(delay).await;
        }
    }

    async fn resync_all(&self, token_ids: &[TokenId]) {
        match self.rest.get_books(token_ids).await {
            Ok(summaries) => {
                let mut store = self.store.write().await;
                let now = FeedTimestamp::now();
                for summary in summaries {
                    if let Err(e) = apply_snapshot_summary(&mut store, &summary, now) {
                        tracing::warn!(error = %e, asset_id = %summary.asset_id, "failed to apply resync snapshot");
                    }
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "batch resync failed");
            }
        }
    }

    fn spawn_staleness_watchdog(&self, token_ids: Vec<TokenId>) {
        let store = self.store.clone();
        let rest = RestSnapshotClient::new(self.cfg.rest_url.clone());
        tokio::spawn(async move {
            let mut ticker = interval(STALENESS_CHECK_INTERVAL);
            loop {
                ticker.tick().await;
                let stale = {
                    let store = store.read().await;
                    store.stale_tokens(FeedTimestamp::now(), STALENESS_MAX_AGE)
                };
                if stale.is_empty() {
                    continue;
                }
                tracing::warn!(count = stale.len(), "stale books detected; resyncing");
                let stale_subset: Vec<TokenId> = stale
                    .into_iter()
                    .filter(|t| token_ids.contains(t))
                    .collect();
                if let Ok(summaries) = rest.get_books(&stale_subset).await {
                    let mut store = store.write().await;
                    let now = FeedTimestamp::now();
                    for summary in summaries {
                        let _ = apply_snapshot_summary(&mut store, &summary, now);
                    }
                }
            }
        });
    }

    async fn connect_and_stream(
        &self,
        token_ids: &[TokenId],
        event_tx: &tokio::sync::mpsc::Sender<FeedEvent>,
    ) -> spreadforge_common::Result<()> {
        let (ws_stream, _resp) = tokio_tungstenite::connect_async(&self.cfg.ws_url)
            .await
            .map_err(|e| spreadforge_common::SpreadForgeError::FeedIo(format!("connect: {e}")))?;
        let (mut write, mut read) = ws_stream.split();

        let subscribe = serde_json::json!({
            "assets_ids": token_ids.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
            "type": "market",
        });
        write
            .send(Message::Text(subscribe.to_string()))
            .await
            .map_err(|e| spreadforge_common::SpreadForgeError::FeedIo(format!("subscribe: {e}")))?;

        let mut ping_ticker = interval(PING_INTERVAL);
        loop {
            tokio::select! {
                _ = ping_ticker.tick() => {
                    if write.send(Message::Text("PING".into())).await.is_err() {
                        return Err(spreadforge_common::SpreadForgeError::FeedIo("ping failed".into()));
                    }
                }
                msg = read.next() => {
                    let received_at = FeedTimestamp::now();
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            self.handle_text_message(&text, received_at, event_tx).await;
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = write.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(_))) | None => {
                            return Ok(());
                        }
                        Some(Err(e)) => {
                            return Err(spreadforge_common::SpreadForgeError::FeedIo(format!("read: {e}")));
                        }
                        _ => {}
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
        let events = parse_message_envelope(text);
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
                let asset_id = b.asset_id.clone();
                let mut store = self.store.write().await;
                if let Err(e) = apply_book_event(&mut store, &b, received_at) {
                    tracing::warn!(error = %e, asset_id, "failed to apply book event");
                    return;
                }
                drop(store);
                let token_id = TokenId::from(asset_id);
                self.publish_book_update(&token_id, received_at).await;
                let _ = event_tx
                    .send(FeedEvent {
                        token_id,
                        received_at,
                        kind: FeedEventKind::Snapshot,
                    })
                    .await;
            }
            MarketEvent::PriceChange(p) => {
                for item in p.price_changes {
                    let asset_id = item.asset_id.clone();
                    let (price, size, side) = match (
                        convert::parse_price(&item.price),
                        convert::parse_size(&item.size),
                        convert::parse_book_side(&item.side),
                    ) {
                        (Ok(p), Ok(s), Ok(side)) => (p, s, side),
                        _ => {
                            tracing::warn!(asset_id, "failed to parse price_change item");
                            continue;
                        }
                    };
                    let token_id = TokenId::from(asset_id.clone());
                    let outcome = {
                        let mut store = self.store.write().await;
                        store.apply_level_update(
                            &token_id,
                            side,
                            price,
                            size,
                            item.hash.clone(),
                            received_at,
                        )
                    };
                    if outcome == spreadforge_book::ApplyOutcome::UnknownToken {
                        tracing::info!(
                            asset_id,
                            "unknown token in price_change; fetching snapshot"
                        );
                        if let Ok(summary) = self.rest.get_book(&token_id).await {
                            let mut store = self.store.write().await;
                            let _ = apply_snapshot_summary(&mut store, &summary, received_at);
                        }
                    }
                    self.publish_book_update(&token_id, received_at).await;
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

/// The market channel sends either a single JSON object or (observed on
/// some initial-snapshot payloads) a JSON array of objects. Try array
/// first, fall back to a single object, and drop anything that parses as
/// neither rather than crashing the feed loop.
pub fn parse_message_envelope(text: &str) -> Vec<MarketEvent> {
    if let Ok(events) = serde_json::from_str::<Vec<MarketEvent>>(text) {
        return events;
    }
    match serde_json::from_str::<MarketEvent>(text) {
        Ok(event) => vec![event],
        Err(e) => {
            tracing::warn!(error = %e, raw = %text, "failed to parse market event");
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
