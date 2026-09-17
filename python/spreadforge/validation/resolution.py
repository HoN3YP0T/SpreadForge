"""Resolution-rule fetch/diff helpers.

IMPORTANT: `text_similarity` below is a *signal*, never a validator. Nothing
in this module is allowed to set RelationshipStatus.TRADABLE on its own -
only `classify.py`'s structural checks (same condition_id, same negRisk
group) or an explicit human-curated entry (`curated.py`) can do that. Any
relationship whose only support is text similarity must be classified
NEEDS_REVIEW, per the project's explicit anti-fabrication requirement.
"""

from __future__ import annotations

from difflib import SequenceMatcher


def normalize(text: str) -> str:
    return " ".join(text.strip().lower().split())


def text_similarity(a: str, b: str) -> float:
    """Ratio in [0, 1]. Purely advisory - see module docstring."""
    return SequenceMatcher(None, normalize(a), normalize(b)).ratio()


def diff_resolution_text(a: str, b: str) -> str:
    """Human-readable unified-diff-like summary for a NEEDS_REVIEW note."""
    na, nb = normalize(a), normalize(b)
    if na == nb:
        return "identical resolution text"
    ratio = text_similarity(a, b)
    return f"resolution text differs (similarity={ratio:.2f}); manual review required"
