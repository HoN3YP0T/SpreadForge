//! `AccountSetCredentials`'s dedicated handling path - deliberately not
//! part of `command.rs::validate_and_apply` (see that function's stub arm
//! for why: this needs an `.await`, which every other command doesn't).
//!
//! Requires *both* `state.secrets` (an encryption key) and
//! `state.audit_pool` (a real Postgres) to be configured, and rejects
//! outright if either is missing - there is no in-memory-only fallback.
//! An operator asking to "store" a credential deserves a clear "this
//! wasn't stored" over a silent success that's actually just sitting in
//! RAM and will vanish on the next restart.

use crate::command::CommandOutcome;
use crate::state::BridgeState;
use spreadforge_accounts::{mask_secret, Account, AccountCredentialsMasked, AccountMode};
use spreadforge_events::AccountId;

#[allow(clippy::too_many_arguments)]
pub async fn apply_account_set_credentials(
    state: &BridgeState,
    account_id: AccountId,
    api_key: &str,
    api_secret: &str,
    api_passphrase: &str,
) -> CommandOutcome {
    let Some(account) = state
        .registry
        .lock()
        .unwrap()
        .get(&account_id)
        .map(|ctx| ctx.account.clone())
    else {
        return CommandOutcome::rejected(format!("account {account_id} not found"));
    };

    let Some(secrets) = &state.secrets else {
        return CommandOutcome::rejected(
            "credential storage is not configured on this bridge \
             (SPREADFORGE_SECRETS_MASTER_KEY is unset)",
        );
    };
    let Some(pool) = &state.audit_pool else {
        return CommandOutcome::rejected(
            "credential storage requires a database \
             (this bridge was started without --database-url)",
        );
    };

    // account_credentials.account_id is a foreign key into accounts, but
    // that row is written by audit.rs's mirror_accounts as a *spawned,
    // never-awaited* background task - it may not have landed yet, even
    // though this account already exists in the in-memory registry (e.g.
    // "create an account, immediately fill in its API key" races this in
    // practice, not just in theory - caught by testing this live). This
    // UPSERT makes the prerequisite row's existence a guarantee this
    // function owns itself, rather than a timing assumption about a
    // different code path.
    if let Err(e) = ensure_account_row(pool, &account).await {
        tracing::warn!(error = %e, account_id = %account_id, "failed to ensure accounts row before writing credentials");
        return CommandOutcome::rejected(format!("failed to persist credentials: {e}"));
    }

    let encrypted_key = match secrets.encrypt(api_key) {
        Ok(v) => v,
        Err(e) => return CommandOutcome::rejected(format!("failed to encrypt api_key: {e}")),
    };
    let encrypted_secret = match secrets.encrypt(api_secret) {
        Ok(v) => v,
        Err(e) => return CommandOutcome::rejected(format!("failed to encrypt api_secret: {e}")),
    };
    let encrypted_passphrase = match secrets.encrypt(api_passphrase) {
        Ok(v) => v,
        Err(e) => {
            return CommandOutcome::rejected(format!("failed to encrypt api_passphrase: {e}"))
        }
    };
    let masked = mask_secret(api_key);

    if let Err(e) = sqlx::query(
        "INSERT INTO account_credentials \
         (account_id, api_key_ciphertext, api_key_nonce, api_key_masked, \
          api_secret_ciphertext, api_secret_nonce, \
          api_passphrase_ciphertext, api_passphrase_nonce, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now()) \
         ON CONFLICT (account_id) DO UPDATE SET \
            api_key_ciphertext = EXCLUDED.api_key_ciphertext, \
            api_key_nonce = EXCLUDED.api_key_nonce, \
            api_key_masked = EXCLUDED.api_key_masked, \
            api_secret_ciphertext = EXCLUDED.api_secret_ciphertext, \
            api_secret_nonce = EXCLUDED.api_secret_nonce, \
            api_passphrase_ciphertext = EXCLUDED.api_passphrase_ciphertext, \
            api_passphrase_nonce = EXCLUDED.api_passphrase_nonce, \
            updated_at = now()",
    )
    .bind(account_id)
    .bind(&encrypted_key.ciphertext_b64)
    .bind(&encrypted_key.nonce_b64)
    .bind(&masked)
    .bind(&encrypted_secret.ciphertext_b64)
    .bind(&encrypted_secret.nonce_b64)
    .bind(&encrypted_passphrase.ciphertext_b64)
    .bind(&encrypted_passphrase.nonce_b64)
    .execute(pool)
    .await
    {
        tracing::warn!(
            error = %e,
            account_id = %account_id,
            "failed to persist account credentials to Postgres"
        );
        return CommandOutcome::rejected(format!("failed to persist credentials: {e}"));
    }

    let mut registry = state.registry.lock().unwrap();
    if let Some(ctx) = registry.get_mut(&account_id) {
        ctx.credentials_masked = Some(AccountCredentialsMasked {
            account_id,
            api_key_masked: masked,
        });
    }

    CommandOutcome::ok()
}

