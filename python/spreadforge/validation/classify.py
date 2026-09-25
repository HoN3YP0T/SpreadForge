"""Relationship classification engine.

Three ways a relationship can reach TRADABLE, in order of how much trust
they require:

1. YES_NO_COMPLEMENT - structural, not textual. A single CLOB market's YES
   and NO tokens are complementary by construction of the CTF condition
   (exactly one resolves to 1, the other to 0). No text comparison involved.
2. MULTI_OUTCOME_EXHAUSTIVE - structural, *and verified complete*. Markets
   sharing a `negRiskMarketID` are mutually exclusive by construction of
   Polymarket's NegRiskAdapter - but buying YES on every leg only pays
   exactly 1 if the legs are *every* outcome that can still win. Verified
   live (2026-09-24): large negRisk events routinely list inactive
   placeholder outcomes and an "Other" market alongside the active ones,
   and "augmented" events can gain outcomes after listing. So a group is
   TRADABLE only if its parent event (fetched in full) is not augmented, is
   not a cumulative/date-ladder event, and every one of its markets is
   either a tradable leg of the group or already resolved NO. Anything
   else is NEEDS_REVIEW with the exact reason.
3. VERIFIED_EQUIVALENT / VERIFIED_CONDITIONAL - only from an explicit
   human-curated record (see curated.py) naming the exact legs, a
   resolution_source and a verifier. The legs must pair opposite outcomes
   (YES of one market with NO of the other) - that's the only combination
   of two equivalent (or A-implies-B) markets whose payout is guaranteed;
   YES+YES of two equivalent markets pays 0 or 2, a directional bet.

Anything else - in particular any pair of markets whose resolution text is
merely *similar* - is emitted as NEEDS_REVIEW with the similarity score
attached as a diagnostic, never as the basis for TRADABLE.

Every leg carries the market's own taker fee rate (`fee_rate_bps`) when
Gamma reports it in the documented shape, so the hot path prices real fees
instead of a flat guess.
"""

from __future__ import annotations

import hashlib
import logging
import re
from collections import defaultdict

from spreadforge.discovery.models import Event, Market
from spreadforge.validation.curated import CuratedEntry, CuratedStore
from spreadforge.validation.models import Leg, Relationship, RelationshipStatus, RelationshipType
from spreadforge.validation.resolution import diff_resolution_text, text_similarity

logger = logging.getLogger(__name__)

TEXT_SIMILARITY_REVIEW_THRESHOLD = 0.60
_STOPWORDS = {
    "the", "a", "an", "will", "be", "by", "in", "on", "of", "to", "for",
    "is", "are", "this", "that", "and", "or", "at", "as",
}


def _rel_id(kind: RelationshipType, token_ids: list[str]) -> str:
    """Deterministic id: the same legs get the same id on every discovery
    run, so history (dashboard, persisted trades) can be correlated across
    config versions."""
    digest = hashlib.sha256(
        (kind.value + ":" + ",".join(sorted(token_ids))).encode()
    ).hexdigest()
    return f"rel_{digest[:12]}"


def _leg(m: Market, token_id: str, outcome: str) -> Leg:
    return Leg(
        token_id=token_id,
        outcome=outcome,
        market_condition_id=m.condition_id,
        market_slug=m.slug,
        fee_rate_bps=m.taker_fee_rate_bps(),
    )


def classify_yes_no_complements(markets: list[Market]) -> list[Relationship]:
    out = []
    for m in markets:
        if not m.is_tradable_now():
            continue
        yes_id, no_id = m.yes_token_id(), m.no_token_id()
        if not yes_id or not no_id:
            continue
        out.append(
            Relationship(
                id=_rel_id(RelationshipType.YES_NO_COMPLEMENT, [yes_id, no_id]),
                type=RelationshipType.YES_NO_COMPLEMENT,
                status=RelationshipStatus.TRADABLE,
                legs=[_leg(m, yes_id, "YES"), _leg(m, no_id, "NO")],
                settlement_value="1.0",
                resolution_source=m.resolution_text(),
                verification_notes=(
                    "structural: single CTF condition_id, YES/NO complementary by "
                    "construction; no text comparison performed"
                ),
            )
        )
    return out


