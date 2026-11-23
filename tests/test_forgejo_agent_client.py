from __future__ import annotations

import json

import httpx
import pytest

from a2a_server import forgejo_agent_client as client


@pytest.fixture(autouse=True)
def _settings(monkeypatch):
    monkeypatch.setenv('FORGEJO_API_URL', 'https://forgejo.example/api/v1')
    monkeypatch.setenv('FORGEJO_TOKEN', 'top-secret-token')
    monkeypatch.setattr(client, '_HTTP_CLIENT', None)


@pytest.mark.asyncio
async def test_create_and_update_use_repository_api(monkeypatch):
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        path = request.url.path
        if request.method == 'POST' and path.endswith('/agent/tasks'):
            return httpx.Response(
                201,
                json={
                    'id': 42,
                    'html_url': 'https://forgejo.example/acme/widgets/agent/tasks/42',
                },
            )
        if request.method == 'PATCH':
            return httpx.Response(200, json={'id': 42, 'status': 'running'})
        return httpx.Response(201, json={'id': 99, 'sequence': 1})

    transport = httpx.MockTransport(handler)
    original = httpx.AsyncClient
    monkeypatch.setattr(
        httpx,
        'AsyncClient',
        lambda **kwargs: original(transport=transport, **kwargs),
    )

    task = await client.create_task(
        repo='acme/widgets',
        operation='fix',
        prompt='Fix issue 7',
        idempotency_key='issue-7-comment-9',
        issue_index=7,
        metadata={'authorization': 'must-not-leak'},
    )
    assert task['id'] == 42
    await client.update_task(repo='acme/widgets', task_id=42, status='running')


    assert [request.url.path for request in requests] == [
        '/api/v1/repos/acme/widgets/agent/tasks',
        '/api/v1/repos/acme/widgets/agent/tasks/42',
    ]
    assert all(
        request.headers['authorization'] == 'token top-secret-token'
        for request in requests
    )
    create_payload = json.loads(requests[0].content)
    assert create_payload['metadata']['authorization'] == '[REDACTED]'


@pytest.mark.asyncio
async def test_request_reuses_async_client(monkeypatch):
    instances = []

    class Response:
        status_code = 200
        text = ''
        content = b'{}'

        @staticmethod
        def json():
            return {}

    class FakeClient:
        def __init__(self, *, timeout):
            assert timeout == 30
            self.is_closed = False
            self.requests = []
            instances.append(self)

        async def request(self, method, url, **kwargs):
            self.requests.append((method, url, kwargs))
            return Response()

    monkeypatch.setattr(client.httpx, 'AsyncClient', FakeClient)

    await client._request(
        'GET',
        '/repos/acme/widgets/agent/tasks/1',
        base_url='https://forge.example',
    )
    await client._request(
        'GET',
        '/repos/acme/widgets/agent/tasks/2',
        base_url='https://forge.example',
    )

    assert len(instances) == 1
    assert len(instances[0].requests) == 2
    assert instances[0].requests[0][2]['headers']['Authorization'] == (
        'token top-secret-token'
    )
