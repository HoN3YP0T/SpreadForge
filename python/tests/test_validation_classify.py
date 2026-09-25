from spreadforge.discovery.models import Event, Market
from spreadforge.validation.classify import (
    classify_all,
    classify_candidate_cross_market_pairs,
    classify_curated,
    classify_multi_outcome_exhaustive,
    classify_yes_no_complements,
    neg_risk_event_ids,
)
from spreadforge.validation.curated import CuratedEntry, CuratedLeg, CuratedStore
from spreadforge.validation.models import RelationshipStatus, RelationshipType


def binary_market(condition_id, question, description=None, token_a="1", token_b="2"):
    return Market.model_validate(
        {
            "id": condition_id,
            "conditionId": condition_id,
            "question": question,
            "description": description or question,
            "slug": question.lower().replace(" ", "-").replace("?", ""),
            "outcomes": '["Yes", "No"]',
            "clobTokenIds": f'["{token_a}", "{token_b}"]',
            "active": True,
            "closed": False,
            "enableOrderBook": True,
            "negRisk": False,
        }
    )


def negrisk_market(condition_id, group_id, question, description, token_yes,
                   event_id="evt-1", augmented=False, active=True, closed=False,
                   outcome_prices=None, other=False):
    data = {
        "id": condition_id,
        "conditionId": condition_id,
        "question": question,
        "description": description,
        "slug": question.lower().replace(" ", "-"),
        "outcomes": '["Yes", "No"]',
        "clobTokenIds": f'["{token_yes}", "{token_yes}-no"]',
        "active": active,
        "closed": closed,
        "enableOrderBook": True,
        "acceptingOrders": active and not closed,
        "negRisk": True,
        "negRiskMarketID": group_id,
        "negRiskOther": other,
        "events": [{"id": event_id, "negRiskAugmented": augmented}],
    }
    if outcome_prices is not None:
        data["outcomePrices"] = outcome_prices
    return Market.model_validate(data)


def event_of(event_id, markets, augmented=False):
    return Event.model_validate(
        {"id": event_id, "negRisk": True, "negRiskAugmented": augmented,
         "markets": [m.model_dump(by_alias=True) for m in markets]}
    )


def election_group(**kw):
    return [
        negrisk_market("0x1", "grp-1", "Will A win the election?",
                       "Resolves YES if A wins the 2026 election.", "tok-a", **kw),
        negrisk_market("0x2", "grp-1", "Will B win the election?",
                       "Resolves YES if B wins the 2026 election.", "tok-b", **kw),
        negrisk_market("0x3", "grp-1", "Will C win the election?",
                       "Resolves YES if C wins the 2026 election.", "tok-c", **kw),
    ]


def test_yes_no_complement_is_structural_and_tradable():
    m = binary_market("0xabc", "Will the Fed cut rates in March?")
    rels = classify_yes_no_complements([m])
    assert len(rels) == 1
    rel = rels[0]
    assert rel.type == RelationshipType.YES_NO_COMPLEMENT
    assert rel.status == RelationshipStatus.TRADABLE
    assert rel.text_similarity_score is None
    assert len(rel.legs) == 2


def test_multi_outcome_exhaustive_tradable_only_when_the_full_event_is_verified_complete():
    markets = election_group()
    events = {"evt-1": event_of("evt-1", markets)}
    rels = classify_multi_outcome_exhaustive(markets, events)
    assert len(rels) == 1
    rel = rels[0]
    assert rel.type == RelationshipType.MULTI_OUTCOME_EXHAUSTIVE
    assert rel.status == RelationshipStatus.TRADABLE
    assert len(rel.legs) == 3


def test_multi_outcome_without_the_parent_event_is_unverifiable():
    rels = classify_multi_outcome_exhaustive(election_group())
    assert rels[0].status == RelationshipStatus.NEEDS_REVIEW
    assert "unverifiable" in rels[0].verification_notes