async fn ensure_account_row(pool: &sqlx::PgPool, account: &Account) -> Result<(), sqlx::Error> {
    let mode = match account.mode {
        AccountMode::Paper => "PAPER",
        AccountMode::Live => "LIVE",
    };
    sqlx::query(
        "INSERT INTO accounts (id, label, mode, enabled, capital_allocation, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, now()) \
         ON CONFLICT (id) DO UPDATE SET \
            label = EXCLUDED.label, \
            mode = EXCLUDED.mode, \
            enabled = EXCLUDED.enabled, \
            capital_allocation = EXCLUDED.capital_allocation, \
            updated_at = now()",
    )
    .bind(account.id)
    .bind(&account.label)
    .bind(mode)
    .bind(account.enabled)
    .bind(account.capital_allocation)
    .bind(account.created_at)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlatformCeilings;
    use rust_decimal_macros::dec;
    use spreadforge_accounts::{Account, AccountContext, AccountMode, SecretsManager};
    use spreadforge_common::Size;
    use spreadforge_events::EventBus;
    use spreadforge_risk::RiskLimits;

    fn ceilings() -> PlatformCeilings {
        PlatformCeilings {
            account_limits: RiskLimits {
                max_order_size: Size::new(dec!(1000)).unwrap(),
                max_per_market_exposure: dec!(5000),
                max_per_event_exposure: dec!(15000),
                max_unhedged_notional: dec!(10000),
                max_unhedged_seconds: 30,
                max_concurrent_arb_trades: 5,
                max_open_orders: 20,
                daily_loss_limit: dec!(2000),
            },
            max_slippage_bps: 100,
            max_participation_pct: dec!(50),
        }
    }

    fn state_with_account() -> (BridgeState, AccountId) {
        let state = BridgeState::new(EventBus::default(), ceilings(), false);
        let account = Account {
            id: AccountId::new_v4(),
            label: "desk-1".into(),
            mode: AccountMode::Paper,
            enabled: true,
            capital_allocation: dec!(1000),
            created_at: chrono::Utc::now(),
        };
        let id = account.id;
        state
            .registry
            .lock()
            .unwrap()
            .add(AccountContext::new(
                account,
                ceilings().account_limits,
                chrono::Utc::now(),
            ))
            .unwrap();
        (state, id)
    }

    #[tokio::test]
    async fn rejected_without_a_secrets_manager_configured() {
        let (state, id) = state_with_account();
        let outcome =
            apply_account_set_credentials(&state, id, "key", "secret", "passphrase").await;
        assert!(!outcome.accepted);
        assert!(outcome
            .reason
            .unwrap()
            .contains("SPREADFORGE_SECRETS_MASTER_KEY"));
    }

    #[tokio::test]
    async fn rejected_without_a_database_configured() {
        let (mut state, id) = state_with_account();
        state = state.with_secrets_manager(SecretsManager::from_key_material("test-key"));
        let outcome =
            apply_account_set_credentials(&state, id, "key", "secret", "passphrase").await;
        assert!(!outcome.accepted);
        assert!(outcome.reason.unwrap().contains("database"));
    }

    #[tokio::test]
    async fn rejected_for_an_unknown_account() {
        let (mut state, _id) = state_with_account();
        state = state.with_secrets_manager(SecretsManager::from_key_material("test-key"));
        let outcome = apply_account_set_credentials(
            &state,
            AccountId::new_v4(),
            "key",
            "secret",
            "passphrase",
        )
        .await;
        assert!(!outcome.accepted);
        assert!(outcome.reason.unwrap().contains("not found"));
    }
}
