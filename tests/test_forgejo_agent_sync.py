from __future__ import annotations

import pytest
from a2a_server import forgejo_agent_client


@pytest.mark.asyncio
async def test_dispatch_creates_forgejo_task_before_codetether_and_links_it(
    monkeypatch,
):
    from a2a_server import forgejo_webhooks, persistent_worker_pool

    calls: list[tuple[str, dict]] = []

    async def fake_json(method, base, path, payload=None):
        assert method == 'GET'
        return {
            'default_branch': 'main',
            'clone_url': 'https://forgejo.example/acme/widgets.git',
        }

    async def fake_workspace(
        ctx, clone_url, branch, token, *, workspace_branch=None
    ):
        assert workspace_branch == 'codetether/issue-7'
        return 'workspace-1'

    async def fake_routing():
        return {'required_capabilities': ['persistent-workspace']}

    async def fake_create(**kwargs):
        calls.append(('forgejo-create', kwargs))
        return {
            'id': 42,
            'html_url': 'https://forgejo.example/acme/widgets/agent/tasks/42',
        }

    async def fake_dispatch(**kwargs):
        calls.append(('codetether-dispatch', kwargs))
        return 'codetether-77'

    async def fake_update(**kwargs):
        calls.append(('forgejo-update', kwargs))
        return {'id': 42}

    monkeypatch.setenv('FORGEJO_TOKEN', 'secret')
    monkeypatch.setattr(forgejo_webhooks, 'forgejo_json', fake_json)
    monkeypatch.setattr(forgejo_webhooks, '_ensure_workspace', fake_workspace)
    monkeypatch.setattr(forgejo_webhooks, 'resolve_task_target', fake_routing)
    monkeypatch.setattr(forgejo_agent_client, 'create_task', fake_create)
    monkeypatch.setattr(forgejo_agent_client, 'update_task', fake_update)
    monkeypatch.setattr(
        persistent_worker_pool, 'create_and_dispatch_task', fake_dispatch
    )

    result = await forgejo_webhooks._dispatch(
        {
            'repo': 'acme/widgets',
            'number': 7,
            'is_pr': False,
            'body': '@codetether fix this issue',
            'repo_data': {},
            'comment_id': 9,
            'html_url': 'https://forgejo.example/acme/widgets/issues/7',
            'actor_login': 'alice',
        },
        'https://forgejo.example/api/v1',
    )

    assert [name for name, _ in calls] == [
        'forgejo-create',
        'codetether-dispatch',
        'forgejo-update',
    ]
    dispatch_metadata = calls[1][1]['metadata']
    assert "CodeTether's server publishes" in calls[0][1]['prompt']
    assert (
        'Do not retrieve additional Vault credentials' in calls[0][1]['prompt']
    )
    assert 'commit, and push' in calls[0][1]['prompt']
    assert dispatch_metadata['forgejo_agent_task_id'] == 42
    assert (
        dispatch_metadata['post_clone_task']['metadata'][
            'forgejo_agent_task_id'
        ]
        == 42
    )
    assert calls[2][1]['external_task_id'] == 'codetether-77'
    assert result['forgejo_agent_task_id'] == 42
    assert result['forgejo_agent_task_url'].endswith('/agent/tasks/42')
