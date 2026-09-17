//! Capital allocator: `Total Capital -> Account Allocation -> Opportunity
//! Allocation -> Execution`.
//!
//! - **Account Allocation** (`allocate_to_accounts`, new in this module):
//!   splits a total capital pool across accounts. Manual mode takes
//!   explicit per-account amounts (validated against the pool and against
//!   known accounts). Automatic mode weights each enabled account by its
//!   remaining risk budget (`max_per_event_exposure` minus what it already
//!   has deployed), so accounts with more headroom get proportionally more
//!   of the new capital - a function of available balance and each
//!   account's own risk limits, per the spec.
//! - **Opportunity Allocation** (`allocate_opportunity_capital`): a thin,
//!   pure wrapper around the capital-scaling function already built for
//!   the single-account system (`spreadforge_risk::position_size`, Phase 9),
//!   same pattern, extended with an `opportunity_ev_score` factor so a
//!   stronger-EV opportunity can claim a larger share of an account's risk
//!   fraction, still bounded by the same live-depth/exposure/order-size
//!   caps as before. Nothing about `position_size` itself changes.
//!
//! Both functions are pure: no I/O, no locks, no hidden state.

use rust_decimal::Decimal;
use spreadforge_common::Size;
use spreadforge_events::AccountId;
use spreadforge_risk::RiskLimits;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct AccountAllocationInput {
    pub account_id: AccountId,
    pub enabled: bool,
    /// Capital already deployed/attributed to this account before this
    /// allocation run - used to favor accounts with more headroom in
    /// automatic mode, not as a hard cap (the risk module enforces the
    /// hard ceilings independently).
    pub current_balance: Decimal,
    pub risk_limits: RiskLimits,
}

