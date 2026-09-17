//! hotpath: mode selection + LIVE-mode startup gating (Phase 10).
//!
//! Full pipeline orchestration (wiring feed -> book -> arb -> execution ->
//! risk -> recon into one running loop) is beyond this phase's scope - see
//! the project's phase list. What this binary does today is exactly what
//! Phase 10 asks for: pick a mode from an explicit flag, and refuse to
//! reach LIVE mode without both --confirm-live and a validly signed
//! risk-limits file. This project never enables LIVE mode itself.

use std::path::PathBuf;

use clap::Parser;
use spreadforge_common::Mode;
use spreadforge_risk::{gate_startup, SignedRiskLimits, StartupError};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum ModeArg {
    Discovery,
    Monitor,
    Paper,
    Shadow,
    Live,
}

impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Discovery => Mode::Discovery,
            ModeArg::Monitor => Mode::Monitor,
            ModeArg::Paper => Mode::Paper,
            ModeArg::Shadow => Mode::Shadow,
            ModeArg::Live => Mode::Live,
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "hotpath", about = "SpreadForge Rust hot path")]
struct Cli {
    /// Operating mode. LIVE requires --confirm-live and a signed risk-limits file.
    #[arg(
        long,
        value_enum,
        env = "SPREADFORGE_MODE",
        default_value = "discovery"
    )]
    mode: ModeArg,

    /// Required (alongside a signed risk-limits file) to start in LIVE mode.
    /// This flag alone is never sufficient.
    #[arg(long, default_value_t = false)]
    confirm_live: bool,

    /// Path to a signed risk-limits JSON file (see
    /// spreadforge_risk::live_gate::SignedRiskLimits). Required for LIVE mode.
    #[arg(long, env = "SPREADFORGE_RISK_LIMITS_FILE")]
    risk_limits_file: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    let mode: Mode = cli.mode.into();

    let signed_limits: Option<SignedRiskLimits> = match &cli.risk_limits_file {
        Some(path) => {
            let contents = std::fs::read_to_string(path).map_err(|e| {
                anyhow::anyhow!("failed to read risk-limits file {}: {e}", path.display())
            })?;
            Some(serde_json::from_str(&contents).map_err(|e| {
                anyhow::anyhow!("failed to parse risk-limits file {}: {e}", path.display())
            })?)
        }
        None => None,
    };

    // Never logged, never printed - read once, used only for verification.
    let signing_key = std::env::var("SPREADFORGE_RISK_SIGNING_KEY").unwrap_or_default();

    match gate_startup(
        mode,
        cli.confirm_live,
        signed_limits.as_ref(),
        signing_key.as_bytes(),
    ) {
        Ok(()) => {
            tracing::info!(mode = ?mode, "startup gate passed");
        }
        Err(StartupError::ConfirmFlagMissing) => {
            eprintln!("refusing to start: LIVE mode requires --confirm-live");
            std::process::exit(1);
        }
        Err(StartupError::SignedLimitsMissing) => {
            eprintln!("refusing to start: LIVE mode requires a signed risk-limits file (--risk-limits-file)");
            std::process::exit(1);
        }
        Err(StartupError::SignatureInvalid) => {
            eprintln!("refusing to start: risk-limits file failed signature verification");
            std::process::exit(1);
        }
    }

    println!(
        "spreadforge hotpath: mode={mode:?} - startup gate passed. \
         Full feed/arb/execution/risk/recon pipeline wiring is beyond Phase 10's scope."
    );
    Ok(())
}
