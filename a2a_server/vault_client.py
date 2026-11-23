"""
HashiCorp Vault client for A2A Server.

Generic Vault access for remaining Python integrations.
Provider credential management and worker access use the native Rust path.

Supports both Kubernetes auth (in-cluster) and token auth (local dev).

Configuration (environment variables):
    VAULT_ADDR: Vault server URL (default: http://vault.vault.svc.cluster.local:8200)
    VAULT_TOKEN: Vault token for authentication (local dev)
    VAULT_ROLE: Kubernetes auth role (default: a2a-server)
    VAULT_MOUNT_PATH: KV secrets engine mount path (default: secret)
"""

import asyncio
import logging
import math
import os
import time

from dataclasses import dataclass, field
from http import HTTPStatus
from pathlib import Path
from typing import Any, Dict, List, Optional

import aiohttp


logger = logging.getLogger(__name__)

# Vault configuration
VAULT_ADDR = os.environ.get(
    'VAULT_ADDR', 'http://vault.vault.svc.cluster.local:8200'
)
VAULT_TOKEN = os.environ.get('VAULT_TOKEN', '')
VAULT_ROLE = os.environ.get('VAULT_ROLE', 'a2a-server')
VAULT_MOUNT_PATH = os.environ.get('VAULT_MOUNT_PATH', 'secret')

# Kubernetes service account token path
K8S_TOKEN_PATH = '/var/run/secrets/kubernetes.io/serviceaccount/token'


# Kubernetes tokens are shared only within the same authentication scope.
@dataclass
class _KubernetesToken:
    """Lease and single-flight state; never include credentials in repr."""

    token: str | None = field(default=None, repr=False)
    expires_at: float = 0.0
    retry_after: float = 0.0
    lock: asyncio.Lock = field(default_factory=asyncio.Lock, repr=False)


_kubernetes_tokens: dict[tuple[str, str, str], _KubernetesToken] = {}
_AUTH_RETRY_DELAY = 1.0
# Missing/non-expiring leases must not recreate an indefinite cache.
_MAX_CACHE_SECONDS = 300.0