#[derive(Debug, Clone)]
pub enum AllocationMode {
    /// Explicit per-account amounts. Must sum to no more than the total
    /// pool and reference only known accounts.
    Manual(HashMap<AccountId, Decimal>),
    /// Weighted by each enabled account's remaining risk budget.
    Automatic,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AllocationError {
    #[error("manual allocation total {total} exceeds available total capital {available}")]
    ExceedsTotalCapital { total: String, available: String },
    #[error("manual allocation references unknown account {0}")]
    UnknownAccount(AccountId),
    #[error("manual allocation amount for account {0} is negative")]
    NegativeAmount(AccountId),
}

pub fn allocate_to_accounts(
    total_capital: Decimal,
    accounts: &[AccountAllocationInput],
    mode: &AllocationMode,
) -> Result<HashMap<AccountId, Decimal>, AllocationError> {
    match mode {
        AllocationMode::Manual(explicit) => {
            let known_ids: HashSet<AccountId> = accounts.iter().map(|a| a.account_id).collect();
            let mut total = Decimal::ZERO;
            for (id, amount) in explicit {
                if !known_ids.contains(id) {
                    return Err(AllocationError::UnknownAccount(*id));
                }
                if *amount < Decimal::ZERO {
                    return Err(AllocationError::NegativeAmount(*id));
                }
                total += amount;
            }
            if total > total_capital {
                return Err(AllocationError::ExceedsTotalCapital {
                    total: total.to_string(),
                    available: total_capital.to_string(),
                });
            }
            Ok(explicit.clone())
        }
        AllocationMode::Automatic => Ok(automatic_allocation(total_capital, accounts)),
    }
}

fn automatic_allocation(
    total_capital: Decimal,
    accounts: &[AccountAllocationInput],
) -> HashMap<AccountId, Decimal> {
    let weights: Vec<(AccountId, Decimal)> = accounts
        .iter()
        .filter(|a| a.enabled)
        .map(|a| {
            let headroom =
                (a.risk_limits.max_per_event_exposure - a.current_balance).max(Decimal::ZERO);
            (a.account_id, headroom)
        })
        .filter(|(_, headroom)| *headroom > Decimal::ZERO)
        .collect();

    let total_weight: Decimal = weights.iter().map(|(_, w)| *w).sum();
    if total_weight <= Decimal::ZERO {
        return HashMap::new();
    }

    weights
        .into_iter()
        .map(|(id, w)| (id, total_capital * w / total_weight))
        .collect()
}

/// Sizes one opportunity within an account's allocated capital. Delegates
/// directly to `spreadforge_risk::position_size` (Phase 9's capital-scaling
/// function, unchanged) after scaling the risk fraction by the
/// opportunity's EV score - a stronger opportunity can claim a larger
/// share of the account's per-trade risk budget, but never more than
/// `base_risk_fraction` would already allow, and every existing hard cap
/// (live depth, exposure headroom, max order size) still applies exactly
/// as it did before this wrapper existed.
#[allow(clippy::too_many_arguments)]
pub fn allocate_opportunity_capital(
    account_available_capital: Decimal,
    live_depth: Size,
    current_market_exposure: Decimal,
    base_risk_fraction: Decimal,
    opportunity_ev_score: Decimal,
    limits: &RiskLimits,
) -> Size {
    let ev_factor = opportunity_ev_score.clamp(Decimal::ZERO, Decimal::ONE);
    let effective_fraction = base_risk_fraction * ev_factor;
    spreadforge_risk::position_size(
        account_available_capital,
        live_depth,
        current_market_exposure,
        effective_fraction,
        limits,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn limits(max_event_exposure: Decimal) -> RiskLimits {
        RiskLimits {
            max_order_size: Size::new(dec!(1000)).unwrap(),
            max_per_market_exposure: dec!(5000),
            max_per_event_exposure: max_event_exposure,
            max_unhedged_notional: dec!(10000),
            max_unhedged_seconds: 30,
            max_concurrent_arb_trades: 5,
            max_open_orders: 20,
            daily_loss_limit: dec!(2000),
        }
    }

    fn input(
        id: AccountId,
        enabled: bool,
        balance: Decimal,
        max_event_exposure: Decimal,
    ) -> AccountAllocationInput {
        AccountAllocationInput {
            account_id: id,
            enabled,
            current_balance: balance,
            risk_limits: limits(max_event_exposure),
        }
    }

    #[test]
    fn manual_allocation_within_budget_is_applied_verbatim() {
        let a = AccountId::new_v4();
        let b = AccountId::new_v4();
        let accounts = vec![
            input(a, true, Decimal::ZERO, dec!(10000)),
            input(b, true, Decimal::ZERO, dec!(10000)),
        ];
        let mut explicit = HashMap::new();
        explicit.insert(a, dec!(3000));
        explicit.insert(b, dec!(2000));

        let result = allocate_to_accounts(
            dec!(10000),
            &accounts,
            &AllocationMode::Manual(explicit.clone()),
        )
        .unwrap();
        assert_eq!(result, explicit);
    }

    #[test]
    fn manual_allocation_exceeding_total_capital_is_rejected() {
        let a = AccountId::new_v4();
        let accounts = vec![input(a, true, Decimal::ZERO, dec!(10000))];
        let mut explicit = HashMap::new();
        explicit.insert(a, dec!(15000));

        let err = allocate_to_accounts(dec!(10000), &accounts, &AllocationMode::Manual(explicit))
            .unwrap_err();
        assert!(matches!(err, AllocationError::ExceedsTotalCapital { .. }));
    }

    #[test]
    fn manual_allocation_to_an_unknown_account_is_rejected() {
        let a = AccountId::new_v4();
        let unknown = AccountId::new_v4();
        let accounts = vec![input(a, true, Decimal::ZERO, dec!(10000))];
        let mut explicit = HashMap::new();
        explicit.insert(unknown, dec!(1000));

        let err = allocate_to_accounts(dec!(10000), &accounts, &AllocationMode::Manual(explicit))
            .unwrap_err();
        assert!(matches!(err, AllocationError::UnknownAccount(id) if id == unknown));
    }

    #[test]
    fn manual_allocation_with_negative_amount_is_rejected() {
        let a = AccountId::new_v4();
        let accounts = vec![input(a, true, Decimal::ZERO, dec!(10000))];
        let mut explicit = HashMap::new();
        explicit.insert(a, dec!(-500));

        let err = allocate_to_accounts(dec!(10000), &accounts, &AllocationMode::Manual(explicit))
            .unwrap_err();
        assert!(matches!(err, AllocationError::NegativeAmount(id) if id == a));
    }

    #[test]
    fn automatic_allocation_splits_proportionally_to_risk_budget() {
        let a = AccountId::new_v4();
        let b = AccountId::new_v4();
        // a's budget is 2x b's -> a should get 2x b's allocation.
        let accounts = vec![
            input(a, true, Decimal::ZERO, dec!(20000)),
            input(b, true, Decimal::ZERO, dec!(10000)),
        ];

        let result =
            allocate_to_accounts(dec!(9000), &accounts, &AllocationMode::Automatic).unwrap();
        assert_eq!(result[&a], dec!(6000));
        assert_eq!(result[&b], dec!(3000));
    }

    #[test]
    fn automatic_allocation_skips_disabled_accounts() {
        let a = AccountId::new_v4();
        let b = AccountId::new_v4();
        let accounts = vec![
            input(a, true, Decimal::ZERO, dec!(10000)),
            input(b, false, Decimal::ZERO, dec!(10000)),
        ];

        let result =
            allocate_to_accounts(dec!(5000), &accounts, &AllocationMode::Automatic).unwrap();
        assert_eq!(result[&a], dec!(5000));
        assert!(!result.contains_key(&b));
    }

    #[test]
    fn automatic_allocation_favors_accounts_with_more_headroom() {
        let a = AccountId::new_v4();
        let b = AccountId::new_v4();
        // Same budget, but b already has more deployed -> a gets more of the new capital.
        let accounts = vec![
            input(a, true, Decimal::ZERO, dec!(10000)),
            input(b, true, dec!(8000), dec!(10000)),
        ];

        let result =
            allocate_to_accounts(dec!(6000), &accounts, &AllocationMode::Automatic).unwrap();
        assert!(result[&a] > result[&b]);
    }

    #[test]
    fn automatic_allocation_gives_a_fully_utilized_account_nothing() {
        let a = AccountId::new_v4();
        let accounts = vec![input(a, true, dec!(10000), dec!(10000))]; // balance == budget
        let result =
            allocate_to_accounts(dec!(5000), &accounts, &AllocationMode::Automatic).unwrap();
        assert!(!result.contains_key(&a));
    }

    #[test]
    fn automatic_allocation_with_no_eligible_accounts_returns_empty() {
        let a = AccountId::new_v4();
        let accounts = vec![input(a, false, Decimal::ZERO, dec!(10000))];
        let result =
            allocate_to_accounts(dec!(5000), &accounts, &AllocationMode::Automatic).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn opportunity_allocation_scales_with_ev_score() {
        let limits = limits(dec!(5000));
        let low_ev = allocate_opportunity_capital(
            dec!(10000),
            Size::new(dec!(100000)).unwrap(),
            Decimal::ZERO,
            dec!(0.1),
            dec!(0.2),
            &limits,
        );
        let high_ev = allocate_opportunity_capital(
            dec!(10000),
            Size::new(dec!(100000)).unwrap(),
            Decimal::ZERO,
            dec!(0.1),
            dec!(1.0),
            &limits,
        );
        assert!(high_ev.raw() > low_ev.raw());
    }

    #[test]
    fn opportunity_allocation_ev_score_never_exceeds_the_base_fraction_cap() {
        let limits = limits(dec!(5000));
        // ev_score > 1.0 must clamp, not amplify size beyond base_risk_fraction's own result.
        let capped = allocate_opportunity_capital(
            dec!(10000),
            Size::new(dec!(100000)).unwrap(),
            Decimal::ZERO,
            dec!(0.1),
            dec!(5.0),
            &limits,
        );
        let base = allocate_opportunity_capital(
            dec!(10000),
            Size::new(dec!(100000)).unwrap(),
            Decimal::ZERO,
            dec!(0.1),
            dec!(1.0),
            &limits,
        );
        assert_eq!(capped.raw(), base.raw());
    }

    #[test]
    fn opportunity_allocation_still_respects_live_depth_and_exposure_caps() {
        // Same guarantees position_size already had - this wrapper must not
        // weaken them.
        let limits = limits(dec!(5000));
        let thin_depth = Size::new(dec!(2)).unwrap();
        let size = allocate_opportunity_capital(
            dec!(1_000_000),
            thin_depth,
            Decimal::ZERO,
            dec!(0.5),
            dec!(1.0),
            &limits,
        );
        assert_eq!(size.raw(), dec!(2));
    }
}