def _group_event_id(group: list[Market]) -> str | None:
    ids = {m.events[0].id for m in group if m.events}
    return ids.pop() if len(ids) == 1 else None


def _completeness_problems(
    group_id: str, members: list[Market], all_in_group: list[Market], event: Event | None
) -> list[str]:
    problems: list[str] = []
    refs = [e for m in all_in_group for e in m.events[:1]]
    if any(r.neg_risk_augmented for r in refs) or (event is not None and event.neg_risk_augmented):
        problems.append(
            "augmented negRisk event: outcomes can be added after listing and it may "
            "carry placeholder/'Other' outcomes, so the listed legs are not provably exhaustive"
        )
    if any(r.cumulative_markets for r in refs):
        problems.append("cumulative (date-ladder) markets are not mutually exclusive")
    if event is None:
        problems.append(
            "the parent event's full market list could not be fetched, so completeness "
            "of this group is unverifiable"
        )
        return problems

    member_ids = {m.id for m in members}
    for em in event.markets:
        if em.neg_risk_market_id and em.neg_risk_market_id != group_id:
            continue
        if em.id in member_ids:
            continue
        label = em.group_item_title or em.question or em.id
        if em.closed:
            if em.resolved_yes_price() == "0":
                continue  # resolved NO - can no longer win, safe to omit
            problems.append(f"outcome {label!r} is closed without having resolved NO")
        else:
            problems.append(
                f"outcome {label!r} can still win but is not a tradable leg "
                "(inactive, not order-book enabled, or not accepting orders)"
            )
    return problems


def classify_multi_outcome_exhaustive(
    markets: list[Market], events_by_id: dict[str, Event] | None = None
) -> list[Relationship]:
    events_by_id = events_by_id or {}
    groups: dict[str, list[Market]] = defaultdict(list)
    for m in markets:
        if m.neg_risk and m.neg_risk_market_id:
            groups[m.neg_risk_market_id].append(m)

    out = []
    for group_id, group_markets in groups.items():
        event_id = _group_event_id(group_markets)
        event = events_by_id.get(event_id) if event_id else None
        # Prefer the event's complete market list as the source of members:
        # the market pull may be scoped (liquidity/volume filters), and a
        # member missing from it must not make the group look incomplete -
        # or, worse, be silently left out of the legs.
        pool = group_markets
        if event is not None:
            from_event = [
                m for m in event.markets
                if m.neg_risk_market_id in (None, group_id) and m.clob_token_ids
            ]
            if from_event:
                pool = from_event
        members = [m for m in pool if m.is_tradable_now() and m.yes_token_id()]
        if len(members) < 2:
            continue
        legs = [_leg(m, m.yes_token_id(), "YES") for m in members]  # type: ignore[arg-type]

        problems = []
        missing_text = [m for m in members if not m.resolution_text()]
        if missing_text:
            problems.append(f"{len(missing_text)} member market(s) have no resolution text")
        problems += _completeness_problems(group_id, members, group_markets, event)

        if problems:
            status = RelationshipStatus.NEEDS_REVIEW
            notes = f"negRiskMarketID={group_id}: " + "; ".join(problems)
        else:
            status = RelationshipStatus.TRADABLE
            notes = (
                f"structural: shared negRiskMarketID={group_id} (mutually exclusive via "
                f"Polymarket's NegRiskAdapter); parent event {event_id} fetched in full and every "
                f"one of its outcomes is either one of these {len(legs)} tradable legs or "
                "already resolved NO; event is not augmented"
            )
        out.append(
            Relationship(
                id=_rel_id(RelationshipType.MULTI_OUTCOME_EXHAUSTIVE, [l.token_id for l in legs]),
                type=RelationshipType.MULTI_OUTCOME_EXHAUSTIVE,
                status=status,
                legs=legs,
                settlement_value="1.0",
                resolution_source=f"negRiskMarketID:{group_id}",
                verification_notes=notes,
            )
        )
    return out


