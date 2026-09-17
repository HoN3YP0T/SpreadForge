"""Relationship classification engine.

Three ways a relationship can reach TRADABLE, in order of how much trust
they require:

1. YES_NO_COMPLEMENT - structural, not textual. A single CLOB market's YES
   and NO tokens are complementary by construction of the CTF condition
   (exactly one resolves to 1, the other to 0). No text comparison involved.
2. MULTI_OUTCOME_EXHAUSTIVE - structural. Markets sharing the same
   `negRiskMarketID` are enforced mutually-exclusive-and-exhaustive by
   Polymarket's on-chain NegRiskAdapter, not by us reading prose. We still
   require every member market to expose non-empty resolution text (a
   sanity check that the group isn't malformed/stale) before marking it
   tradable.
3. VERIFIED_EQUIVALENT / VERIFIED_CONDITIONAL - only from an explicit
   human-curated record (see curated.py) naming a resolution_source and a
   verifier. There is no automatic path to these statuses.

Anything else - in particular any pair of markets whose resolution text is
merely *similar* - is emitted as NEEDS_REVIEW with the similarity score
attached as a diagnostic, never as the basis for TRADABLE.
"""

from __future__ import annotations

import uuid
from collections import defaultdict

from spreadforge.discovery.models import Market
from spreadforge.validation.curated import CuratedStore
from spreadforge.validation.models import Leg, Relationship, RelationshipStatus, RelationshipType
from spreadforge.validation.resolution import diff_resolution_text, text_similarity

TEXT_SIMILARITY_REVIEW_THRESHOLD = 0.60
_STOPWORDS = {
    "the", "a", "an", "will", "be", "by", "in", "on", "of", "to", "for",
    "is", "are", "this", "that", "and", "or", "at", "as",
}


def _rel_id() -> str:
    return f"rel_{uuid.uuid4().hex[:12]}"


def classify_yes_no_complements(markets: list[Market]) -> list[Relationship]:
    out = []
    for m in markets:
        if not (m.active and not m.closed and m.enable_order_book):
            continue
        yes_id, no_id = m.yes_token_id(), m.no_token_id()
        if not yes_id or not no_id:
            continue
        out.append(
            Relationship(
                id=_rel_id(),
                type=RelationshipType.YES_NO_COMPLEMENT,
                status=RelationshipStatus.TRADABLE,
                legs=[
                    Leg(token_id=yes_id, outcome="YES", market_condition_id=m.condition_id,
                        market_slug=m.slug),
                    Leg(token_id=no_id, outcome="NO", market_condition_id=m.condition_id,
                        market_slug=m.slug),
                ],
                settlement_value="1.0",
                resolution_source=m.resolution_text(),
                verification_notes=(
                    "structural: single CTF condition_id, YES/NO complementary by "
                    "construction; no text comparison performed"
                ),
            )
        )
    return out


def classify_multi_outcome_exhaustive(markets: list[Market]) -> list[Relationship]:
    groups: dict[str, list[Market]] = defaultdict(list)
    for m in markets:
        if m.neg_risk and m.neg_risk_market_id and m.active and not m.closed and m.enable_order_book:
            groups[m.neg_risk_market_id].append(m)

    out = []
    for group_id, group_markets in groups.items():
        if len(group_markets) < 2:
            continue
        missing_text = [m for m in group_markets if not m.resolution_text()]
        legs = []
        for m in group_markets:
            yes_id = m.yes_token_id()
            if yes_id is None:
                continue
            legs.append(
                Leg(token_id=yes_id, outcome="YES", market_condition_id=m.condition_id,
                    market_slug=m.slug)
            )
        if len(legs) < 2:
            continue

        if missing_text:
            status = RelationshipStatus.NEEDS_REVIEW
            notes = (
                f"negRiskMarketID={group_id} groups {len(group_markets)} markets, but "
                f"{len(missing_text)} have no fetchable resolution text; cannot verify"
            )
        else:
            status = RelationshipStatus.TRADABLE
            notes = (
                f"structural: shared negRiskMarketID={group_id} enforced "
                "mutually-exclusive-and-exhaustive by Polymarket's on-chain "
                "NegRiskAdapter; each member market's resolution text fetched and non-empty"
            )

        out.append(
            Relationship(
                id=_rel_id(),
                type=RelationshipType.MULTI_OUTCOME_EXHAUSTIVE,
                status=status,
                legs=legs,
                settlement_value="1.0",
                resolution_source=f"negRiskMarketID:{group_id}",
                verification_notes=notes,
            )
        )
    return out


