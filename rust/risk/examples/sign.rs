//! One-off utility: produces a signed risk-limits file for LIVE-mode
//! startup (see `live_gate.rs` and `docs/configuration-guide.md` Section
//! 4). This is the only thing in the repo that calls `sign_risk_limits`
//! outside of tests - there is no other tool for this yet.
//!
//! Usage:
//!   export SPREADFORGE_RISK_SIGNING_KEY="pick-a-real-long-random-key"
//!   cargo run -p spreadforge-risk --example sign -- "your-name-or-email"
//!
//! Edit the `RiskLimits` values below to numbers a human actually chose
//! on purpose before running this for real - these are placeholder
//! values, not a recommendation.

use rust_decimal::Decimal;
use spreadforge_common::Size;
use spreadforge_risk::{sign_risk_limits, RiskLimits};

fn main() {
    let limits = RiskLimits {
        max_order_size: Size::new(Decimal::from(1000)).unwrap(),
        max_per_market_exposure: Decimal::from(5000),
        max_per_event_exposure: Decimal::from(15000),
        max_unhedged_notional: Decimal::from(10000),
        max_unhedged_seconds: 30,
        max_concurrent_arb_trades: 5,
        max_open_orders: 20,
        daily_loss_limit: Decimal::from(2000),
    };

    let signed_by = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "unspecified-operator".to_string());
    let signing_key = std::env::var("SPREADFORGE_RISK_SIGNING_KEY")
        .expect("set SPREADFORGE_RISK_SIGNING_KEY first - see docs/configuration-guide.md");

    let signed = sign_risk_limits(
        limits,
        signed_by,
        chrono::Utc::now().to_rfc3339(),
        signing_key.as_bytes(),
    )
    .expect("signing cannot fail for a non-empty key");

    let out_path = "signed_risk_limits.json";
    std::fs::write(out_path, serde_json::to_string_pretty(&signed).unwrap())
        .expect("failed to write output file");
    println!("wrote {out_path}");
    println!(
        "keep SPREADFORGE_RISK_SIGNING_KEY safe and separate from this file - \
         the same key is required again at --mode live --confirm-live startup"
    );
}
