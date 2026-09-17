import json

from spreadforge.discovery.models import Market
from spreadforge.validation.classify import classify_yes_no_complements
from spreadforge.validation.config_writer import build_config, write_config
from spreadforge.validation.models import RelationshipStatus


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


def test_build_and_write_config(tmp_path):
    m = Market.model_validate(_raw_binary_market())
    rels = classify_yes_no_complements([m])
    config = build_config(rels)

    assert config.version
    assert len(config.tradable()) == 1

    out_path = write_config(config, tmp_path)
    assert out_path.exists()
    latest = tmp_path / "relationships-latest.json"
    assert latest.exists()

    on_disk = json.loads(latest.read_text())
    assert on_disk["version"] == config.version
    assert len(on_disk["relationships"]) == 1
    assert on_disk["relationships"][0]["status"] == RelationshipStatus.TRADABLE.value


def test_version_changes_when_content_changes(tmp_path):
    m1 = Market.model_validate(_raw_binary_market())
    m2 = Market.model_validate(_raw_binary_market(conditionId="0xdef", clobTokenIds='["3333","4444"]'))

    v1 = build_config(classify_yes_no_complements([m1])).version
    v2 = build_config(classify_yes_no_complements([m2])).version
    assert v1 != v2
