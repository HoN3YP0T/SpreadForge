-- Initial schema: opportunities, orders, fills, trades, latency history,
-- reconciliation corrections, daily P&L, and versioned parameter files.
--
-- After this migration, schema changes require explicit sign-off (see the
-- project's Action Boundaries) - this is not a place for speculative
-- columns. Requires PostgreSQL 13+ (gen_random_uuid() is built in).

-- Every relationship config version the Python discovery/validation
-- pipeline has produced (see spreadforge/validation/config_writer.py).
-- Relationships themselves stay in the JSON config files, not the DB -
-- this table only tracks which versions have been seen, for joins and
-- for auditing which version was live when a trade happened.
CREATE TABLE relationships_config_versions (
    config_version      TEXT PRIMARY KEY,
    generated_at         TIMESTAMPTZ NOT NULL,
    relationship_count   INTEGER NOT NULL,
    tradable_count       INTEGER NOT NULL,
    loaded_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Every arb opportunity the Rust arb crate detected, whether or not it was
-- acted on.
CREATE TABLE opportunities (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    relationship_id         TEXT NOT NULL,
    config_version          TEXT NOT NULL REFERENCES relationships_config_versions(config_version),
    detected_at             TIMESTAMPTZ NOT NULL,
    probe_size              NUMERIC(20,6) NOT NULL,
    total_leg_cost          NUMERIC(20,6) NOT NULL,
    fees                    NUMERIC(20,6) NOT NULL,
    slippage_buffer         NUMERIC(20,6) NOT NULL,
    safety_buffer           NUMERIC(20,6) NOT NULL,
    settlement_value_total  NUMERIC(20,6) NOT NULL,
    net_edge                NUMERIC(20,6) NOT NULL,
    acted_on                BOOLEAN NOT NULL DEFAULT FALSE,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_opportunities_relationship ON opportunities(relationship_id);
CREATE INDEX idx_opportunities_detected_at ON opportunities(detected_at);

-- One row per execution state machine instance (Rust execution::ExecutionMachine).
CREATE TABLE trades (
    id                UUID PRIMARY KEY,
    relationship_id   TEXT NOT NULL,
    config_version    TEXT NOT NULL REFERENCES relationships_config_versions(config_version),
    opportunity_id    UUID REFERENCES opportunities(id),
    mode              TEXT NOT NULL CHECK (mode IN ('DISCOVERY','MONITOR','PAPER','SHADOW','LIVE')),
    final_state       TEXT NOT NULL CHECK (final_state IN (
                           'COMPLETE','REJECTED_PRE_TRADE','CANCELLED',
                           'LEG1_TIMED_OUT','UNWOUND','UNWIND_FAILED'
                       )),
    notional          NUMERIC(20,6) NOT NULL,
    realized_pnl      NUMERIC(20,6),
    opened_at         TIMESTAMPTZ NOT NULL,
    closed_at         TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_trades_relationship ON trades(relationship_id);
CREATE INDEX idx_trades_opened_at ON trades(opened_at);
CREATE INDEX idx_trades_final_state ON trades(final_state);

-- One row per leg order submitted to the exchange.
CREATE TABLE orders (
    id                TEXT PRIMARY KEY, -- exchange-assigned order id
    trade_id          UUID NOT NULL REFERENCES trades(id),
    leg               SMALLINT NOT NULL CHECK (leg IN (1,2)),
    token_id          TEXT NOT NULL,
    side              TEXT NOT NULL CHECK (side IN ('BUY','SELL')),
    order_type        TEXT NOT NULL CHECK (order_type IN ('GTC','GTD','FOK','FAK')),
    requested_price   NUMERIC(10,6) NOT NULL,
    requested_size    NUMERIC(20,6) NOT NULL,
    status            TEXT NOT NULL,
    submitted_at      TIMESTAMPTZ NOT NULL,
    acked_at          TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_orders_trade ON orders(trade_id);
CREATE INDEX idx_orders_token ON orders(token_id);

-- One row per fill (an order may have multiple partial fills).
CREATE TABLE fills (
    id           TEXT PRIMARY KEY, -- exchange-assigned trade/fill id
    order_id     TEXT NOT NULL REFERENCES orders(id),
    trade_id     UUID NOT NULL REFERENCES trades(id),
    token_id     TEXT NOT NULL,
    side         TEXT NOT NULL CHECK (side IN ('BUY','SELL')),
    price        NUMERIC(10,6) NOT NULL,
    size         NUMERIC(20,6) NOT NULL,
    fee          NUMERIC(20,6) NOT NULL DEFAULT 0,
    filled_at    TIMESTAMPTZ NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_fills_order ON fills(order_id);
CREATE INDEX idx_fills_trade ON fills(trade_id);

-- Per-stage latency timestamps (Rust execution::StageTimestamps), one row
-- per stage reached, so partial trades (e.g. rejected before leg2) still
-- have a complete latency record for the stages they did reach.
CREATE TABLE latency_stages (
    id                      BIGSERIAL PRIMARY KEY,
    trade_id                UUID NOT NULL REFERENCES trades(id),
    stage                   TEXT NOT NULL CHECK (stage IN (
                                 'feed','detection','risk_check',
                                 'leg1_submit','leg1_ack','leg1_fill',
                                 'leg2_submit','leg2_ack','leg2_fill','completed'
                             )),
    recorded_at             TIMESTAMPTZ NOT NULL,
    latency_ms_since_feed   BIGINT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_latency_trade ON latency_stages(trade_id);

-- Durable audit trail of every reconciliation correction (Rust
-- recon::Correction) - "log every correction" per the reconciliation spec.
CREATE TABLE reconciliation_corrections (
    id                 BIGSERIAL PRIMARY KEY,
    checked_at         TIMESTAMPTZ NOT NULL,
    correction_type    TEXT NOT NULL CHECK (correction_type IN (
                            'ADD_MISSING_ORDER','REMOVE_STALE_ORDER','POSITION_CORRECTED'
                        )),
    order_id           TEXT,
    token_id           TEXT,
    local_was          NUMERIC(20,6),
    corrected_to       NUMERIC(20,6),
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_recon_checked_at ON reconciliation_corrections(checked_at);

-- Daily P&L rollup, computed by the Python analytics job from trades/fills
-- (not written directly by the hot path).
CREATE TABLE daily_pnl (
    trade_date      DATE PRIMARY KEY,
    realized_pnl    NUMERIC(20,6) NOT NULL,
    trade_count     INTEGER NOT NULL,
    win_count       INTEGER NOT NULL,
    loss_count      INTEGER NOT NULL,
    computed_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Versioned parameter files the optimizer (Phase 8) produces and the
-- config/limits files Rust reads (Phase 4/6/10). Stored here for audit
-- history and cross-session visibility; the authoritative copy Rust loads
-- at startup is still the file on disk, matching "never a live write into
-- Rust's runtime state."
CREATE TABLE parameter_versions (
    version         TEXT PRIMARY KEY,
    param_kind      TEXT NOT NULL CHECK (param_kind IN ('ARB_PARAMS','RISK_LIMITS')),
    generated_at    TIMESTAMPTZ NOT NULL,
    generated_by    TEXT NOT NULL DEFAULT 'optimizer',
    params          JSONB NOT NULL,
    notes           TEXT
);
