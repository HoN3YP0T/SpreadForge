//! Authenticated REST client for reconciliation reads (`GET /data/orders`,
//! `GET /data/trades`). Read-only - reconciliation never places or cancels
//! orders itself, it only compares and corrects local state.

use crate::auth::{sign_request, ApiCreds};
use crate::wire::{ExchangeOrder, ExchangeTrade};
use spreadforge_common::{Result, SpreadForgeError};

pub const DEFAULT_CLOB_REST_URL: &str = "https://clob.polymarket.com";

pub struct ReconClient {
    http: reqwest::Client,
    base_url: String,
    creds: ApiCreds,
    address: String,
}

impl ReconClient {
    pub fn new(base_url: impl Into<String>, creds: ApiCreds, address: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into(),
            creds,
            address: address.into(),
        }
    }

    async fn authed_get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let timestamp = chrono::Utc::now().timestamp();
        let headers = sign_request(&self.creds, &self.address, "GET", path, "", timestamp)
            .map_err(|e| SpreadForgeError::FeedIo(format!("L2 signing failed: {e}")))?;

        let url = format!("{}{path}", self.base_url);
        let resp = self
            .http
            .get(url)
            .header("POLY_ADDRESS", headers.poly_address)
            .header("POLY_SIGNATURE", headers.poly_signature)
            .header("POLY_TIMESTAMP", headers.poly_timestamp)
            .header("POLY_API_KEY", headers.poly_api_key)
            .header("POLY_PASSPHRASE", headers.poly_passphrase)
            .send()
            .await
            .map_err(|e| SpreadForgeError::FeedIo(format!("GET {path}: {e}")))?
            .error_for_status()
            .map_err(|e| SpreadForgeError::FeedIo(format!("GET {path} status: {e}")))?;

        resp.json::<T>()
            .await
            .map_err(|e| SpreadForgeError::FeedIo(format!("GET {path} decode: {e}")))
    }

    pub async fn get_orders(&self) -> Result<Vec<ExchangeOrder>> {
        self.authed_get("/data/orders").await
    }

    pub async fn get_trades(&self) -> Result<Vec<ExchangeTrade>> {
        self.authed_get("/data/trades").await
    }
}
