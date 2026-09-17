"""Writes the optimizer's tuned parameters as a versioned file for Rust to
load - never a live write into Rust's runtime state. Same pattern as
spreadforge/validation/config_writer.py.
"""

from __future__ import annotations

import hashlib
import json
from datetime import datetime, timezone
from pathlib import Path

from spreadforge.optimizer.params import ArbParams, RiskLimits


def _version_for(payload: dict) -> str:
    now = datetime.now(timezone.utc)
    content_hash = hashlib.sha256(json.dumps(payload, sort_keys=True).encode()).hexdigest()[:12]
    return f"{now.strftime('%Y%m%dT%H%M%SZ')}-{content_hash}"


def write_arb_params(params: ArbParams, out_dir: str | Path) -> Path:
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    payload = params.model_dump()
    version = _version_for(payload)
    out_path = out_dir / f"arb_params-{version}.json"
    out_path.write_text(json.dumps(payload, indent=2))
    (out_dir / "arb_params-latest.json").write_text(json.dumps(payload, indent=2))
    return out_path


def write_risk_limits(limits: RiskLimits, out_dir: str | Path) -> Path:
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    payload = limits.model_dump()
    version = _version_for(payload)
    out_path = out_dir / f"risk_limits-{version}.json"
    out_path.write_text(json.dumps(payload, indent=2))
    (out_dir / "risk_limits-latest.json").write_text(json.dumps(payload, indent=2))
    return out_path
