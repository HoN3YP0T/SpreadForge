# SQL migrations

Ordered, numbered migrations (`0001_*.sql`, `0002_*.sql`, ...) applied in sequence.
The initial schema (opportunities, orders, fills, P&L, latency history) lands in
Phase 8 per the build plan; this directory is scaffolded here so both the Rust
`recon` crate and the Python cold path can agree on a single migration path from
day one.

After Phase 8's initial migration, schema changes require explicit sign-off
(see project Action Boundaries) — this is not a place for speculative columns.
