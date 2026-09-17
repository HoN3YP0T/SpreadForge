"""FastAPI orchestration layer for the SpreadForge dashboard.

This service NEVER mutates Rust hot-path or account state directly - every
state change goes through dashboard-bridge's POST /command (the single
validated, atomic, audited path). This service's own job is: validate
request shape, forward to the bridge, log the round trip, relay the
bridge's live event stream to browser clients, and serve historical
analytics by calling the existing python/spreadforge/analytics module
directly (never recomputing those figures differently).
"""

__version__ = "0.1.0"