def neg_risk_event_ids(markets: list[Market]) -> list[str]:
    """Parent event ids of every negRisk group with >= 2 tradable members -
    the events `classify_multi_outcome_exhaustive` needs in full."""
    groups: dict[str, list[Market]] = defaultdict(list)
    for m in markets:
        if m.neg_risk and m.neg_risk_market_id:
            groups[m.neg_risk_market_id].append(m)
    ids = []
    for group in groups.values():
        if sum(1 for m in group if m.is_tradable_now()) >= 2:
            eid = _group_event_id(group)
            if eid:
                ids.append(eid)
    return sorted(set(ids))


def _token_for_outcome(m: Market, outcome: str) -> str | None:
    wanted = outcome.strip().lower()
    for label, token in zip(m.outcomes, m.clob_token_ids):
        if label.strip().lower() == wanted:
            return token
    return None


def classify_curated(markets: list[Market], curated: CuratedStore) -> list[Relationship]:
    """Every curated entry, looked up directly by condition id (not only
    when two markets happen to share a keyword), with each leg's token taken
    from the outcome the curator named."""
    by_condition = {m.condition_id: m for m in markets}
    out: list[Relationship] = []
    for entry in curated.entries:
        rel = _curated_relationship(entry, by_condition)
        if rel is not None:
            out.append(rel)
    return out


def _curated_relationship(
    entry: CuratedEntry, by_condition: dict[str, Market]
) -> Relationship | None:
    legs: list[Leg] = []
    problems: list[str] = []
    for cl in entry.legs:
        m = by_condition.get(cl.condition_id)
        if m is None:
            logger.warning(
                "curated %s leg %s is not among the current markets - entry skipped",
                entry.type.value, cl.condition_id,
            )
            return None
        token = _token_for_outcome(m, cl.outcome)
        if token is None:
            logger.warning(
                "curated leg %s names outcome %r, which market %s does not have - entry skipped",
                cl.condition_id, cl.outcome, m.slug,
            )
            return None
        if not m.is_tradable_now():
            problems.append(f"market {m.slug or m.condition_id} is not currently tradable")
        legs.append(_leg(m, token, cl.outcome.strip().upper()))

    if len(legs) < 2:
        problems.append("a relationship needs at least two legs")
    if len({l.market_condition_id for l in legs}) != len(legs):
        problems.append("legs must be in distinct markets")
    if len(legs) == 2 and entry.type in (
        RelationshipType.VERIFIED_EQUIVALENT,
        RelationshipType.VERIFIED_CONDITIONAL,
    ):
        outcomes = {l.outcome for l in legs}
        if outcomes != {"YES", "NO"}:
            problems.append(
                "legs must pair opposite outcomes (YES of one market with NO of the other): "
                "only that combination has a guaranteed payout - "
                f"{'/'.join(l.outcome for l in legs)} is a directional bet, not an arbitrage"
            )

    status = RelationshipStatus.NEEDS_REVIEW if problems else RelationshipStatus.TRADABLE
    notes = (
        f"human-verified by {entry.verified_by} at {entry.verified_at}: {entry.notes}"
        if not problems
        else "curated entry refused: " + "; ".join(problems)
    )
    return Relationship(
        id=_rel_id(entry.type, [l.token_id for l in legs]),
        type=entry.type,
        status=status,
        legs=legs,
        settlement_value=entry.settlement_value,
        resolution_source=entry.resolution_source,
        verification_notes=notes,
    )


def _significant_words(text: str) -> set[str]:
    # Tokenize on letters/digits so "championship?" and "championship" match.
    return {w for w in re.findall(r"[a-z0-9]+", text.lower()) if len(w) > 3 and w not in _STOPWORDS}


# A keyword shared by more markets than this ("2026", "election", ...)
# says nothing about two markets being the same bet, and comparing every
# pair in its bucket is quadratic: with the full (thousands of markets)
# universe the old scan ran for many minutes.
MAX_KEYWORD_BUCKET = 40
MIN_SHARED_KEYWORDS = 2
MIN_TOKEN_JACCARD = 0.3


