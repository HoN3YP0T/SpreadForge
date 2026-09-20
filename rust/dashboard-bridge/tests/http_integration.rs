//! Hard-limit-rejection integration test hitting the real HTTP endpoint
//! (not the in-process handler function) - proves the rejection path works
//! end-to-end over an actual TCP connection, matching how dashboard-api
//! (and ultimately the frontend) actually talks to this service.

mod common;

use serde_json::json;

#[tokio::test]
async fn accepted_command_round_trips_over_real_http() {
    let (addr, _state) = common::spawn_server().await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({"actor": "it", "command": {"type": "Start"}}))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["outcome"]["accepted"], true);
    assert_eq!(body["command_version"], 1);
}

#[tokio::test]
async fn account_set_limits_exceeding_platform_ceiling_is_rejected_over_real_http() {
    let (addr, _state) = common::spawn_server().await;
    let client = reqwest::Client::new();

    let create_resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": "it",
            "command": {
                "type": "AccountCreate",
                "label": "desk-1",
                "mode": "PAPER",
                "capital_allocation": "1000"
            }
        }))
        .send()
        .await
        .unwrap();
    let create_body: serde_json::Value = create_resp.json().await.unwrap();
    assert_eq!(create_body["outcome"]["accepted"], true);
    let account_id = create_body["outcome"]["account_id"].as_str().unwrap();

    // test_ceilings() caps max_order_size at 1000 - this must be rejected,
    // and rejected with the specific field/ceiling reason, not silently
    // clamped or partially applied.
    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": "it",
            "command": {
                "type": "AccountSetLimits",
                "account_id": account_id,
                "limits": {
                    "max_order_size": "999999999",
                    "max_per_market_exposure": "5000",
                    "max_per_event_exposure": "15000",
                    "max_unhedged_notional": "10000",
                    "max_unhedged_seconds": 30,
                    "max_concurrent_arb_trades": 5,
                    "max_open_orders": 20,
                    "daily_loss_limit": "2000"
                }
            }
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200); // rejection is a normal 200, not an HTTP error
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["outcome"]["accepted"], false);
    let reason = body["outcome"]["reason"].as_str().unwrap();
    assert!(reason.contains("max_order_size"), "reason was: {reason}");
    assert!(
        reason.contains("exceeds platform ceiling"),
        "reason was: {reason}"
    );

    // And the rejected value must not have been applied - fetch state and
    // confirm the account's limits are unchanged from what AccountCreate set.
    let state_resp = client
        .get(format!("http://{addr}/state"))
        .send()
        .await
        .unwrap();
    let state_body: serde_json::Value = state_resp.json().await.unwrap();
    let account_limits = &state_body["accounts"][0]["risk_limits"]["max_order_size"];
    assert_eq!(
        account_limits, "1000",
        "a rejected command must never be partially applied"
    );
}

#[tokio::test]
async fn account_set_mode_to_live_is_rejected_when_bridge_is_locked_over_real_http() {
    let (addr, _state) = common::spawn_server_with(false).await;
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
    let account_id = create_body["outcome"]["account_id"].as_str().unwrap();

    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": "it",
            "command": {"type": "AccountSetMode", "account_id": account_id, "mode": "LIVE"}
        }))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["outcome"]["accepted"], false);
    assert!(body["outcome"]["reason"]
        .as_str()
        .unwrap()
        .contains("LIVE mode is locked"));
}
