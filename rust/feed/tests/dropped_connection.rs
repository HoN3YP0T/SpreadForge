//! Fault injection: dropped connection. Runs `FeedEngine` against a real
//! local WebSocket server (via `tokio-tungstenite` in server mode, already
//! a project dependency - no test server framework was added) that
//! accepts a connection, sends one book message, then immediately closes
//! it - repeatedly. This proves the engine's reconnect-with-backoff loop
//! actually detects the drop and re-establishes a new connection, not just
//! that the reconnect code compiles.
//!
//! REST resync calls in this test point at an unreachable address
//! (`http://127.0.0.1:1`) and are expected to fail - `FeedEngine` already
//! logs and continues past REST failures rather than crashing, which this
//! test incidentally also verifies.

use futures_util::SinkExt;
use spreadforge_feed::backoff::BackoffConfig;
use spreadforge_feed::{FeedEngine, FeedEngineConfig, FeedEventKind};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn engine_reconnects_after_the_server_drops_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let mut connection_count = 0u32;
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            connection_count += 1;
            let hash = format!("hash-conn-{connection_count}");
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let book = serde_json::json!({
                    "event_type": "book",
                    "market": "0xabc",
                    "asset_id": "111100",
                    "bids": [],
                    "asks": [{"price": "0.50", "size": "10"}],
                    "hash": hash,
                });
                let _ = ws.send(Message::Text(book.to_string())).await;
                // Simulate a dropped connection: close immediately rather
                // than serving the client's normal 10s ping cadence.
                let _ = ws.close(None).await;
            });
        }
    });

    let store = std::sync::Arc::new(tokio::sync::RwLock::new(spreadforge_book::BookStore::new()));
    let cfg = FeedEngineConfig {
        ws_url: format!("ws://{addr}"),
        rest_url: "http://127.0.0.1:1".to_string(), // unreachable on purpose
        backoff: BackoffConfig {
            base: Duration::from_millis(5),
            max: Duration::from_millis(20),
            multiplier: 2.0,
        },
    };
    let engine = FeedEngine::new(cfg, store);

    let (tx, mut rx) = mpsc::channel(32);
    let token_ids = vec![spreadforge_common::TokenId::from("111100")];
    let run_handle = tokio::spawn(async move {
        engine.run(token_ids, tx).await;
    });

    // Collect snapshot events for up to 1s - long enough to observe several
    // connect -> book message -> drop -> reconnect cycles.
    let mut snapshot_count = 0u32;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(event)) => {
                if event.kind == FeedEventKind::Snapshot {
                    snapshot_count += 1;
                }
                if snapshot_count >= 3 {
                    break;
                }
            }
            _ => break,
        }
    }

    run_handle.abort();

    assert!(
        snapshot_count >= 2,
        "expected at least 2 reconnect cycles' worth of book snapshots, got {snapshot_count}"
    );
}
