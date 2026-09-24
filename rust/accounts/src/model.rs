//! Per-account state. `AccountRegistry` is the only place account state
//! lives: every account's balance, positions, P&L, risk limits, risk
//! state, and kill switch are a single `AccountContext` stored under its
//! own `AccountId` key - there is no other global/shared mutable state,
//! so one account's mutation can only ever touch its own map entry.

use crate::secrets::EncryptedSecret;
use chrono::{DateTime, NaiveDate, Utc};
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

/// An account's ledger. For a PAPER account this is a complete, internally
/// consistent simulated ledger (see `docs/complete-guide.md`):
///
/// - `cash_balance` starts at the account's capital allocation, moves by
///   every (simulated) fill's notional and fee, and by any later change to
///   the allocation.
/// - `position_value` is the *booked* value of positions still held: the
///   settlement value locked in by every completed arb (a complete set
///   redeems for exactly that amount at resolution, or via an on-chain
///   merge before it), and zero for any residual one-sided exposure left by
///   a failed unwind - the same conservative mark the risk module books as
///   that trade's loss. Nothing here is marked to a live price.
/// - `equity() = cash_balance + position_value + unrealized_pnl`, so
///   `equity - capital_allocation` always equals `realized_pnl_total` for a
///   paper ledger - every number the dashboard shows can be reconciled.
///
/// A LIVE account has no exchange balance sync yet, so its ledger is never
/// populated and must not be presented as a real balance (see
/// `AccountContext::balance_source`).
#[derive(Debug, Clone, Default)]
pub struct AccountBalances {
    pub cash_balance: Decimal,
    pub positions: HashMap<TokenId, Decimal>,
    /// Realized P&L for `pnl_day` (UTC) - read it through
    /// `realized_pnl_today_at`, which returns zero once the day has rolled.
    pub realized_pnl_today: Decimal,
    pub unrealized_pnl: Decimal,
    pub position_value: Decimal,
    pub realized_pnl_total: Decimal,
    pub fees_paid: Decimal,
    pub pnl_day: Option<NaiveDate>,
}

impl AccountBalances {
    /// A fresh ledger funded with `capital`.
    pub fn funded(capital: Decimal) -> Self {
        Self {
            cash_balance: capital,
            ..Self::default()
        }
    }

    pub fn position(&self, token_id: &TokenId) -> Decimal {
        self.positions
            .get(token_id)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }

    pub fn apply_fill(&mut self, token_id: TokenId, signed_size: Decimal, cash_delta: Decimal) {
        let entry = self
            .positions
            .entry(token_id.clone())
            .or_insert(Decimal::ZERO);
        *entry += signed_size;
        if entry.is_zero() {
            self.positions.remove(&token_id);
        }
        self.cash_balance += cash_delta;
    }

    /// Records a fill's fee (already included in the `cash_delta` passed to
    /// `apply_fill` by callers that charge it).
    pub fn record_fee(&mut self, fee: Decimal) {
        self.fees_paid += fee;
    }

    /// Books realized P&L against the UTC day of `now`, rolling
    /// `realized_pnl_today` over first if the day has changed.
    pub fn record_realized(&mut self, pnl: Decimal, now: DateTime<Utc>) {
        let today = now.date_naive();
        if self.pnl_day != Some(today) {
            self.pnl_day = Some(today);
            self.realized_pnl_today = Decimal::ZERO;
        }
        self.realized_pnl_today += pnl;
        self.realized_pnl_total += pnl;
    }

    /// Today's realized P&L as of `now` - zero if nothing was booked today.
    pub fn realized_pnl_today_at(&self, now: DateTime<Utc>) -> Decimal {
        if self.pnl_day == Some(now.date_naive()) {
            self.realized_pnl_today
        } else {
            Decimal::ZERO
        }
    }

    pub fn equity(&self) -> Decimal {
        self.cash_balance + self.position_value + self.unrealized_pnl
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

/// Where an account's displayed balances come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BalanceSource {
    /// The bridge's own simulated ledger - authoritative for PAPER trading.
    PaperLedger,
    /// No source exists: LIVE accounts have no exchange balance sync yet,
    /// so no balance may be displayed as if it were real.
    Unavailable,
}

impl AccountContext {
    /// A PAPER account starts with its capital allocation as cash; a LIVE
    /// account's ledger stays empty (see `BalanceSource::Unavailable`).
    pub fn new(account: Account, risk_limits: RiskLimits, now: DateTime<Utc>) -> Self {
        let balances = match account.mode {
            AccountMode::Paper => AccountBalances::funded(account.capital_allocation),
            AccountMode::Live => AccountBalances::default(),
        };
        Self {
            account,
            risk_limits,
            risk_state: RiskState::new(now),
            kill_switch: KillSwitch::new(),
            balances,
            credentials_masked: None,
        }
    }

