//! REST snapshot client: `GET /book` (single token) and `POST /books`
//! (batch, up to 500 tokens per docs.polymarket.com). Used for initial
//! bootstrap and for resync whenever the WS feed can't be trusted (initial
//! connect, reconnect after drop, or staleness timeout) - see
//! docs/polymarket-api-notes.md for why this replaces exchange-provided
//! sequence-number gap detection, which Polymarket's WS feed doesn't expose.

use crate::wire::OrderBookSummary;
use serde::Serialize;
use spreadforge_common::{Result, SpreadForgeError, TokenId};

pub const DEFAULT_CLOB_REST_URL: &str = "https://clob.polymarket.com";

#[derive(Debug, Serialize)]
struct BooksRequestItem {
    token_id: String,
}

fn io_err(context: &str, err: impl std::fmt::Display) -> SpreadForgeError {
    tracing::warn!(error = %err, context, "REST snapshot request failed");
    SpreadForgeError::FeedIo(format!("{context}: {err}"))
}

pub struct RestSnapshotClient {
    http: reqwest::Client,
    base_url: String,
}

impl RestSnapshotClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into(),
        }
    }

    pub async fn get_book(&self, token_id: &TokenId) -> Result<OrderBookSummary> {
        let url = format!("{}/book", self.base_url);
        let resp = self
            .http
            .get(url)
            .query(&[("token_id", token_id.as_str())])
            .send()
            .await
            .map_err(|e| io_err("GET /book", e))?
            .error_for_status()
            .map_err(|e| io_err("GET /book status", e))?;
        resp.json::<OrderBookSummary>()
            .await
            .map_err(|e| io_err("GET /book decode", e))
    }

    /// Batch snapshot fetch, chunked to Polymarket's documented 500-token
    /// per-request cap.
    pub async fn get_books(&self, token_ids: &[TokenId]) -> Result<Vec<OrderBookSummary>> {
        const MAX_BATCH: usize = 500;
        let mut out = Vec::with_capacity(token_ids.len());
        for chunk in token_ids.chunks(MAX_BATCH) {
            let body: Vec<BooksRequestItem> = chunk
                .iter()
                .map(|t| BooksRequestItem {
                    token_id: t.as_str().to_string(),
                })
                .collect();
            let url = format!("{}/books", self.base_url);
            let resp = self
                .http
                .post(url)
                .json(&body)
                .send()
                .await
                .map_err(|e| io_err("POST /books", e))?
                .error_for_status()
                .map_err(|e| io_err("POST /books status", e))?;
            let mut page = resp
                .json::<Vec<OrderBookSummary>>()
                .await
                .map_err(|e| io_err("POST /books decode", e))?;
            out.append(&mut page);
        }
        Ok(out)
    }
}
