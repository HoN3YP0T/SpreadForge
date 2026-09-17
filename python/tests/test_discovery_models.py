from spreadforge.discovery.models import Market


def _raw_binary_market(**overrides):
    base = {
        "id": "1",
        "conditionId": "0xabc",
        "question": "Will X happen?",
        "description": "This market resolves YES if X happens by Dec 31.",
        "slug": "will-x-happen",
        "outcomes": '["Yes", "No"]',
        "outcomePrices": '["0.6", "0.4"]',
        "clobTokenIds": '["1111", "2222"]',
        "active": True,
        "closed": False,
        "enableOrderBook": True,
        "negRisk": False,
    }
    base.update(overrides)
    return base


def test_parses_stringified_json_list_fields():
    m = Market.model_validate(_raw_binary_market())
    assert m.outcomes == ["Yes", "No"]
    assert m.clob_token_ids == ["1111", "2222"]


def test_is_binary_yes_no_and_token_lookup():
    m = Market.model_validate(_raw_binary_market())
    assert m.is_binary_yes_no()
    assert m.yes_token_id() == "1111"
    assert m.no_token_id() == "2222"


def test_non_binary_market_has_no_yes_no_tokens():
    m = Market.model_validate(
        _raw_binary_market(outcomes='["Candidate A", "Candidate B", "Candidate C"]',
                            clobTokenIds='["1", "2", "3"]')
    )
    assert not m.is_binary_yes_no()
    assert m.yes_token_id() is None


def test_resolution_text_falls_back_to_question():
    m = Market.model_validate(_raw_binary_market(description=None))
    assert m.resolution_text() == "Will X happen?"


def test_handles_already_native_list_fields():
    raw = _raw_binary_market(outcomes=["Yes", "No"], clobTokenIds=["1111", "2222"])
    m = Market.model_validate(raw)
    assert m.outcomes == ["Yes", "No"]