    pub fn balance_source(&self) -> BalanceSource {
        match self.account.mode {
            AccountMode::Paper => BalanceSource::PaperLedger,
            AccountMode::Live => BalanceSource::Unavailable,
        }
    }

    /// Changes the capital allocation, moving the same delta into/out of
    /// the paper cash balance. Refuses (leaving everything unchanged) if
    /// that would leave negative cash - capital already committed to
    /// positions can't be withdrawn by re-allocating.
    pub fn set_capital_allocation(&mut self, amount: Decimal) -> Result<(), String> {
        if amount < Decimal::ZERO {
            return Err(format!("capital allocation {amount} must be >= 0"));
        }
        if self.account.mode == AccountMode::Paper {
            let delta = amount - self.account.capital_allocation;
            let new_cash = self.balances.cash_balance + delta;
            if new_cash < Decimal::ZERO {
                return Err(format!(
                    "allocation {amount} for account {} would leave negative cash ({new_cash}): \
                     {} is already committed to positions",
                    self.account.id,
                    self.account.capital_allocation - self.balances.cash_balance
                ));
            }
            self.balances.cash_balance = new_cash;
        }
        self.account.capital_allocation = amount;
        Ok(())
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
        // b's ledger is untouched: still exactly its funded capital.
        assert_eq!(
            registry.get(&id_b).unwrap().balances.cash_balance,
            dec!(10000)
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
    fn a_paper_account_is_funded_with_its_capital_and_a_live_one_is_not() {
        let paper = AccountContext::new(account("p"), limits(), Utc::now());
        assert_eq!(paper.balances.cash_balance, dec!(10000));
        assert_eq!(paper.balance_source(), BalanceSource::PaperLedger);

        let mut live_acct = account("l");
        live_acct.mode = AccountMode::Live;
        let live = AccountContext::new(live_acct, limits(), Utc::now());
        assert_eq!(live.balances.cash_balance, Decimal::ZERO);
        assert_eq!(live.balance_source(), BalanceSource::Unavailable);
    }

    #[test]
    fn reallocating_capital_moves_cash_by_the_delta_and_never_below_zero() {
        let mut ctx = AccountContext::new(account("a"), limits(), Utc::now());
        // Commit 6000 of the 10000 to positions.
        ctx.balances
            .apply_fill(TokenId::from("t"), dec!(100), dec!(-6000));
        ctx.set_capital_allocation(dec!(12000)).unwrap();
        assert_eq!(ctx.balances.cash_balance, dec!(6000));
        assert_eq!(ctx.account.capital_allocation, dec!(12000));

        // Reducing to 5000 would need 7000 back out of 6000 cash - refused,
        // and nothing changes.
        assert!(ctx.set_capital_allocation(dec!(5000)).is_err());
        assert_eq!(ctx.balances.cash_balance, dec!(6000));
        assert_eq!(ctx.account.capital_allocation, dec!(12000));
        assert!(ctx.set_capital_allocation(dec!(-1)).is_err());
    }

    #[test]
    fn realized_pnl_today_rolls_over_at_the_utc_day_boundary_but_the_total_does_not() {
        let mut b = AccountBalances::funded(dec!(100));
        let day1 = Utc::now();
        b.record_realized(dec!(2), day1);
        assert_eq!(b.realized_pnl_today_at(day1), dec!(2));
        let day2 = day1 + chrono::Duration::days(1);
        assert_eq!(b.realized_pnl_today_at(day2), Decimal::ZERO);
        b.record_realized(dec!(-1), day2);
        assert_eq!(b.realized_pnl_today_at(day2), dec!(-1));
        assert_eq!(b.realized_pnl_total, dec!(1));
    }

    #[test]
    fn a_position_closed_back_to_zero_is_removed_from_the_ledger() {
        let mut b = AccountBalances::funded(dec!(100));
        b.apply_fill(TokenId::from("t"), dec!(10), dec!(-4));
        b.apply_fill(TokenId::from("t"), dec!(-10), dec!(3.9));
        assert!(b.positions.is_empty());
        assert_eq!(b.cash_balance, dec!(99.9));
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