def test_an_inactive_outcome_in_the_event_makes_the_listed_legs_non_exhaustive():
    # Verified live: big negRisk events list inactive placeholder outcomes
    # next to the active ones. Buying only the active ones is not a
    # guaranteed payout.
    markets = election_group()
    placeholder = negrisk_market("0x4", "grp-1", "Will Person D win?",
                                 "Resolves YES if D wins.", "tok-d", active=False)
    events = {"evt-1": event_of("evt-1", [*markets, placeholder])}
    rels = classify_multi_outcome_exhaustive(markets, events)
    assert rels[0].status == RelationshipStatus.NEEDS_REVIEW
    assert "can still win" in rels[0].verification_notes


def test_an_augmented_negrisk_event_is_never_tradable():
    markets = election_group(augmented=True)
    events = {"evt-1": event_of("evt-1", markets, augmented=True)}
    rels = classify_multi_outcome_exhaustive(markets, events)
    assert rels[0].status == RelationshipStatus.NEEDS_REVIEW
    assert "augmented" in rels[0].verification_notes


def test_a_closed_outcome_that_resolved_no_does_not_block_the_group():
    markets = election_group()
    dropped_out = negrisk_market("0x5", "grp-1", "Will E win?", "Resolves YES if E wins.",
                                 "tok-e", closed=True, outcome_prices='["0", "1"]')
    resolved_yes = negrisk_market("0x6", "grp-1", "Will F win?", "Resolves YES if F wins.",
                                  "tok-f", closed=True, outcome_prices='["1", "0"]')
    ok = classify_multi_outcome_exhaustive(markets, {"evt-1": event_of("evt-1", [*markets, dropped_out])})
    assert ok[0].status == RelationshipStatus.TRADABLE
    bad = classify_multi_outcome_exhaustive(markets, {"evt-1": event_of("evt-1", [*markets, resolved_yes])})
    assert bad[0].status == RelationshipStatus.NEEDS_REVIEW


def test_neg_risk_event_ids_lists_the_events_that_need_fetching():
    assert neg_risk_event_ids(election_group()) == ["evt-1"]


def test_multi_outcome_needs_review_when_resolution_text_missing():
    markets = [
        negrisk_market("0x1", "grp-2", "Will A win?", "Resolves YES if A wins.", "tok-a"),
        negrisk_market("0x2", "grp-2", "", "", "tok-b"),
    ]
    rels = classify_multi_outcome_exhaustive(markets, {"evt-1": event_of("evt-1", markets)})
    assert len(rels) == 1
    assert rels[0].status == RelationshipStatus.NEEDS_REVIEW


def test_single_market_group_is_not_a_relationship():
    markets = [negrisk_market("0x1", "grp-lonely", "Will A win?", "Resolves YES if A wins.", "tok-a")]
    assert classify_multi_outcome_exhaustive(markets) == []


def test_text_similarity_alone_never_produces_tradable():
    a = binary_market(
        "0xaaa", "Will Team A win the championship?",
        "This market resolves YES if Team A wins the championship game.",
        token_a="10", token_b="11",
    )
    b = binary_market(
        "0xbbb", "Will Team A win the championship game?",
        "This market resolves YES if Team A wins the championship game outright.",
        token_a="20", token_b="21",
    )
    empty_curated = CuratedStore(entries=[])
    rels = classify_candidate_cross_market_pairs([a, b], empty_curated)
    assert len(rels) == 1
    rel = rels[0]
    assert rel.status == RelationshipStatus.NEEDS_REVIEW
    assert rel.status != RelationshipStatus.TRADABLE
    assert rel.text_similarity_score is not None
    assert rel.text_similarity_score > 0.5


def _curated(legs, kind=RelationshipType.VERIFIED_EQUIVALENT):
    return CuratedStore(
        entries=[
            CuratedEntry(
                type=kind,
                legs=[CuratedLeg(condition_id=c, outcome=o) for c, o in legs],
                verified_by="analyst@example.com",
                verified_at="2026-01-01T00:00:00Z",
                resolution_source="manual cross-check of both markets' rules",
                notes="confirmed identical resolution source and criteria",
            )
        ]
    )


def _team_markets():
    a = binary_market(
        "0xaaa", "Will Team A win the championship?",
        "This market resolves YES if Team A wins the championship game.",
        token_a="10", token_b="11",
    )
    b = binary_market(
        "0xbbb", "Will Team A win the championship game?",
        "This market resolves YES if Team A wins the championship game outright.",
        token_a="20", token_b="21",
    )
    return a, b


