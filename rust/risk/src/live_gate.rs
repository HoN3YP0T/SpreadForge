//! LIVE-mode startup gating: a signed risk-limits file AND an explicit
//! `--confirm-live` flag must both be present before `Mode::Live` is
//! allowed to start. Neither alone is sufficient, and every other mode is
//! ungated (they never place real orders, so there's nothing to gate).
//!
//! "Signed" here means HMAC-SHA256 over the canonical JSON encoding of the
//! `RiskLimits`, keyed by an operator-held signing key that never appears
//! in the risk-limits file itself. This is an operational sign-off
//! mechanism (a human with the signing key deliberately approved these
//! exact limits for live trading), not a blockchain/wallet signature -
//! this project has no approved EIP-712 signing dependency (see
//! execution/gateway.rs's note), and none is needed for this purpose.

use crate::limits::RiskLimits;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use spreadforge_common::Mode;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedRiskLimits {
    pub limits: RiskLimits,
    pub signature: String,
    pub signed_by: String,
    pub signed_at: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SigningError {
    #[error("HMAC key setup failed: {0}")]
    KeySetup(String),
}

fn canonical_bytes(limits: &RiskLimits) -> Vec<u8> {
    // serde_json field order follows struct declaration order and is
    // therefore stable for a fixed RiskLimits shape, making this safe to
    // use as the signed payload.
    serde_json::to_vec(limits).expect("RiskLimits serialization cannot fail")
}

pub fn sign_risk_limits(
    limits: RiskLimits,
    signed_by: impl Into<String>,
    signed_at: impl Into<String>,
    signing_key: &[u8],
) -> Result<SignedRiskLimits, SigningError> {
    let mut mac = HmacSha256::new_from_slice(signing_key)
        .map_err(|e| SigningError::KeySetup(e.to_string()))?;
    mac.update(&canonical_bytes(&limits));
    let signature = STANDARD.encode(mac.finalize().into_bytes());

    Ok(SignedRiskLimits {
        limits,
        signature,
        signed_by: signed_by.into(),
        signed_at: signed_at.into(),
    })
}

pub fn verify_signed_risk_limits(signed: &SignedRiskLimits, signing_key: &[u8]) -> bool {
    let Ok(mut mac) = HmacSha256::new_from_slice(signing_key) else {
        return false;
    };
    mac.update(&canonical_bytes(&signed.limits));
    let expected = STANDARD.encode(mac.finalize().into_bytes());
    // Constant-time-ish comparison isn't critical here (this runs once at
    // process startup against a local file, not per-request against an
    // attacker-controlled input), but there's no reason not to use it.
    use subtle_compare::eq as ct_eq;
    ct_eq(expected.as_bytes(), signed.signature.as_bytes())
}

// Tiny local constant-time byte comparison so this file doesn't need a new
// dependency just for one equality check.
mod subtle_compare {
    pub fn eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartupError {
    #[error("LIVE mode requires --confirm-live")]
    ConfirmFlagMissing,
    #[error("LIVE mode requires a signed risk-limits file, none was provided")]
    SignedLimitsMissing,
    #[error("signed risk-limits file failed signature verification")]
    SignatureInvalid,
}

/// The single gate every startup path must go through. Returns `Ok(())`
/// when it's safe to proceed in `mode`; on `Err`, the caller must not
/// start - there is no partial/degraded LIVE start.
pub fn gate_startup(
    mode: Mode,
    confirm_live: bool,
    signed_limits: Option<&SignedRiskLimits>,
    signing_key: &[u8],
) -> Result<(), StartupError> {
    if !mode.is_live() {
        return Ok(());
    }

    if !confirm_live {
        return Err(StartupError::ConfirmFlagMissing);
    }

    let signed = signed_limits.ok_or(StartupError::SignedLimitsMissing)?;
    if !verify_signed_risk_limits(signed, signing_key) {
        return Err(StartupError::SignatureInvalid);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use spreadforge_common::Size;

    fn limits() -> RiskLimits {
        RiskLimits {
            max_order_size: Size::new(dec!(1000)).unwrap(),
            max_per_market_exposure: dec!(5000),
            max_per_event_exposure: dec!(15000),
            max_unhedged_notional: dec!(10000),
            max_unhedged_seconds: 30,
            max_concurrent_arb_trades: 5,
            max_open_orders: 20,
            daily_loss_limit: dec!(2000),
        }
    }

    fn key() -> &'static [u8] {
        b"test-signing-key-do-not-use-in-prod"
    }

    #[test]
    fn every_non_live_mode_starts_with_no_flag_and_no_file() {
        for mode in [Mode::Discovery, Mode::Monitor, Mode::Paper, Mode::Shadow] {
            assert!(gate_startup(mode, false, None, key()).is_ok());
        }
    }

    #[test]
    fn live_refuses_to_start_with_neither_flag_nor_file() {
        let err = gate_startup(Mode::Live, false, None, key()).unwrap_err();
        assert_eq!(err, StartupError::ConfirmFlagMissing);
    }

    #[test]
    fn live_refuses_to_start_with_flag_but_no_file() {
        let err = gate_startup(Mode::Live, true, None, key()).unwrap_err();
        assert_eq!(err, StartupError::SignedLimitsMissing);
    }

    #[test]
    fn live_refuses_to_start_with_file_but_no_flag() {
        let signed =
            sign_risk_limits(limits(), "ops@example.com", "2026-01-01T00:00:00Z", key()).unwrap();
        let err = gate_startup(Mode::Live, false, Some(&signed), key()).unwrap_err();
        assert_eq!(err, StartupError::ConfirmFlagMissing);
    }

    #[test]
    fn live_refuses_to_start_with_a_tampered_signed_file() {
        let mut signed =
            sign_risk_limits(limits(), "ops@example.com", "2026-01-01T00:00:00Z", key()).unwrap();
        signed.limits.max_order_size = Size::new(dec!(999_999)).unwrap(); // tampered after signing
        let err = gate_startup(Mode::Live, true, Some(&signed), key()).unwrap_err();
        assert_eq!(err, StartupError::SignatureInvalid);
    }

    #[test]
    fn live_refuses_to_start_with_wrong_signing_key() {
        let signed =
            sign_risk_limits(limits(), "ops@example.com", "2026-01-01T00:00:00Z", key()).unwrap();
        let err = gate_startup(Mode::Live, true, Some(&signed), b"wrong-key").unwrap_err();
        assert_eq!(err, StartupError::SignatureInvalid);
    }

    #[test]
    fn live_starts_only_with_both_flag_and_a_validly_signed_file() {
        let signed =
            sign_risk_limits(limits(), "ops@example.com", "2026-01-01T00:00:00Z", key()).unwrap();
        assert!(gate_startup(Mode::Live, true, Some(&signed), key()).is_ok());
    }

    #[test]
    fn verify_rejects_a_signature_produced_with_a_different_key() {
        let signed =
            sign_risk_limits(limits(), "ops@example.com", "2026-01-01T00:00:00Z", key()).unwrap();
        assert!(!verify_signed_risk_limits(&signed, b"another-key"));
    }
}
