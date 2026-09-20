//! dashboard_commands Postgres audit persistence: gated on a real
//! Postgres, since this is the one test file that needs one (every other
//! integration test in this crate deliberately doesn't, so the rest of the
//! suite stays fast and DB-independent). Set `DATABASE_URL` (or
//! `TEST_DATABASE_URL`) pointed at a database with
//! `sql/migrations/0002_dashboard_accounts.sql` applied to run these;
//! otherwise they skip with a message rather than failing the build.

mod common;

use serde_json::json;
use sqlx::Row;
use std::time::Duration;

async fn test_pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .ok()?;
    sqlx::PgPool::connect(&url).await.ok()
}

/// The audit write is spawned, not awaited, by design (see
/// `audit.rs`/`server.rs`) - so a caller can't just check the HTTP
/// response for proof it landed. Polls briefly rather than sleeping a
/// fixed guess.
///
/// Filters by `actor` alone, not `command_version`: each test spawns its
/// own fresh in-memory `BridgeState`, so `command_version` restarts at 1
/// every time and is *not* unique across concurrently-running tests or
/// past runs against this same (never-wiped) table - a fresh-per-test
/// actor string is. Callers must pass a unique actor.
async fn wait_for_row(pool: &sqlx::PgPool, actor: &str) -> Option<sqlx::postgres::PgRow> {
    for _ in 0..40 {
        if let Ok(Some(row)) = sqlx::query("SELECT * FROM dashboard_commands WHERE actor = $1")
            .bind(actor)
            .fetch_optional(pool)
            .await
        {
            return Some(row);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn account_create_persists_a_command_row_and_mirrors_the_account() {
    let Some(pool) = test_pool().await else {
        eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
        return;
    };
    let (addr, _state) = common::spawn_server_with_audit_pool(pool.clone()).await;
    let client = reqwest::Client::new();
    let actor = format!("audit-it-create-{}", uuid::Uuid::new_v4());

    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": actor,
            "command": {"type": "AccountCreate", "label": "audit-desk", "mode": "PAPER", "capital_allocation": "1234.5"}
        }))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["outcome"]["accepted"], true);
    let account_id = body["outcome"]["account_id"].as_str().unwrap().to_string();

    let row = wait_for_row(&pool, &actor)
        .await
        .expect("dashboard_commands row never appeared");
    assert_eq!(row.get::<String, _>("command_type"), "AccountCreate");
    assert_eq!(row.get::<String, _>("actor"), actor);
    assert!(row.get::<bool, _>("accepted"));
    assert_eq!(
        row.get::<uuid::Uuid, _>("account_id").to_string(),
        account_id
    );

    let account_row = sqlx::query("SELECT label, mode FROM accounts WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&account_id).unwrap())
        .fetch_one(&pool)
        .await
        .expect("AccountCreate must mirror a row into accounts (dashboard_commands.account_id FK depends on it)");
    assert_eq!(account_row.get::<String, _>("label"), "audit-desk");
    assert_eq!(account_row.get::<String, _>("mode"), "PAPER");
}

#[tokio::test]
async fn rejected_command_naming_an_unknown_account_persists_with_a_null_account_id() {
    let Some(pool) = test_pool().await else {
        eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
        return;
    };
    let (addr, _state) = common::spawn_server_with_audit_pool(pool.clone()).await;
    let client = reqwest::Client::new();
    let actor = format!("audit-it-rejected-{}", uuid::Uuid::new_v4());

    let unknown_id = uuid::Uuid::new_v4();
    let resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": actor,
            "command": {"type": "AccountEnable", "account_id": unknown_id.to_string()}
        }))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["outcome"]["accepted"], false);

    // Proves the FK-safety logic actually ran, not just that the insert
    // happened to succeed: a naive implementation that always tried to use
    // the named-but-unconfirmed account_id would fail this insert outright
    // (foreign key violation), so a row landing at all is the assertion.
    let row = wait_for_row(&pool, &actor)
        .await
        .expect("dashboard_commands row for a rejected command must still be written");
    assert_eq!(row.get::<String, _>("command_type"), "AccountEnable");
    assert!(!row.get::<bool, _>("accepted"));
    let account_id: Option<uuid::Uuid> = row.get("account_id");
    assert_eq!(account_id, None);
    let payload: serde_json::Value = row.get("payload");
    assert_eq!(payload["account_id"], unknown_id.to_string());
}

