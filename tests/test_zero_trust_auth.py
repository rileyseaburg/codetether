"""Keycloak audience binding for remaining Python authentication."""

from a2a_server.keycloak_audience import (
    allowed_audiences,
    audience_allowed,
    token_audiences,
)


ALLOWED = frozenset({'a2a-monitor'})


class TestKeycloakAudience:
    def test_aud_string_match_allowed(self):
        assert audience_allowed({'aud': 'a2a-monitor'}, ALLOWED)

    def test_aud_list_match_allowed(self):
        assert audience_allowed({'aud': ['account', 'a2a-monitor']}, ALLOWED)

    def test_azp_match_allowed(self):
        claims = {'aud': 'account', 'azp': 'a2a-monitor'}
        assert audience_allowed(claims, ALLOWED)

    def test_token_for_other_client_rejected(self):
        claims = {'aud': 'account', 'azp': 'some-other-app'}
        assert not audience_allowed(claims, ALLOWED)

    def test_token_without_audience_rejected(self):
        assert not audience_allowed({}, ALLOWED)

    def test_empty_allow_list_fails_closed(self):
        assert not audience_allowed({'aud': 'a2a-monitor'}, frozenset())

    def test_env_overrides_default_client(self, monkeypatch):
        monkeypatch.setenv('KEYCLOAK_ALLOWED_AUDIENCES', 'api-a, api-b')
        assert allowed_audiences('a2a-monitor') == {'api-a', 'api-b'}

    def test_default_is_client_id(self, monkeypatch):
        monkeypatch.delenv('KEYCLOAK_ALLOWED_AUDIENCES', raising=False)
        assert allowed_audiences('a2a-monitor') == {'a2a-monitor'}

    def test_collects_aud_and_azp(self):
        assert token_audiences({'aud': ['x'], 'azp': 'y'}) == {'x', 'y'}
