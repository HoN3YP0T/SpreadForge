import pytest

from spreadforge_dashboard_api.config import Settings


def test_from_env_defaults_to_loopback(monkeypatch):
    monkeypatch.delenv("DASHBOARD_API_BIND_HOST", raising=False)
    settings = Settings.from_env()
    assert settings.bind_host == "127.0.0.1"


def test_from_env_rejects_non_loopback_host(monkeypatch):
    monkeypatch.setenv("DASHBOARD_API_BIND_HOST", "0.0.0.0")
    with pytest.raises(RuntimeError, match="loopback"):
        Settings.from_env()


@pytest.mark.parametrize("host", ["127.0.0.1", "localhost", "::1"])
def test_from_env_accepts_loopback_hosts(monkeypatch, host):
    monkeypatch.setenv("DASHBOARD_API_BIND_HOST", host)
    settings = Settings.from_env()
    assert settings.bind_host == host
