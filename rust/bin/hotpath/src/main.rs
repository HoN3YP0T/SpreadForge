//! hotpath: mode selection, LIVE-mode startup gating (Phase 10), and -
//! when `--relationships-file` is given - the orchestrator loop that
//! actually wires feed -> arb -> risk -> execution together (see
//! `spreadforge_orchestrator` and `docs/complete-guide.md` Section 4).
//! Without that flag, every mode behaves exactly as before: pick a mode,
//! enforce the LIVE gate, print one line, exit. This project never
//! enables LIVE mode itself, and no real order gateway exists yet - LIVE
//! mode still refuses to actually trade even once the gate passes (see
//! below).
//!
//! The orchestrator loop itself lives in the `spreadforge-orchestrator`
//! crate, not here - `dashboard-bridge` embeds the same loop (its
//! `run_embedded`, alongside this binary's `run`), so it's a shared
//! library rather than code private to this binary.

use std::path::PathBuf;

use clap::Parser;
use rust_decimal::Decimal;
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
    /// spreadforge_risk::live_gate::SignedRiskLimits). Required for LIVE
    /// mode's gate; for MONITOR/PAPER/SHADOW's orchestrator loop, only
    /// the `.limits` field is used (the signature isn't checked outside
    /// the LIVE gate) - see docs/configuration-guide.md Section 4.
    #[arg(long, env = "SPREADFORGE_RISK_LIMITS_FILE")]
    risk_limits_file: Option<PathBuf>,

    /// Path to a relationships config file (written by
    /// `python -m spreadforge.discovery`, see docs/complete-guide.md
    /// Section 2.1). Providing this is what turns on the orchestrator
    /// loop for MONITOR/PAPER/SHADOW modes - without it, every mode
    /// behaves exactly as it did before this flag existed.
    #[arg(long)]
    relationships_file: Option<PathBuf>,

    /// Size (in shares) to probe each relationship at when checking for
    /// an opportunity, and the size actually traded if one's found.
    #[arg(long, default_value = "10")]
    probe_size: Decimal,

    /// Minimum net edge (USDC) required before an opportunity is acted
    /// on. See docs/complete-guide.md Section 2.3.
    #[arg(long, default_value = "0.01")]
    min_net_edge: Decimal,

    /// Taker fee rate (bps) assumed for markets whose own rate isn't in the
    /// relationships file (discovery records each market's real rate). The
    /// default is the highest documented Polymarket category rate (7%), so
    /// an unknown fee can never make an edge look bigger than it is.
    #[arg(long, default_value_t = spreadforge_orchestrator::CONSERVATIVE_DEFAULT_FEE_RATE_BPS)]
    fee_rate_bps: u32,

    /// Simulated starting capital (USDC) for the standalone PAPER account.
    /// Trades that would need more cash than the account has are refused.
    #[arg(long, default_value = "10000")]
    paper_capital: Decimal,

    /// Polymarket CLOB WebSocket URL. Same variable name documented (but
    /// previously unused) in .env.example.
    #[arg(long, env = "POLYMARKET_CLOB_WS_URL")]
    ws_url: Option<String>,

    /// Polymarket CLOB REST URL, for snapshot bootstrap/resync. Same
    /// variable name documented (but previously unused) in .env.example.
    #[arg(long, env = "POLYMARKET_CLOB_API_URL")]
    rest_url: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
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

    let Some(relationships_path) = &cli.relationships_file else {
        println!(
            "spreadforge hotpath: mode={mode:?} - startup gate passed. \
             Pass --relationships-file to actually run the orchestrator loop \
             (see docs/complete-guide.md Section 4); without it, this is only \
             the mode/LIVE-gate check."
        );
        return Ok(());
    };

    if matches!(mode, Mode::Discovery) {
        println!(
            "spreadforge hotpath: mode=Discovery - startup gate passed. \
             --relationships-file is ignored in DISCOVERY mode (no book/feed/execution \
             runs in this mode by design); use --mode monitor or --mode paper to use it."
        );
        return Ok(());
    }

    if mode.is_live() {
        eprintln!(
            "refusing to run the orchestrator loop in LIVE mode: the startup gate passed, \
             but no real signed-order gateway exists yet (see docs/complete-guide.md \
             Section 4.4) - this binary can never place a real order, by construction, \
             regardless of flags. Use --mode paper."
        );
        std::process::exit(1);
    }

    let relationships = spreadforge_orchestrator::load_relationships(relationships_path)?;
    let risk_limits = spreadforge_orchestrator::load_risk_limits(cli.risk_limits_file.as_deref())?;
    let probe_size = spreadforge_common::Size::new(cli.probe_size)
        .map_err(|e| anyhow::anyhow!("invalid --probe-size: {e}"))?;
    if probe_size.is_zero() {
        anyhow::bail!("--probe-size must be > 0");
    }
    if cli.paper_capital < Decimal::ZERO {
        anyhow::bail!("--paper-capital must be >= 0");
    }
    let strategy = spreadforge_orchestrator::StrategySettings {
        min_net_edge: cli.min_net_edge,
        ..Default::default()
    };

    let config = spreadforge_orchestrator::OrchestratorConfig {
        relationships,
        risk_limits,
        strategy,
        default_fee_rate_bps: cli.fee_rate_bps,
        probe_size,
        paper_capital: cli.paper_capital,
        ws_url: cli
            .ws_url
            .unwrap_or_else(|| spreadforge_orchestrator::DEFAULT_CLOB_WS_URL.to_string()),
        rest_url: cli
            .rest_url
            .unwrap_or_else(|| spreadforge_orchestrator::DEFAULT_CLOB_REST_URL.to_string()),
        execute_trades: matches!(mode, Mode::Paper | Mode::Shadow),
    };

    spreadforge_orchestrator::run(config).await
}
