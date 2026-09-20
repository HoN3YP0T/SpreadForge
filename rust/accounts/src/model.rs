//! Per-account state. `AccountRegistry` is the only place account state
//! lives: every account's balance, positions, P&L, risk limits, risk
//! state, and kill switch are a single `AccountContext` stored under its
//! own `AccountId` key - there is no other global/shared mutable state,
//! so one account's mutation can only ever touch its own map entry.

use crate::secrets::EncryptedSecret;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use spreadforge_common::TokenId;
use spreadforge_events::AccountId;
use spreadforge_risk::{KillSwitch, RiskLimits, RiskState};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum AccountMode {
    Paper,
    Live,
}

/// Safe to log/serialize/send to the frontend in full - contains no secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub label: String,
    pub mode: AccountMode,
    pub enabled: bool,
    pub capital_allocation: Decimal,
    pub created_at: DateTime<Utc>,
}

/// Holds encrypted (ciphertext) credential material only. The `Debug` impl
/// is intentionally hand-written to never print the ciphertext bytes
/// either, out of an abundance of caution, even though ciphertext alone
/// isn't a plaintext leak.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccountCredentials {
    pub account_id: AccountId,
    pub api_key: EncryptedSecret,
    pub api_secret: EncryptedSecret,
    pub api_passphrase: EncryptedSecret,
}

impl std::fmt::Debug for AccountCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountCredentials")
            .field("account_id", &self.account_id)
            .field("api_key", &"<encrypted>")
            .field("api_secret", &"<encrypted>")
            .field("api_passphrase", &"<encrypted>")
            .finish()
    }
}

/// The only representation of credentials allowed outside the signing code
/// path: masked identifiers, nothing decryptable.
#[derive(Debug, Clone, Serialize)]
pub struct AccountCredentialsMasked {
    pub account_id: AccountId,
    pub api_key_masked: String,
}

#[derive(Debug, Clone, Default)]
pub struct AccountBalances {
    pub cash_balance: Decimal,
    pub positions: HashMap<TokenId, Decimal>,
    pub realized_pnl_today: Decimal,
    pub unrealized_pnl: Decimal,
}

impl AccountBalances {
    pub fn position(&self, token_id: &TokenId) -> Decimal {
        self.positions
            .get(token_id)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }

    pub fn apply_fill(&mut self, token_id: TokenId, signed_size: Decimal, cash_delta: Decimal) {
        *self.positions.entry(token_id).or_insert(Decimal::ZERO) += signed_size;
        self.cash_balance += cash_delta;
    }

    pub fn equity(&self) -> Decimal {
        self.cash_balance + self.unrealized_pnl
    }
}

/// One account's complete, independent state: its own risk limits, its
/// own live risk counters, its own kill switch, its own balances. Reuses
/// `spreadforge_risk`'s existing types unchanged (per the locked
/// constraint: the risk module remains the single source of truth for
/// hard limits) - multi-account support is "one instance per account,"
/// not a parallel enforcement path.
pub struct AccountContext {
    pub account: Account,
    pub risk_limits: RiskLimits,
    pub risk_state: RiskState,
    pub kill_switch: KillSwitch,
    pub balances: AccountBalances,
    /// Set once this account's API credentials have been submitted and
    /// encrypted (see `dashboard-bridge`'s `AccountSetCredentials`
    /// command) - `None` means no credentials configured yet, not that
    /// they were cleared. Never holds ciphertext or plaintext, only the
    /// masked identifier `AccountCredentialsMasked` already carries - the
    /// real encrypted material lives only in Postgres's
    /// `account_credentials` table.
    pub credentials_masked: Option<AccountCredentialsMasked>,
}

