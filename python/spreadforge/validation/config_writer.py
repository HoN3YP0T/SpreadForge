"""Writes the versioned relationship config consumed by the Rust arb crate.

Versioning: the filename and the `version` field both carry a UTC timestamp
plus a short content hash, so the Rust side can log exactly which version it
loaded and cold-path/hot-path are never ambiguous about "current" config.
"""

from __future__ import annotations

import hashlib
import json
from datetime import datetime, timezone
from pathlib import Path

from spreadforge.validation.models import Relationship, RelationshipConfig


def _content_hash(relationships: list[Relationship]) -> str:
    payload = json.dumps(
        [r.model_dump(mode="json") for r in relationships], sort_keys=True
    ).encode()
    return hashlib.sha256(payload).hexdigest()[:12]


def build_config(relationships: list[Relationship]) -> RelationshipConfig:
    now = datetime.now(timezone.utc)
    version = f"{now.strftime('%Y%m%dT%H%M%SZ')}-{_content_hash(relationships)}"
    return RelationshipConfig(version=version, generated_at=now, relationships=relationships)


def write_config(config: RelationshipConfig, out_dir: str | Path) -> Path:
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    out_path = out_dir / f"relationships-{config.version}.json"
    out_path.write_text(config.model_dump_json(indent=2))

    latest_path = out_dir / "relationships-latest.json"
    latest_path.write_text(config.model_dump_json(indent=2))
    return out_path