def _significant_words(text: str) -> set[str]:
    return {w for w in text.lower().split() if len(w) > 3 and w not in _STOPWORDS}


def classify_candidate_cross_market_pairs(
    markets: list[Market], curated: CuratedStore
) -> list[Relationship]:
    """Find candidate VERIFIED_EQUIVALENT/CONDITIONAL pairs.

    A curated match is promoted to TRADABLE. Everything else - including a
    high text-similarity score - is emitted as NEEDS_REVIEW only. This is
    the enforcement point for "text similarity alone never marks a
    relationship valid".
    """
    curated_index = curated.index()
    eligible = [
        m
        for m in markets
        if m.active and not m.closed and m.enable_order_book and m.resolution_text()
    ]

    # Cheap pre-filter so we don't do a full O(n^2) SequenceMatcher pass:
    # only compare markets that share a non-trivial keyword.
    buckets: dict[str, list[Market]] = defaultdict(list)
    for m in eligible:
        for word in _significant_words(m.question or ""):
            buckets[word].append(m)

    seen_pairs: set[tuple[str, str]] = set()
    out: list[Relationship] = []
    for candidates in buckets.values():
        if len(candidates) < 2:
            continue
        for i in range(len(candidates)):
            for j in range(i + 1, len(candidates)):
                a, b = candidates[i], candidates[j]
                if a.condition_id == b.condition_id:
                    continue
                pair_key = tuple(sorted((a.condition_id, b.condition_id)))
                if pair_key in seen_pairs:
                    continue
                seen_pairs.add(pair_key)

                curated_key = (
                    RelationshipType.VERIFIED_EQUIVALENT.value,
                    pair_key,
                )
                curated_entry = curated_index.get(curated_key)
                similarity = text_similarity(a.resolution_text(), b.resolution_text())

                if curated_entry is not None:
                    a_yes, b_yes = a.yes_token_id(), b.yes_token_id()
                    if a_yes is None or b_yes is None:
                        continue
                    out.append(
                        Relationship(
                            id=_rel_id(),
                            type=curated_entry.type,
                            status=RelationshipStatus.TRADABLE,
                            legs=[
                                Leg(token_id=a_yes, outcome="YES",
                                    market_condition_id=a.condition_id, market_slug=a.slug),
                                Leg(token_id=b_yes, outcome="YES",
                                    market_condition_id=b.condition_id, market_slug=b.slug),
                            ],
                            settlement_value=curated_entry.settlement_value,
                            resolution_source=curated_entry.resolution_source,
                            verification_notes=(
                                f"human-verified by {curated_entry.verified_by} at "
                                f"{curated_entry.verified_at}: {curated_entry.notes}"
                            ),
                            text_similarity_score=similarity,
                        )
                    )
                elif similarity >= TEXT_SIMILARITY_REVIEW_THRESHOLD:
                    out.append(
                        Relationship(
                            id=_rel_id(),
                            type=RelationshipType.VERIFIED_EQUIVALENT,
                            status=RelationshipStatus.NEEDS_REVIEW,
                            legs=[
                                Leg(token_id=a.yes_token_id() or "", outcome="YES",
                                    market_condition_id=a.condition_id, market_slug=a.slug),
                                Leg(token_id=b.yes_token_id() or "", outcome="YES",
                                    market_condition_id=b.condition_id, market_slug=b.slug),
                            ],
                            resolution_source=None,
                            verification_notes=(
                                "candidate only - text similarity is not sufficient "
                                "verification; requires a human-curated entry with a cited "
                                "resolution_source before this can become TRADABLE. "
                                + diff_resolution_text(a.resolution_text(), b.resolution_text())
                            ),
                            text_similarity_score=similarity,
                        )
                    )
    return out


def classify_all(markets: list[Market], curated: CuratedStore) -> list[Relationship]:
    return [
        *classify_yes_no_complements(markets),
        *classify_multi_outcome_exhaustive(markets),
        *classify_candidate_cross_market_pairs(markets, curated),
    ]
