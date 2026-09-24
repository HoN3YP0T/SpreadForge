//! Fault injection: a `price_change` whose exchange-reported best bid/ask
//! disagrees with the locally rebuilt book (a missed delta). The engine
//! must detect it, try to resync, and - since the REST endpoint here is
//! unreachable on purpose - drop the book rather than keep one it knows
//! is wrong. Runs against a real local WebSocket server.

use futures_util::SinkExt;
use spreadforge_book::BookStore;
use spreadforge_common::TokenId;
use spreadforge_feed::backoff::BackoffConfig;
use spreadforge_feed::{FeedEngine, FeedEngineConfig};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::tungstenite::Message;

async fn serve_once(messages: Vec<serde_json::Value>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        for m in messages {
            let _ = ws.send(Message::Text(m.to_string())).await;
        }
        // Keep the connection open so the engine stays "connected".
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    addr
}

fn engine(addr: std::net::SocketAddr, store: Arc<RwLock<BookStore>>) -> FeedEngine {
    FeedEngine::new(
        FeedEngineConfig {
            ws_url: format!("ws://{addr}"),
            rest_url: "http://127.0.0.1:1".to_string(), // unreachable on purpose
            backoff: BackoffConfig {
                base: Duration::from_millis(5),
                max: Duration::from_millis(20),
                multiplier: 2.0,
            },
        },
        store,
    )
}

fn book_msg() -> serde_json::Value {
    serde_json::json!({
        "event_type": "book",
        "market": "0xabc",
        "asset_id": "555",
        "timestamp": "1000",
        "bids": [{"price": "0.40", "size": "10"}],
        "asks": [{"price": "0.45", "size": "10"}],
    })
}

async fn wait_for<F: Fn() -> bool>(cond: F) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn a_delta_that_disagrees_with_the_exchange_top_of_book_drops_the_book() {
    // Applying this change (ask 0.45 removed) leaves no asks locally, but
    // the exchange says the best ask is 0.47 - a level we never saw.
    let addr = serve_once(vec![
        book_msg(),
        serde_json::json!({
            "event_type": "price_change",
            "timestamp": "2000",
            "price_changes": [
                {"asset_id": "555", "price": "0.45", "size": "0", "side": "SELL",
                 "best_bid": "0.40", "best_ask": "0.47"}
            ]
        }),
    ])
    .await;
    let store = Arc::new(RwLock::new(BookStore::new()));
    let engine = engine(addr, store.clone());
    let status = engine.status();
    let (tx, mut rx) = mpsc::channel(64);
    let handle = tokio::spawn(async move {
        engine.run(vec![TokenId::from("555")], tx).await;
    });
    tokio::spawn(async move { while rx.recv().await.is_some() {} });

    let s = status.clone();
    assert!(
        wait_for(|| s.snapshot().desyncs_detected >= 1).await,
        "desync was never detected"
    );
    let st = store.clone();
    assert!(
        wait_for(|| st
            .try_read()
            .map(|g| !g.contains(&TokenId::from("555")))
            .unwrap_or(false))
        .await,
        "an inconsistent book must be dropped when it cannot be resynced"
    );
    handle.abort();
}

#[tokio::test]
async fn a_consistent_delta_keeps_the_book_and_marks_the_feed_healthy() {
    let addr = serve_once(vec![
        book_msg(),
        serde_json::json!({
            "event_type": "price_change",
            "timestamp": "2000",
            "price_changes": [
                {"asset_id": "555", "price": "0.44", "size": "5", "side": "SELL",
                 "best_bid": "0.40", "best_ask": "0.44"}
            ]
        }),
    ])
    .await;
    let store = Arc::new(RwLock::new(BookStore::new()));
    let engine = engine(addr, store.clone());
    let status = engine.status();
    let (tx, mut rx) = mpsc::channel(64);
    let handle = tokio::spawn(async move {
        engine.run(vec![TokenId::from("555")], tx).await;
    });
    tokio::spawn(async move { while rx.recv().await.is_some() {} });

    let st = store.clone();
    assert!(
        wait_for(|| st
            .try_read()
            .ok()
            .and_then(|g| g.get(&TokenId::from("555")).and_then(|b| b.best_ask()))
            .map(|(p, _)| p.to_string() == "0.44")
            .unwrap_or(false))
        .await,
        "consistent delta should have been applied"
    );
    let snap = status.snapshot();
    assert_eq!(snap.desyncs_detected, 0);
    assert!(snap.connected);
    assert!(snap.healthy);
    handle.abort();
}

#[tokio::test]
async fn deltas_older_than_the_last_snapshot_are_not_reapplied() {
    // The book snapshot is stamped 5000; a delta stamped 4000 is already
    // reflected in it and must be skipped (it would re-add a stale level).
    let mut book = book_msg();
    book["timestamp"] = serde_json::json!("5000");
    let addr = serve_once(vec![
        book,
        serde_json::json!({
            "event_type": "price_change",
            "timestamp": "4000",
            "price_changes": [
                {"asset_id": "555", "price": "0.30", "size": "99", "side": "SELL"}
            ]
        }),
    ])
    .await;
    let store = Arc::new(RwLock::new(BookStore::new()));
    let engine = engine(addr, store.clone());
    let status = engine.status();
    let (tx, mut rx) = mpsc::channel(64);
    let handle = tokio::spawn(async move {
        engine.run(vec![TokenId::from("555")], tx).await;
    });
    tokio::spawn(async move { while rx.recv().await.is_some() {} });

    let s = status.clone();
    assert!(wait_for(|| s.snapshot().messages_received >= 2).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let guard = store.read().await;
    let best_ask = guard
        .get(&TokenId::from("555"))
        .unwrap()
        .best_ask()
        .unwrap();
    assert_eq!(best_ask.0.to_string(), "0.45");
    handle.abort();
}
