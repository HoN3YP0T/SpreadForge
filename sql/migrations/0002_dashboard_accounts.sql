-- Multi-account dashboard extension. Additive to 0001's schema - no
-- existing table is altered. Credential columns store ciphertext + nonce
-- only (see rust/accounts/src/secrets.rs); nothing here can hold a
-- plaintext secret.

CREATE TABLE accounts (
    id                   UUID PRIMARY KEY,
    label                TEXT NOT NULL,
    mode                 TEXT NOT NULL CHECK (mode IN ('PAPER','LIVE')),
    enabled              BOOLEAN NOT NULL DEFAULT TRUE,
    capital_allocation   NUMERIC(20,6) NOT NULL DEFAULT 0,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One row per account's encrypted API credentials. api_key_masked is the
-- only identifying material ever safe to display - it is NOT derived from
-- the ciphertext at read time by any consumer outside the signing code
-- path; it's computed once at write time and stored redundantly so no
-- decrypt is ever needed just to render a masked identifier.
CREATE TABLE account_credentials (
    account_id           UUID PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    api_key_ciphertext    TEXT NOT NULL,
    api_key_nonce         TEXT NOT NULL,
    api_key_masked        TEXT NOT NULL,
    api_secret_ciphertext TEXT NOT NULL,
    api_secret_nonce      TEXT NOT NULL,
    api_passphrase_ciphertext TEXT NOT NULL,
    api_passphrase_nonce  TEXT NOT NULL,
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Per-account risk limits - the same RiskLimits shape Phase 6 already
-- defines (rust/risk/src/limits.rs), one row per account rather than one
-- global file, still enforced by the same risk::pre_trade_check code path.
CREATE TABLE account_risk_limits (
    account_id              UUID PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    max_order_size           NUMERIC(20,6) NOT NULL,
    max_per_market_exposure  NUMERIC(20,6) NOT NULL,
    max_per_event_exposure   NUMERIC(20,6) NOT NULL,
    max_unhedged_notional    NUMERIC(20,6) NOT NULL,
    max_unhedged_seconds     INTEGER NOT NULL,
    max_concurrent_arb_trades INTEGER NOT NULL,
    max_open_orders          INTEGER NOT NULL,
    daily_loss_limit         NUMERIC(20,6) NOT NULL,
    updated_at                TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Capital allocation history (Step 2) - every allocation run, manual or
-- automatic, produces one row per account so allocation decisions are
-- auditable over time, not just the current snapshot.
CREATE TABLE capital_allocations (
    id              BIGSERIAL PRIMARY KEY,
    account_id      UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    allocated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    mode            TEXT NOT NULL CHECK (mode IN ('MANUAL','AUTOMATIC')),
    amount          NUMERIC(20,6) NOT NULL,
    total_capital   NUMERIC(20,6) NOT NULL,
    reason          TEXT
);
CREATE INDEX idx_capital_allocations_account ON capital_allocations(account_id);

-- Every dashboard command, whatever its outcome - the audit trail step 4
-- requires (actor, timestamp, versioned, logged unconditionally, success
-- or a specific rejection reason).
CREATE TABLE dashboard_commands (
    id               BIGSERIAL PRIMARY KEY,
    command_version  INTEGER NOT NULL,
    command_type     TEXT NOT NULL,
    account_id       UUID REFERENCES accounts(id),
    actor            TEXT NOT NULL,
    payload          JSONB NOT NULL,
    accepted         BOOLEAN NOT NULL,
    rejection_reason TEXT,
    issued_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_dashboard_commands_account ON dashboard_commands(account_id);
CREATE INDEX idx_dashboard_commands_issued_at ON dashboard_commands(issued_at);

-- Bus events persisted for history/replay in the dashboard (the live path
-- is the WebSocket stream, not this table - this is the durable record a
-- Postgres-writer bus subscriber produces, independent of and never
-- required by the hot path itself).
CREATE TABLE bus_events (
    id           BIGSERIAL PRIMARY KEY,
    event_type   TEXT NOT NULL,
    account_id   UUID REFERENCES accounts(id),
    payload      JSONB NOT NULL,
    occurred_at  TIMESTAMPTZ NOT NULL,
    recorded_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_bus_events_type ON bus_events(event_type);
CREATE INDEX idx_bus_events_occurred_at ON bus_events(occurred_at);
CREATE INDEX idx_bus_events_account ON bus_events(account_id);

-- trades/orders/fills/opportunities (0001) gain an optional account_id so
-- multi-account activity can be attributed and isolated in queries,
-- without breaking any existing single-account row (NULL = pre-multi-account
-- or account-agnostic).
ALTER TABLE trades ADD COLUMN account_id UUID REFERENCES accounts(id);
CREATE INDEX idx_trades_account ON trades(account_id);
