"""Legacy issuer credentials must not survive the Keycloak cutover."""
import pytest
from fastapi import HTTPException
from jose import jwt

from a2a_server import user_auth
from a2a_server.policy_middleware import _authentication_required


def test_legacy_oauth_token_is_rejected_without_keycloak_fallback(monkeypatch):
    monkeypatch.setattr(user_auth, 'JWT_SECRET', 'test-only-retirement-key-32-bytes-long')

    def unexpected_fallback(_token):
        raise AssertionError('Verified legacy issuer token must be rejected directly')

    monkeypatch.setattr(user_auth, 'decode_keycloak_token', unexpected_fallback)
    token = jwt.encode(
        {'sub': 'legacy-user', 'type': 'access', 'auth_source': 'oauth', 'exp': 4102444800},
        user_auth.JWT_SECRET,
        algorithm='HS256',
    )
    with pytest.raises(HTTPException) as error:
        user_auth.decode_access_token(token)
    assert error.value.status_code == 401
    assert error.value.detail == 'Legacy OAuth issuer retired'


def test_remaining_decoder_accepts_a_legacy_local_token(monkeypatch):
    monkeypatch.setattr(user_auth, 'JWT_SECRET', 'test-only-retirement-key-32-bytes-long')
    token = jwt.encode(
        {'sub': 'local-user', 'email': 'local@example.test', 'type': 'access', 'exp': 4102444800},
        user_auth.JWT_SECRET,
        algorithm='HS256',
    )
    assert user_auth.decode_access_token(token)['sub'] == 'local-user'


def test_python_challenge_no_longer_needs_deleted_issuer():
    response = _authentication_required('mcp:read')
    assert response.status_code == 401
    assert 'resource_metadata=' in response.headers['www-authenticate']
    assert 'scope="mcp:read"' in response.headers['www-authenticate']
