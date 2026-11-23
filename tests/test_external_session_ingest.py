"""Tests for ingesting non-CodeTether sessions (e.g. VS Code chat transcripts)."""

import pytest
import pytest_asyncio
from fastapi import FastAPI
from httpx import ASGITransport, AsyncClient

from a2a_server.monitor_api import agent_router
import a2a_server.monitor_api as monitor_api


@pytest_asyncio.fixture
async def client(monkeypatch):
    app = FastAPI()
    app.include_router(agent_router)

    # Ensure no Redis is consulted during tests.
    monkeypatch.delenv('A2A_REDIS_URL', raising=False)

    transport = ASGITransport(app=app)
    async with AsyncClient(transport=transport, base_url='http://test') as ac:
        yield ac






@pytest.mark.asyncio
async def test_list_sessions_merges_db_sessions_into_worker_sync(monkeypatch, client):
    codebase_id = 'cb_merge'
    monkeypatch.delenv('A2A_AUTH_TOKENS', raising=False)
    monitor_api._get_auth_tokens_set.cache_clear()

    # No bridge (so list_sessions uses the in-memory worker cache).
    monkeypatch.setattr(monitor_api, 'get_agent_bridge', lambda: None)

    monkeypatch.setitem(
        monitor_api._worker_sessions,
        codebase_id,
        [
            {
                'id': 's1',
                'title': 'Worker session',
                'updated_at': '2025-01-01T00:00:02Z',
            }
        ],
    )

    async def fake_db_list_sessions(codebase_id: str, limit: int = 500):
        return [
            {
                'id': 's1',
                'codebase_id': codebase_id,
                'title': 'DB session',
                'updated_at': '2025-01-01T00:00:01Z',
            },
            {
                'id': 's2',
                'codebase_id': codebase_id,
                'title': 'External session',
                'updated_at': '2025-01-01T00:00:03Z',
            },
        ]

    monkeypatch.setattr(monitor_api.db, 'db_list_sessions', fake_db_list_sessions)

    resp = await client.get(f'/v1/agent/codebases/{codebase_id}/sessions')
    assert resp.status_code == 200
    body = resp.json()
    assert body['source'] == 'worker_sync'
    ids = {s.get('id') for s in body['sessions']}
    assert ids == {'s1', 's2'}