def _jaccard(a: set[str], b: set[str]) -> float:
    if not a or not b:
        return 0.0
    return len(a & b) / len(a | b)


def classify_candidate_cross_market_pairs(
    markets: list[Market], curated: CuratedStore
) -> list[Relationship]:
    """Find candidate VERIFIED_EQUIVALENT pairs for human review.

    Everything emitted here is NEEDS_REVIEW - including a high
    text-similarity score. This is the enforcement point for "text
    similarity alone never marks a relationship valid". Pairs already
    covered by a curated entry are left to `classify_curated`.

    Only a pre-filter for human review, so it's tuned for signal and speed:
    markets must share at least two reasonably rare question keywords, must
    not be sibling outcomes of the same event (those are different bets by
    construction), and must pass a cheap token-overlap check before the
    expensive `text_similarity` comparison.
    """
    curated_pairs = {
        tuple(sorted(leg.condition_id for leg in e.legs)) for e in curated.entries
    }
    eligible = [m for m in markets if m.is_tradable_now() and m.resolution_text()]
    words = {m.condition_id: _significant_words(m.question or "") for m in eligible}

    buckets: dict[str, list[Market]] = defaultdict(list)
    for m in eligible:
        for word in words[m.condition_id]:
            buckets[word].append(m)

    shared: dict[tuple[str, str], int] = defaultdict(int)
    by_condition = {m.condition_id: m for m in eligible}
    for members in buckets.values():
        if len(members) < 2 or len(members) > MAX_KEYWORD_BUCKET:
            continue
        for i in range(len(members)):
            for j in range(i + 1, len(members)):
                a, b = members[i], members[j]
                if a.condition_id == b.condition_id:
                    continue
                shared[tuple(sorted((a.condition_id, b.condition_id)))] += 1

    out: list[Relationship] = []
    for pair_key, count in shared.items():
        if count < MIN_SHARED_KEYWORDS or pair_key in curated_pairs:
            continue
        a, b = by_condition[pair_key[0]], by_condition[pair_key[1]]
        if set(a.event_ids) & set(b.event_ids):
            continue  # sibling outcomes of one event
        if a.neg_risk_market_id and a.neg_risk_market_id == b.neg_risk_market_id:
            continue
        a_text, b_text = a.resolution_text(), b.resolution_text()
        if _jaccard(_significant_words(a_text), _significant_words(b_text)) < MIN_TOKEN_JACCARD:
            continue
        a_yes, b_no = a.yes_token_id(), b.no_token_id()
        if not a_yes or not b_no:
            continue
        similarity = text_similarity(a_text, b_text)
        if similarity < TEXT_SIMILARITY_REVIEW_THRESHOLD:
            continue
        out.append(
            Relationship(
                id=_rel_id(RelationshipType.VERIFIED_EQUIVALENT, [a_yes, b_no]),
                type=RelationshipType.VERIFIED_EQUIVALENT,
                status=RelationshipStatus.NEEDS_REVIEW,
                # If the two markets really are equivalent, YES of one plus
                # NO of the other is the hedged pair.
                legs=[_leg(a, a_yes, "YES"), _leg(b, b_no, "NO")],
                resolution_source=None,
                verification_notes=(
                    "candidate only - text similarity is not sufficient "
                    "verification; requires a human-curated entry with a cited "
                    "resolution_source before this can become TRADABLE. "
                    + diff_resolution_text(a_text, b_text)
                ),
                text_similarity_score=similarity,
            )
        )
    return out


def classify_all(
    markets: list[Market],
    curated: CuratedStore,
    events_by_id: dict[str, Event] | None = None,
) -> list[Relationship]:
    return [
        *classify_yes_no_complements(markets),
        *classify_multi_outcome_exhaustive(markets, events_by_id),
        *classify_curated(markets, curated),
        *classify_candidate_cross_market_pairs(markets, curated),
    ]