/// Exercises the exact sequence a real dashboard operator would ("create
/// an account, then immediately fill in its API key") - this raced against
/// `mirror_accounts`'s spawned, never-awaited write and failed with a
/// foreign key violation before `credentials.rs::ensure_account_row` was
/// added; this test would have caught that. Also proves the plaintext
/// submitted never reaches the HTTP response, `GET /state`, or the
/// `dashboard_commands` audit payload - only Postgres's
/// `account_credentials` ciphertext, and only in encrypted form.
#[tokio::test]
async fn account_set_credentials_persists_encrypted_and_never_leaks_plaintext() {
    let Some(pool) = test_pool().await else {
        eprintln!("skipping: no reachable TEST_DATABASE_URL/DATABASE_URL");
        return;
    };
    let (addr, _state) = common::spawn_server_with_audit_pool_and_secrets(pool.clone()).await;
    let client = reqwest::Client::new();
    let actor = format!("audit-it-creds-{}", uuid::Uuid::new_v4());

    let create_resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": actor,
            "command": {"type": "AccountCreate", "label": "creds-desk", "mode": "PAPER", "capital_allocation": "500"}
        }))
        .send()
        .await
        .unwrap();
    let create_body: serde_json::Value = create_resp.json().await.unwrap();
    let account_id = create_body["outcome"]["account_id"]
        .as_str()
        .unwrap()
        .to_string();

    let secret_key = format!("sk_live_distinctive_{}", uuid::Uuid::new_v4());
    let secret_value = format!("distinctive_secret_{}", uuid::Uuid::new_v4());
    let secret_passphrase = format!("distinctive_passphrase_{}", uuid::Uuid::new_v4());

    let creds_resp = client
        .post(format!("http://{addr}/command"))
        .json(&json!({
            "actor": actor,
            "command": {
                "type": "AccountSetCredentials",
                "account_id": account_id,
                "api_key": secret_key,
                "api_secret": secret_value,
                "api_passphrase": secret_passphrase,
            }
        }))
        .send()
        .await
        .unwrap();
    let creds_body_text = creds_resp.text().await.unwrap();
    assert!(
        !creds_body_text.contains(&secret_key)
            && !creds_body_text.contains(&secret_value)
            && !creds_body_text.contains(&secret_passphrase),
        "POST /command response leaked a submitted credential: {creds_body_text}"
    );
    let creds_body: serde_json::Value = serde_json::from_str(&creds_body_text).unwrap();
    assert_eq!(
        creds_body["outcome"]["accepted"], true,
        "AccountSetCredentials immediately after AccountCreate must not race \
         mirror_accounts's spawned write: {creds_body}"
    );

    // GET /state must show the masked identifier, and never the plaintext.
    let state_body = client
        .get(format!("http://{addr}/state"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!state_body.contains(&secret_key));
    assert!(!state_body.contains(&secret_value));
    assert!(!state_body.contains(&secret_passphrase));
    assert!(
        state_body.contains("credentials_masked")
            && state_body.contains(&secret_key[secret_key.len() - 4..]),
        "GET /state must show the masked identifier for a configured account"
    );

    // account_credentials: ciphertext, never plaintext.
    let cred_row = sqlx::query(
        "SELECT api_key_ciphertext, api_key_masked, api_secret_ciphertext, api_passphrase_ciphertext \
         FROM account_credentials WHERE account_id = $1",
    )
    .bind(uuid::Uuid::parse_str(&account_id).unwrap())
    .fetch_one(&pool)
    .await
    .expect("account_credentials row must exist");
    let api_key_ciphertext: String = cred_row.get("api_key_ciphertext");
    let api_secret_ciphertext: String = cred_row.get("api_secret_ciphertext");
    let api_passphrase_ciphertext: String = cred_row.get("api_passphrase_ciphertext");
    assert!(!api_key_ciphertext.contains(&secret_key));
    assert!(!api_secret_ciphertext.contains(&secret_value));
    assert!(!api_passphrase_ciphertext.contains(&secret_passphrase));
    let api_key_masked: String = cred_row.get("api_key_masked");
    assert!(api_key_masked.ends_with(&secret_key[secret_key.len() - 4..]));

    // dashboard_commands audit payload must be redacted, not the real
    // command - polled, since the write is spawned/never-awaited (same
    // reason wait_for_row polls), and this actor now has two rows (the
    // AccountCreate above and this AccountSetCredentials), so it's queried
    // by command_type rather than reusing wait_for_row's actor-only match.
    let creds_audit_row = {
        let mut found = None;
        for _ in 0..40 {
            if let Ok(Some(row)) = sqlx::query(
                "SELECT payload FROM dashboard_commands WHERE actor = $1 AND command_type = 'AccountSetCredentials'",
            )
            .bind(&actor)
            .fetch_optional(&pool)
            .await
            {
                found = Some(row);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        found.expect("dashboard_commands row for AccountSetCredentials must appear")
    };
    let audit_payload: serde_json::Value = creds_audit_row.get("payload");
    let audit_payload_str = audit_payload.to_string();
    assert!(!audit_payload_str.contains(&secret_key));
    assert!(!audit_payload_str.contains(&secret_value));
    assert!(!audit_payload_str.contains(&secret_passphrase));
    assert_eq!(audit_payload["api_key"], "<redacted>");
}
