from spreadforge.common.config import Settings


def test_settings_from_env_has_defaults_and_no_hardcoded_secrets(monkeypatch):
    monkeypatch.delenv("POLYMARKET_API_KEY", raising=False)
    monkeypatch.delenv("POLYMARKET_API_SECRET", raising=False)
    monkeypatch.delenv("POLYMARKET_API_PASSPHRASE", raising=False)

    settings = Settings.from_env()

    assert settings.polymarket_clob_api_url.startswith("https://")
    assert settings.polymarket_api_key is None
    assert settings.polymarket_api_secret is None


def test_require_trading_credentials_raises_when_missing(monkeypatch):
    monkeypatch.delenv("POLYMARKET_API_KEY", raising=False)
    monkeypatch.delenv("POLYMARKET_API_SECRET", raising=False)
    monkeypatch.delenv("POLYMARKET_API_PASSPHRASE", raising=False)

    settings = Settings.from_env()

    try:
        settings.require_trading_credentials()
        assert False, "expected RuntimeError"
    except RuntimeError as exc:
        assert "POLYMARKET_API_KEY" in str(exc)
