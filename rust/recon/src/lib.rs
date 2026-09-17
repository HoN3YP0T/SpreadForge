//! Reconciliation: periodic authenticated REST reads against exchange-
//! reported orders/trades, merged with local state built from the user WS
//! fill stream. On any mismatch, exchange state wins and local state is
//! corrected - never the reverse. Every correction is logged.

pub mod auth;
pub mod client;
pub mod emit;
pub mod local_state;
pub mod positions;
pub mod reconcile;
pub mod wire;

pub use auth::{sign_request, ApiCreds, L2Headers};
pub use client::ReconClient;
pub use emit::reconcile_emit;
pub use local_state::LocalSnapshot;
pub use positions::derive_positions_from_trades;
pub use reconcile::{apply_corrections, reconcile, Correction, ReconciliationReport};