def test_curated_entry_promotes_a_hedged_pair_to_tradable_using_the_named_outcomes():
    a, b = _team_markets()
    rels = classify_curated([a, b], _curated([("0xaaa", "YES"), ("0xbbb", "NO")]))
    assert len(rels) == 1
    rel = rels[0]
    assert rel.status == RelationshipStatus.TRADABLE
    assert rel.type == RelationshipType.VERIFIED_EQUIVALENT
    assert [leg.token_id for leg in rel.legs] == ["10", "21"]  # A's YES, B's NO
    assert "analyst@example.com" in rel.verification_notes
    # ...and the candidate scan no longer re-reports the curated pair.
    assert classify_candidate_cross_market_pairs([a, b], _curated([("0xaaa", "YES"), ("0xbbb", "NO")])) == []


def test_curated_yes_plus_yes_on_equivalent_markets_is_refused_as_a_directional_bet():
    a, b = _team_markets()
    rels = classify_curated([a, b], _curated([("0xaaa", "YES"), ("0xbbb", "YES")]))
    assert rels[0].status == RelationshipStatus.NEEDS_REVIEW
    assert "directional bet" in rels[0].verification_notes


def test_curated_conditional_entries_are_honored_too():
    a, b = _team_markets()
    rels = classify_curated(
        [a, b], _curated([("0xaaa", "NO"), ("0xbbb", "YES")], RelationshipType.VERIFIED_CONDITIONAL)
    )
    assert rels[0].status == RelationshipStatus.TRADABLE
    assert rels[0].type == RelationshipType.VERIFIED_CONDITIONAL


def test_curated_entry_for_a_market_that_no_longer_exists_is_skipped():
    a, _ = _team_markets()
    assert classify_curated([a], _curated([("0xaaa", "YES"), ("0xgone", "NO")])) == []


def test_non_tradable_markets_are_excluded_from_complements():
    m = binary_market("0xabc", "Will X happen?")
    m.accepting_orders = False
    assert classify_yes_no_complements([m]) == []


def test_relationship_ids_are_stable_across_runs():
    m = binary_market("0xabc", "Will X happen?")
    assert classify_yes_no_complements([m])[0].id == classify_yes_no_complements([m])[0].id


def test_legs_carry_the_markets_own_fee_rate():
    m = Market.model_validate({
        "id": "1", "conditionId": "0x1", "question": "Q?", "outcomes": '["Yes", "No"]',
        "clobTokenIds": '["a", "b"]', "active": True, "closed": False, "enableOrderBook": True,
        "feesEnabled": True, "feeSchedule": {"exponent": 1, "rate": 0.04, "takerOnly": True},
    })
    free = m.model_copy(update={"fees_enabled": False})
    odd = m.model_copy(update={"fee_schedule": {"exponent": 2, "rate": 0.04}})
    assert classify_yes_no_complements([m])[0].legs[0].fee_rate_bps == 400
    assert classify_yes_no_complements([free])[0].legs[0].fee_rate_bps == 0
    assert classify_yes_no_complements([odd])[0].legs[0].fee_rate_bps is None


def test_dissimilar_unrelated_markets_produce_no_candidate():
    a = binary_market("0xaaa", "Will it rain in Paris tomorrow?", token_a="10", token_b="11")
    b = binary_market("0xbbb", "Will the stock market crash this year?", token_a="20", token_b="21")
    rels = classify_candidate_cross_market_pairs([a, b], CuratedStore(entries=[]))
    assert rels == []


def test_classify_all_combines_every_category():
    yn = binary_market("0xyn", "Will X happen?", token_a="100", token_b="101")
    grp = [
        negrisk_market("0xg1", "grp", "Will A win?", "Resolves YES if A wins.", "tok-a"),
        negrisk_market("0xg2", "grp", "Will B win?", "Resolves YES if B wins.", "tok-b"),
    ]
    rels = classify_all([yn, *grp], CuratedStore(entries=[]), {"evt-1": event_of("evt-1", grp)})
    types = {r.type for r in rels}
    assert RelationshipType.YES_NO_COMPLEMENT in types
    assert RelationshipType.MULTI_OUTCOME_EXHAUSTIVE in types
