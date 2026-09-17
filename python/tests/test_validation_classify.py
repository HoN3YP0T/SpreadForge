from spreadforge.discovery.models import Market
from spreadforge.validation.classify import (
    classify_all,
    classify_candidate_cross_market_pairs,
    classify_multi_outcome_exhaustive,
    classify_yes_no_complements,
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


def negrisk_market(condition_id, group_id, question, description, token_yes):
    return Market.model_validate(
        {
            "id": condition_id,
            "conditionId": condition_id,
            "question": question,
            "description": description,
            "slug": question.lower().replace(" ", "-"),
            "outcomes": '["Yes", "No"]',
            "clobTokenIds": f'["{token_yes}", "{token_yes}-no"]',
            "active": True,
            "closed": False,
            "enableOrderBook": True,
            "negRisk": True,
            "negRiskMarketID": group_id,
        }
    )


def test_yes_no_complement_is_structural_and_tradable():
    m = binary_market("0xabc", "Will the Fed cut rates in March?")
    rels = classify_yes_no_complements([m])
    assert len(rels) == 1
    rel = rels[0]
    assert rel.type == RelationshipType.YES_NO_COMPLEMENT
    assert rel.status == RelationshipStatus.TRADABLE
    assert rel.text_similarity_score is None
    assert len(rel.legs) == 2


def test_multi_outcome_exhaustive_tradable_when_all_texts_present():
    markets = [
        negrisk_market("0x1", "grp-1", "Will A win the election?",
                        "Resolves YES if A wins the 2026 election.", "tok-a"),
        negrisk_market("0x2", "grp-1", "Will B win the election?",
                        "Resolves YES if B wins the 2026 election.", "tok-b"),
        negrisk_market("0x3", "grp-1", "Will C win the election?",
                        "Resolves YES if C wins the 2026 election.", "tok-c"),
    ]
    rels = classify_multi_outcome_exhaustive(markets)
    assert len(rels) == 1
    rel = rels[0]
    assert rel.type == RelationshipType.MULTI_OUTCOME_EXHAUSTIVE
    assert rel.status == RelationshipStatus.TRADABLE
    assert len(rel.legs) == 3


def test_multi_outcome_needs_review_when_resolution_text_missing():
    markets = [
        negrisk_market("0x1", "grp-2", "Will A win?", "Resolves YES if A wins.", "tok-a"),
        negrisk_market("0x2", "grp-2", "", "", "tok-b"),
    ]
    rels = classify_multi_outcome_exhaustive(markets)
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


def test_curated_entry_promotes_pair_to_tradable():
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
    curated = CuratedStore(
        entries=[
            CuratedEntry(
                type=RelationshipType.VERIFIED_EQUIVALENT,
                legs=[CuratedLeg(condition_id="0xaaa", outcome="YES"),
                      CuratedLeg(condition_id="0xbbb", outcome="YES")],
                verified_by="analyst@example.com",
                verified_at="2026-01-01T00:00:00Z",
                resolution_source="manual cross-check of both markets' rules",
                notes="confirmed identical resolution source and criteria",
            )
        ]
    )
    rels = classify_candidate_cross_market_pairs([a, b], curated)
    assert len(rels) == 1
    assert rels[0].status == RelationshipStatus.TRADABLE
    assert rels[0].type == RelationshipType.VERIFIED_EQUIVALENT
    assert "analyst@example.com" in rels[0].verification_notes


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
    rels = classify_all([yn, *grp], CuratedStore(entries=[]))
    types = {r.type for r in rels}
    assert RelationshipType.YES_NO_COMPLEMENT in types
    assert RelationshipType.MULTI_OUTCOME_EXHAUSTIVE in types
