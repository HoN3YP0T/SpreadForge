//! Secret-exposure grep test over serialized dashboard payloads: every
//! response body this service can actually produce over real HTTP must
//! never contain a credential marker. This is a black-box net over the
//! whole HTTP surface, complementary to (not a replacement for)
//! `spreadforge_accounts::secrets`'s own ciphertext-never-contains-
//! plaintext unit tests and `snapshot.rs`'s in-process check.

mod common;

use serde_json::json;

const FORBIDDEN: &[&str] = &[
    "api_key",
    "api_secret",
    "api_passphrase",
    "ciphertext",
    "nonce",
    "master_key",
    "SPREADFORGE_SECRETS_MASTER_KEY",
];

fn assert_no_secrets(label: &str, body: &str) {
    for forbidden in FORBIDDEN {
        assert!(
            !body.to_lowercase().contains(&forbidden.to_lowercase()),
            "{label} response contained forbidden marker {forbidden:?}: {body}"
        );
    }
}

#[tokio::test]
async fn account_create_response_never_contains_a_secret_marker() {
    let (addr, _state) = common::spawn_server().await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": "it",
            "command": {"type": "AccountCreate", "label": "desk-1", "mode": "PAPER", "capital_allocation": "1000"}
        }))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    assert_no_secrets("POST /command (AccountCreate)", &body);
}

#[tokio::test]
async fn state_snapshot_response_never_contains_a_secret_marker() {
    let (addr, _state) = common::spawn_server().await;
    let client = reqwest::Client::new();

    for i in 0..3 {
        client
            .post(format!("http://{addr}/command"))
            .json(&json!({
                "actor": "it",
                "command": {"type": "AccountCreate", "label": format!("desk-{i}"), "mode": "PAPER", "capital_allocation": "1000"}
            }))
            .send()
            .await
            .unwrap();
    }

    let resp = client
        .get(format!("http://{addr}/state"))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    assert_no_secrets("GET /state", &body);
    // sanity check the test actually exercised non-trivial content, so an
    // empty-body false pass isn't mistaken for a real assertion
    assert!(body.contains("desk-0") && body.contains("desk-2"));
}

#[tokio::test]
async fn rejected_command_response_never_contains_a_secret_marker() {
    let (addr, _state) = common::spawn_server().await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": "it",
            "command": {"type": "AccountKillSwitchReset", "account_id": "00000000-0000-0000-0000-000000000000", "reason": "x"}
        }))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    assert_no_secrets("POST /command (rejected)", &body);
}
