//! Live-data one-bus-round-trip test: publishes real events onto
//! `EventBus` and proves they arrive, as the exact same JSON the rest of
//! the system would parse, over a real WebSocket connection to
//! `GET /ws/events` - not by calling `relay_events` in-process, but by
//! connecting an actual `tokio-tungstenite` client over the loopback TCP
//! socket the server is really listening on.

mod common;

use futures_util::StreamExt;
use serde_json::json;
use spreadforge_events::Event;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn a_directly_published_bus_event_reaches_a_real_websocket_client() {
    let (addr, state) = common::spawn_server().await;

    let (mut ws, _resp) = connect_async(format!("ws://{addr}/ws/events"))
        .await
        .expect("failed to connect to /ws/events");

    // Give the server a moment to register the subscriber before we
    // publish, so this isn't racing the subscribe() call inside
    // relay_events.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let published = Event::OpportunityRejected {
        relationship_id: "rel_ws_round_trip".into(),
        reason: "min_net_edge not met".into(),
        stage: None,
        account_id: None,
        net_edge: None,
        at: chrono::Utc::now(),
    };
    state.bus.publish(published.clone());

    let received = next_non_status_event(&mut ws).await;

    match received {
        Event::OpportunityRejected {
            relationship_id,
            reason,
            ..
        } => {
            assert_eq!(relationship_id, "rel_ws_round_trip");
            assert_eq!(reason, "min_net_edge not met");
        }
        other => panic!("expected OpportunityRejected, got {other:?}"),
    }
}

/// The relay sends a `SystemStatus` frame on connect (and heartbeats); skip
/// those and return the next real event.
async fn next_non_status_event<S>(ws: &mut S) -> Event
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .expect("timed out waiting for an event over the websocket")
            .expect("stream ended unexpectedly")
            .expect("websocket error");
        let Message::Text(text) = msg else {
            panic!("expected a text frame, got {msg:?}");
        };
        let event: Event = serde_json::from_str(&text).expect("event JSON must round-trip");
        if !matches!(event, Event::SystemStatus { .. }) {
            return event;
        }
    }
}

#[tokio::test]
async fn the_stream_opens_with_the_current_system_status() {
    let (addr, _state) = common::spawn_server().await;
    let (mut ws, _resp) = connect_async(format!("ws://{addr}/ws/events"))
        .await
        .expect("failed to connect to /ws/events");
    let msg = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Text(text) = msg else {
        panic!("expected text");
    };
    match serde_json::from_str::<Event>(&text).unwrap() {
        Event::SystemStatus { status, .. } => {
            assert_eq!(status["trading_status"], "PAUSED");
            assert_eq!(status["orchestrator"]["configured"], false);
            assert!(status["feed"].is_null());
        }
        other => panic!("expected SystemStatus first, got {other:?}"),
    }
}

#[tokio::test]
async fn a_cross_origin_websocket_is_refused() {
    let (addr, _state) = common::spawn_server().await;
    let mut req = format!("ws://{addr}/ws/events")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("Origin", "https://evil.example.com".parse().unwrap());
    assert!(connect_async(req).await.is_err());

    let mut ok = format!("ws://{addr}/ws/events")
        .into_client_request()
        .unwrap();
    ok.headers_mut()
        .insert("Origin", "http://127.0.0.1:5173".parse().unwrap());
    assert!(connect_async(ok).await.is_ok());
}

#[tokio::test]
async fn a_command_triggered_event_reaches_a_real_websocket_client() {
    let (addr, _state) = common::spawn_server().await;
    let client = reqwest::Client::new();

    let create_resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": "it",
            "command": {"type": "AccountCreate", "label": "desk-1", "mode": "PAPER", "capital_allocation": "1000"}
        }))
        .send()
        .await
        .unwrap();
    let create_body: serde_json::Value = create_resp.json().await.unwrap();
    let account_id = create_body["outcome"]["account_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (mut ws, _resp) = connect_async(format!("ws://{addr}/ws/events"))
        .await
        .expect("failed to connect to /ws/events");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    client
        .post(format!("http://{addr}/command"))
        .json(&json!({"actor": "it", "command": {"type": "GlobalKillSwitch", "reason": "ws round trip test"}}))
        .send()
        .await
        .unwrap();

    let received = next_non_status_event(&mut ws).await;

    match received {
        Event::KillSwitchTriggered {
            account_id: event_account_id,
            scope,
            ..
        } => {
            assert_eq!(event_account_id.map(|id| id.to_string()), Some(account_id));
            assert_eq!(scope, "global");
        }
        other => panic!("expected KillSwitchTriggered, got {other:?}"),
    }
}