class VaultClient:
    """Async client for HashiCorp Vault."""

    def __init__(self, addr: str = VAULT_ADDR):
        self.addr = addr.rstrip('/')
        self._session: Optional[aiohttp.ClientSession] = None
        self._static_token = VAULT_TOKEN
        self._role = VAULT_ROLE
        self._jwt_path = K8S_TOKEN_PATH
        self._auth_state = _kubernetes_tokens.setdefault(
            (self.addr, self._role, self._jwt_path), _KubernetesToken()
        )

    async def _get_session(self) -> aiohttp.ClientSession:
        """Get or create HTTP session."""
        if self._session is None or self._session.closed:
            self._session = aiohttp.ClientSession(
                timeout=aiohttp.ClientTimeout(total=30)
            )
        return self._session

    async def close(self):
        """Close the HTTP session."""
        if self._session and not self._session.closed:
            await self._session.close()

    async def _get_token(  # noqa: PLR0911 (explicit auth failure exits)
        self, rejected_token: str | None = None
    ) -> str | None:
        """Return a static token or a shared, lease-aware Kubernetes token.

        Compare the rejected token while holding the refresh lock: a late 403
        from another client must not discard a replacement already obtained.
        """
        if self._static_token:
            return self._static_token

        state = self._auth_state
        async with state.lock:
            if rejected_token is not None and state.token == rejected_token:
                state.token = None
            now = time.monotonic()
            if state.token and now < state.expires_at:
                return state.token
            if now < state.retry_after:
                return None
            state.token = None
            # Bound repeated failed logins from concurrent callers.
            state.retry_after = now + _AUTH_RETRY_DELAY
            try:
                jwt = Path(self._jwt_path).read_text().strip()
                if not jwt:
                    return None
                session = await self._get_session()
                async with session.post(
                    f'{self.addr}/v1/auth/kubernetes/login',
                    json={'jwt': jwt, 'role': self._role},
                    allow_redirects=False,
                ) as resp:
                    if resp.status != 200:
                        logger.warning(
                            'Kubernetes auth failed: HTTP %s', resp.status
                        )
                        return None
                    auth = (await resp.json())['auth']
                    token = auth['client_token']
                    if not isinstance(token, str) or not token.strip():
                        return None
                    lease = float(
                        auth.get('lease_duration') or _MAX_CACHE_SECONDS
                    )
                    if not math.isfinite(lease) or lease < 0:
                        return None
                    # Start the deadline before login to account for latency,
                    # refresh early, and bound even missing/zero lease metadata.
                    lifetime = min(lease, _MAX_CACHE_SECONDS)
                    state.expires_at = now + lifetime * 0.9
                    if time.monotonic() >= state.expires_at:
                        return None
                    state.token = token
                    state.retry_after = 0.0
                    logger.info(
                        'Authenticated with Vault using Kubernetes auth'
                    )
                    return token
            except Exception as exc:
                # Exception strings can include JWTs or raw Vault responses.
                logger.warning('Kubernetes auth error: %s', type(exc).__name__)
            finally:
                if state.token is None:
                    state.retry_after = time.monotonic() + _AUTH_RETRY_DELAY
            return None

    async def _invalidate_token(self, rejected_token: str) -> None:
        """Retire a twice-rejected token without initiating another login."""
        async with self._auth_state.lock:
            if self._auth_state.token == rejected_token:
                self._auth_state.token = None
                self._auth_state.retry_after = (
                    time.monotonic() + _AUTH_RETRY_DELAY
                )

    @staticmethod
    async def _invalid_token_response(resp: aiohttp.ClientResponse) -> bool:
        """Recognize explicit invalid-token errors, not generic ACL denials."""
        try:
            errors = (await resp.json()).get('errors', [])
            return isinstance(errors, list) and any(
                line.strip().lstrip('* ').lower() == 'invalid token'
                for error in errors
                if isinstance(error, str)
                for line in error.splitlines()
            )
        except Exception:
            return False

    async def _request(  # noqa: PLR0911 (bounded response handling)
        self, method: str, path: str, data: Optional[Dict] = None
    ) -> Optional[Dict]:
        """Make authenticated request to Vault."""
        token = await self._get_token()
        if not token:
            return None

        session = await self._get_session()
        url = f'{self.addr}/v1/{path}'

        for attempt in range(2):
            try:
                async with session.request(
                    method,
                    url,
                    headers={'X-Vault-Token': token},
                    json=data,
                    allow_redirects=False,
                ) as resp:
                    if resp.status == 200:
                        return await resp.json()
                    if resp.status == 204:
                        return {}
                    if resp.status == 404:
                        return None
                    invalid = (
                        resp.status == HTTPStatus.FORBIDDEN
                        and not self._static_token
                        and await self._invalid_token_response(resp)
                    )
                    if not invalid:
                        logger.error(
                            'Vault request failed: HTTP %s', resp.status
                        )
                        return None
                # Exit the response context before logging in or retrying.
                if attempt:
                    await self._invalidate_token(token)
                    logger.error('Vault rejected refreshed Kubernetes token')
                    return None
                token = await self._get_token(rejected_token=token)
                if not token:
                    return None
            except Exception as exc:
                logger.error('Vault request error: %s', type(exc).__name__)
                return None
        return None

    async def read_secret(self, path: str) -> Optional[Dict[str, Any]]:
        """Read a secret from Vault KV v2."""
        result = await self._request('GET', f'{VAULT_MOUNT_PATH}/data/{path}')
        if result and 'data' in result and 'data' in result['data']:
            return result['data']['data']
        return None

    async def write_secret(self, path: str, data: Dict[str, Any]) -> bool:
        """Write a secret to Vault KV v2."""
        result = await self._request(
            'POST', f'{VAULT_MOUNT_PATH}/data/{path}', {'data': data}
        )
        return result is not None

    async def delete_secret(self, path: str) -> bool:
        """Delete a secret from Vault KV v2."""
        result = await self._request(
            'DELETE', f'{VAULT_MOUNT_PATH}/data/{path}'
        )
        return result is not None

    async def list_secrets(self, path: str) -> List[str]:
        """List secrets at a path in Vault KV v2."""
        result = await self._request(
            'LIST', f'{VAULT_MOUNT_PATH}/metadata/{path}'
        )
        if result and 'data' in result and 'keys' in result['data']:
            return result['data']['keys']
        return []


# Singleton client instance
_client: Optional[VaultClient] = None


def get_vault_client() -> VaultClient:
    """Get the singleton Vault client instance."""
    global _client
    if _client is None:
        _client = VaultClient()
    return _client
