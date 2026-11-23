"""Client for Forgejo's first-party repository coding-agent APIs."""

from __future__ import annotations

import os

from collections.abc import Mapping
from typing import Any
from urllib.parse import quote

import httpx


_SECRET_KEYS = {
    'access_token',
    'api_key',
    'apikey',
    'authorization',
    'cookie',
    'password',
    'passwd',
    'private_key',
    'refresh_token',
    'secret',
    'token',
}

_HTTP_CLIENT: httpx.AsyncClient | None = None


def _setting(name: str, default: str = '') -> str:
    return os.environ.get(name, default).strip()


def _api_base(explicit: str = '') -> str:
    base = explicit.strip() or _setting('FORGEJO_API_URL')
    if not base:
        raise RuntimeError('FORGEJO_API_URL is not configured')
    return base.rstrip('/')


def _token() -> str:
    token = _setting('FORGEJO_TOKEN')
    if not token:
        raise RuntimeError('FORGEJO_TOKEN is not configured')
    return token


def _repo_path(repo: str) -> str:
    owner, name = repo.split('/', 1)
    return f'/repos/{quote(owner, safe="")}/{quote(name, safe="")}'


def _redact(value: Any, key: str = '') -> Any:
    normalized = key.lower().replace('-', '_')
    if normalized in _SECRET_KEYS:
        return '[REDACTED]'
    if isinstance(value, Mapping):
        return {
            str(child_key): _redact(child_value, str(child_key))
            for child_key, child_value in value.items()
        }
    if isinstance(value, list):
        return [_redact(item) for item in value]
    return value


async def _request(
    method: str,
    path: str,
    *,
    base_url: str = '',
    payload: dict[str, Any] | None = None,
) -> dict[str, Any]:
    global _HTTP_CLIENT
    if _HTTP_CLIENT is None or _HTTP_CLIENT.is_closed:
        _HTTP_CLIENT = httpx.AsyncClient(timeout=30)
    response = await _HTTP_CLIENT.request(
        method,
        f'{_api_base(base_url)}{path}',
        headers={
            'Authorization': f'token {_token()}',
            'Accept': 'application/json',
        },
        json=_redact(payload) if payload is not None else None,
    )
    if response.status_code >= 400:
        detail = response.text[:400]
        raise RuntimeError(
            f'Forgejo agent API {method} {path} failed '
            f'({response.status_code}): {detail}'
        )
    data = response.json() if response.content else {}
    if not isinstance(data, dict):
        raise RuntimeError(f'Forgejo agent API {path} returned a non-object')
    return data


async def create_task(
    *,
    repo: str,
    operation: str,
    prompt: str,
    idempotency_key: str,
    issue_index: int = 0,
    pull_request_index: int = 0,
    head_sha: str = '',
    metadata: dict[str, Any] | None = None,
    base_url: str = '',
) -> dict[str, Any]:
    """Create or retrieve an idempotent Forgejo-owned coding-agent task."""
    return await _request(
        'POST',
        f'{_repo_path(repo)}/agent/tasks',
        base_url=base_url,
        payload={
            'operation': operation,
            'prompt': prompt,
            'issue_index': issue_index,
            'pull_request_index': pull_request_index,
            'head_sha': head_sha,
            'idempotency_key': idempotency_key,
            'metadata': metadata or {},
        },
    )


async def get_task(
    *, repo: str, task_id: int, base_url: str = ''
) -> dict[str, Any]:
    """Read one Forgejo-owned coding-agent task."""
    return await _request(
        'GET',
        f'{_repo_path(repo)}/agent/tasks/{task_id}',
        base_url=base_url,
    )


async def update_task(
    *,
    repo: str,
    task_id: int,
    base_url: str = '',
    **fields: Any,
) -> dict[str, Any]:
    """Update Forgejo task lifecycle or CodeTether linkage fields."""
    payload = {key: value for key, value in fields.items() if value is not None}
    return await _request(
        'PATCH',
        f'{_repo_path(repo)}/agent/tasks/{task_id}',
        base_url=base_url,
        payload=payload,
    )
