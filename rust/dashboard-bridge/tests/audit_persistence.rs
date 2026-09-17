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
