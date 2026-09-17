//! Multi-account state: per-account model, encrypted-at-rest credentials,
//! and (allocator.rs) capital allocation. RAM-only state, reusing
//! `spreadforge_risk`'s types unchanged so hard limits stay enforced by
//! exactly one code path regardless of how many accounts exist.

pub mod model;
pub mod secrets;

pub use model::{
    Account, AccountBalances, AccountContext, AccountCredentials, AccountCredentialsMasked,
    AccountError, AccountMode, AccountRegistry,
};
pub use secrets::{mask_secret, EncryptedSecret, SecretsError, SecretsManager};
