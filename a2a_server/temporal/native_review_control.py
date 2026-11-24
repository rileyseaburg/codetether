"""Legacy callback bridge to authenticated Rust cancellation."""

import asyncio
import http.client
import ipaddress
import json
import os

from http import HTTPStatus
from pathlib import Path
from urllib.parse import urlsplit


MAX_TOKEN_BYTES = 4096
MAX_RESPONSE_BYTES = 65536


def _request(path, payload) -> dict:
    url = urlsplit(
        os.getenv('CODETETHER_NATIVE_API_URL', 'http://127.0.0.1:8003')
    )
    if (
        url.scheme != 'http'
        or not url.hostname
        or not ipaddress.ip_address(url.hostname).is_loopback
        or url.username is not None
        or url.password is not None
        or url.path not in ('', '/')
        or url.query
        or url.fragment
    ):
        raise ValueError(
            'Native API must be a configured loopback HTTP endpoint'
        )
    token_path = os.environ['CODETETHER_NATIVE_API_TOKEN_FILE']
    with Path(token_path).open('rb') as stream:
        raw = stream.read(MAX_TOKEN_BYTES + 1)
    if len(raw) > MAX_TOKEN_BYTES:
        raise ValueError('Native API credential is too large')
    token = raw.strip().decode('ascii')
    if (
        not token
        or len(token) > MAX_TOKEN_BYTES
        or any(ord(c) <= 32 or ord(c) == 127 for c in token)  # noqa: PLR2004
    ):
        raise ValueError('Invalid native API credential')
    conn = http.client.HTTPConnection(
        url.hostname, url.port or 8003, timeout=30
    )
    try:
        conn.request(
            'POST',
            path,
            body=json.dumps(payload),
            headers={
                'Authorization': f'Bearer {token}',
                'Content-Type': 'application/json',
            },
        )
        response = conn.getresponse()
        body = response.read(MAX_RESPONSE_BYTES + 1)
        if response.status != HTTPStatus.OK or len(body) > MAX_RESPONSE_BYTES:
            raise RuntimeError('Native cancellation was not confirmed')
        result = json.loads(body)
        if not isinstance(result, dict):
            raise RuntimeError('Invalid native cancellation receipt')
        return result
    finally:
        conn.close()


def _cancel(task) -> bool:
    metadata = task.get('metadata') or {}
    if metadata.get('review_owner') is not True:
        raise ValueError('Native review owner required')
    payload = {
        'tenant_id': task['tenant_id'],
        'owner_task_id': task['id'],
        'workspace_id': task['workspace_id'],
        'repository': metadata['repo'],
        'pr_number': metadata['pr_number'],
        'head_sha': metadata['pr_head_sha'],
        'attempt': metadata['review_attempt'],
    }
    result = _request('/v1/agent/forgejo/review-owner/cancel', payload)
    if (
        not isinstance(result, dict)
        or set(result)
        != {
            'cancellation_committed',
            'affected_tasks',
            'notifications_delivered',
        }
        or result['cancellation_committed'] is not True
        or type(result['affected_tasks']) is not int
        or result['affected_tasks'] < 0
        or type(result['notifications_delivered']) is not bool
    ):
        raise RuntimeError('Invalid native cancellation receipt')
    return True


async def cancel_review_owner(task) -> bool:
    """Confirm the native commit; notification delivery remains separate."""
    return await asyncio.to_thread(_cancel, task)


def _cancel_legacy(task) -> bool:
    metadata = task.get('metadata') or {}
    if metadata.get('temporal_orchestrated') is not True:
        raise ValueError('Legacy workflow task required')
    result = _request(
        '/v1/agent/forgejo/legacy-task/cancel',
        {
            'tenant_id': task['tenant_id'],
            'workspace_id': task['workspace_id'],
            'task_id': task['id'],
            'repository': metadata['repo'],
            'issue_number': metadata['issue_number'],
            'api_base': metadata['forgejo_api_url'],
        },
    )
    if (
        set(result) != {'cancellation_committed', 'cancellation_complete'}
        or result['cancellation_committed'] is not True
        or result['cancellation_complete'] is not True
    ):
        raise RuntimeError('Native cancellation remains unconfirmed')
    return True


async def cancel_legacy_task(task) -> bool:
    """Retry pending acknowledgments; never finalize from a request receipt."""
    return await asyncio.to_thread(_cancel_legacy, task)
