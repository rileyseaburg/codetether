"""Loopback transport checks for the legacy cancellation bridge."""

import json
import threading

from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import AsyncMock

import pytest

from temporalio.exceptions import ApplicationError

from a2a_server.temporal import activities
from a2a_server.temporal.native_review_control import cancel_review_owner


TASK = {
    'id': 'owner',
    'tenant_id': 'tenant',
    'workspace_id': 'workspace',
    'metadata': {
        'review_owner': True,
        'repo': 'owner/repo',
        'pr_number': 7,
        'pr_head_sha': 'a' * 40,
        'review_attempt': 2,
    },
}


@pytest.mark.asyncio
@pytest.mark.parametrize(
    'status,committed', [(200, True), (409, False), (503, False)]
)
async def test_bridge_sends_scoped_cancellation_and_requires_commit(
    tmp_path, monkeypatch, status, committed
):
    token = tmp_path / 'token'
    token.write_text('test-token\n')
    monkeypatch.setenv('CODETETHER_NATIVE_API_TOKEN_FILE', str(token))
    received = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            received.append(
                (
                    self.path,
                    self.headers['Authorization'],
                    json.loads(
                        self.rfile.read(int(self.headers['Content-Length']))
                    ),
                )
            )
            body = json.dumps(
                {
                    'cancellation_committed': True,
                    'affected_tasks': 3,
                    'notifications_delivered': False,
                }
            ).encode()
            self.send_response(status)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(('127.0.0.1', 0), Handler)
    server.timeout = 5
    worker = threading.Thread(target=server.handle_request)
    worker.start()
    monkeypatch.setenv(
        'CODETETHER_NATIVE_API_URL', f'http://127.0.0.1:{server.server_port}'
    )
    try:
        if committed:
            assert await cancel_review_owner(TASK)
        else:
            with pytest.raises(RuntimeError, match='not confirmed'):
                await cancel_review_owner(TASK)
    finally:
        worker.join(timeout=6)
        server.server_close()
    assert not worker.is_alive()
    assert received == [
        (
            '/v1/agent/forgejo/review-owner/cancel',
            'Bearer test-token',
            {
                'tenant_id': 'tenant',
                'owner_task_id': 'owner',
                'workspace_id': 'workspace',
                'repository': 'owner/repo',
                'pr_number': 7,
                'head_sha': 'a' * 40,
                'attempt': 2,
            },
        )
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    'url',
    [
        'http://192.168.1.2:8003',
        'https://127.0.0.1',
        'http://user@127.0.0.1',
        'http://127.0.0.1/path',
    ],
)
async def test_bridge_rejects_nonlocal_or_ambiguous_destinations(
    monkeypatch, url
):
    monkeypatch.setenv('CODETETHER_NATIVE_API_URL', url)
    monkeypatch.delenv('CODETETHER_NATIVE_API_TOKEN_FILE', raising=False)
    with pytest.raises(ValueError, match='loopback'):
        await cancel_review_owner(TASK)


@pytest.mark.asyncio
async def test_temporal_native_owner_delegates_without_legacy_cancellation(
    monkeypatch,
):
    monkeypatch.setattr(
        activities, '_codetether_task', AsyncMock(return_value=TASK)
    )
    legacy = AsyncMock(side_effect=AssertionError('legacy mutation'))
    monkeypatch.setattr(
        'a2a_server.forgejo_agent_controls._cancel_codetether_task', legacy
    )
    native = AsyncMock(return_value=True)
    monkeypatch.setattr(
        'a2a_server.temporal.native_review_control.cancel_review_owner', native
    )
    assert await activities.cancel_task('owner')
    native.assert_awaited_once_with(TASK)
    legacy.assert_not_awaited()
    native.side_effect = RuntimeError('unavailable')
    with pytest.raises(ApplicationError) as failed:
        await activities.cancel_task('owner')
    assert failed.value.type == 'forgejo_cancel_task_failed'
    legacy.assert_not_awaited()