impl AccountContext {
    pub fn new(account: Account, risk_limits: RiskLimits, now: DateTime<Utc>) -> Self {
        Self {
            account,
            risk_limits,
            risk_state: RiskState::new(now),
            kill_switch: KillSwitch::new(),
            balances: AccountBalances::default(),
            credentials_masked: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("account {0} already exists")]
    AlreadyExists(AccountId),
    #[error("account {0} not found")]
    NotFound(AccountId),
}

#[derive(Default)]
pub struct AccountRegistry {
    accounts: HashMap<AccountId, AccountContext>,
}

impl AccountRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, ctx: AccountContext) -> Result<(), AccountError> {
        let id = ctx.account.id;
        if self.accounts.contains_key(&id) {
            return Err(AccountError::AlreadyExists(id));
        }
        self.accounts.insert(id, ctx);
        Ok(())
    }

    pub fn get(&self, id: &AccountId) -> Option<&AccountContext> {
        self.accounts.get(id)
    }

    pub fn get_mut(&mut self, id: &AccountId) -> Option<&mut AccountContext> {
        self.accounts.get_mut(id)
    }

    pub fn remove(&mut self, id: &AccountId) -> Option<AccountContext> {
        self.accounts.remove(id)
    }

    pub fn all(&self) -> impl Iterator<Item = &AccountContext> {
        self.accounts.values()
    }

    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn limits() -> RiskLimits {
        RiskLimits {
            max_order_size: spreadforge_common::Size::new(dec!(1000)).unwrap(),
            max_per_market_exposure: dec!(5000),
            max_per_event_exposure: dec!(15000),
            max_unhedged_notional: dec!(10000),
            max_unhedged_seconds: 30,
            max_concurrent_arb_trades: 5,
            max_open_orders: 20,
            daily_loss_limit: dec!(2000),
        }
    }

    fn account(label: &str) -> Account {
        Account {
            id: AccountId::new_v4(),
            label: label.into(),
            mode: AccountMode::Paper,
            enabled: true,
            capital_allocation: dec!(10000),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn adding_a_duplicate_account_id_is_rejected() {
        let mut registry = AccountRegistry::new();
        let acct = account("a");
        let id = acct.id;
        registry
            .add(AccountContext::new(acct.clone(), limits(), Utc::now()))
            .unwrap();
        let dup = AccountContext::new(acct, limits(), Utc::now());
        let err = registry.add(dup).unwrap_err();
        assert!(matches!(err, AccountError::AlreadyExists(x) if x == id));
    }

    #[test]
    fn disabling_one_account_does_not_touch_another() {
        let mut registry = AccountRegistry::new();
        let a = account("a");
        let b = account("b");
        let id_a = a.id;
        let id_b = b.id;
        registry
            .add(AccountContext::new(a, limits(), Utc::now()))
            .unwrap();
        registry
            .add(AccountContext::new(b, limits(), Utc::now()))
            .unwrap();

        registry.get_mut(&id_a).unwrap().account.enabled = false;
        registry.get_mut(&id_a).unwrap().balances.cash_balance = dec!(-500);

        assert!(!registry.get(&id_a).unwrap().account.enabled);
        assert!(registry.get(&id_b).unwrap().account.enabled);
        assert_eq!(
            registry.get(&id_b).unwrap().balances.cash_balance,
            Decimal::ZERO
        );
    }

    #[test]
    fn tripping_one_accounts_kill_switch_does_not_trip_another() {
        let mut registry = AccountRegistry::new();
        let a = account("a");
        let b = account("b");
        let id_a = a.id;
        let id_b = b.id;
        registry
            .add(AccountContext::new(a, limits(), Utc::now()))
            .unwrap();
        registry
            .add(AccountContext::new(b, limits(), Utc::now()))
            .unwrap();

        registry.get_mut(&id_a).unwrap().kill_switch.trip_global(
            spreadforge_risk::KillSwitchTrigger::ApiFailure {
                context: "acct a rest 500".into(),
            },
            spreadforge_common::FeedTimestamp::now(),
        );

        assert!(registry
            .get(&id_a)
            .unwrap()
            .kill_switch
            .is_globally_tripped());
        assert!(!registry
            .get(&id_b)
            .unwrap()
            .kill_switch
            .is_globally_tripped());
    }

    #[test]
    fn apply_fill_updates_position_and_cash_independently_per_account() {
        let mut registry = AccountRegistry::new();
        let a = account("a");
        let b = account("b");
        let id_a = a.id;
        let id_b = b.id;
        registry
            .add(AccountContext::new(a, limits(), Utc::now()))
            .unwrap();
        registry
            .add(AccountContext::new(b, limits(), Utc::now()))
            .unwrap();

        registry.get_mut(&id_a).unwrap().balances.apply_fill(
            TokenId::from("tok"),
            dec!(10),
            dec!(-4.5),
        );

        assert_eq!(
            registry
                .get(&id_a)
                .unwrap()
                .balances
                .position(&TokenId::from("tok")),
            dec!(10)
        );
        assert_eq!(
            registry
                .get(&id_b)
                .unwrap()
                .balances
                .position(&TokenId::from("tok")),
            Decimal::ZERO
        );
    }
}
