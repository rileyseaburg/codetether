"""Signed, read-only CodeTether Agent session transcripts."""

# Recursive worker message/tool payloads are untyped JSON by contract.
# ruff: noqa: ANN401, E501

from __future__ import annotations

import hashlib
import hmac
import os
import time

from typing import Any
from urllib.parse import quote, urlencode


from a2a_server import database as db
from a2a_server.monitor_api import _get_session_messages_impl



_DEFAULT_TTL_SECONDS = 7 * 24 * 60 * 60
_SECRET_KEYS = {
    'authorization',
    'cookie',
    'password',
    'passwd',
    'secret',
    'token',
    'api_key',
    'apikey',
    'private_key',
    'access_token',
    'refresh_token',
}


def _signing_secret() -> bytes:
    value = (
        os.getenv('CODETETHER_SESSION_VIEW_SECRET')
        or os.getenv('FORGEJO_WEBHOOK_SECRET')
        or ''
    )
    if not value:
        raise RuntimeError('session view signing secret is not configured')
    return value.encode()


def _signature(task_id: str, expires: int) -> str:
    message = f'{task_id}:{expires}'.encode()
    return hmac.new(_signing_secret(), message, hashlib.sha256).hexdigest()


def build_task_session_url(
    task_id: str,
    *,
    base_url: str | None = None,
    expires: int | None = None,
) -> str | None:
    """Build an expiring task-scoped session URL for Forgejo comments."""
    if not task_id:
        return None
    origin = (base_url or os.getenv('CODETETHER_PUBLIC_URL') or '').rstrip('/')
    if not origin:
        return None
    try:
        deadline = expires or int(time.time()) + int(
            os.getenv(
                'CODETETHER_SESSION_VIEW_TTL_SECONDS', _DEFAULT_TTL_SECONDS
            )
        )
        query = urlencode(
            {'expires': deadline, 'signature': _signature(task_id, deadline)}
        )
    except (RuntimeError, TypeError, ValueError):
        return None
    return f'{origin}/sessions/tasks/{quote(task_id, safe="")}?{query}'




def _redact(value: Any, key: str = '') -> Any:
    """Recursively redact common credential fields before rendering."""
    if key.lower() in _SECRET_KEYS:
        return '[REDACTED]'
    if isinstance(value, dict):
        return {str(k): _redact(v, str(k)) for k, v in value.items()}
    if isinstance(value, list):
        return [_redact(item) for item in value]
    if isinstance(value, tuple):
        return [_redact(item) for item in value]
    return value


def _task_session_id(task: dict[str, Any]) -> str | None:
    metadata = task.get('metadata') or {}
    return (
        str(
            task.get('session_id')
            or metadata.get('session_id')
            or metadata.get('resume_session_id')
            or ''
        )
        or None
    )


async def _task_messages(
    task: dict[str, Any], limit: int
) -> tuple[str | None, list[dict[str, Any]]]:
    session_id = _task_session_id(task)
    if not session_id:
        return None, []
    workspace_id = str(
        task.get('workspace_id') or task.get('codebase_id') or ''
    )
    messages: list[dict[str, Any]] = []
    if workspace_id:
        try:
            merged = await _get_session_messages_impl(
                workspace_id, session_id, limit
            )
            messages = list(merged.get('messages') or [])
        except Exception:
            messages = []
    if not messages:
        messages = await db.db_list_messages(session_id=session_id, limit=limit)
    return session_id, [_redact(message) for message in messages]
