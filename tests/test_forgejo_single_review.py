"""Legacy workflow attachment to Rust-owned reviews."""
from unittest.mock import AsyncMock

import pytest

@pytest.mark.asyncio
async def test_native_workflow_attaches_to_owner_without_spawning_legacy_review(
    monkeypatch,
):
    from a2a_server import forgejo_automation as automation
    from a2a_server import forgejo_review_owner

    monkeypatch.setenv('FORGEJO_SINGLE_REVIEW_REPOS', 'owner/repo')
    monkeypatch.setattr(
        automation,
        'forgejo_json',
        AsyncMock(
            return_value={
                'number': 7,
                'state': 'open',
                'head': {'sha': 'head', 'ref': 'branch'},
            }
        ),
    )
    owner = AsyncMock(return_value='owner-id')
    monkeypatch.setattr(forgejo_review_owner, 'ensure_review', owner)
    legacy = AsyncMock()
    monkeypatch.setattr(automation, '_task_exists', legacy)
    result = await automation.create_forgejo_review_task(
        {
            'status': 'completed',
            'metadata': {
                'repo': 'owner/repo',
                'pr_number': 7,
                'forgejo_api_url': 'https://forge.example/api/v1',
                'workspace_id': 'workspace',
                'branch_name': 'branch',
                'workflow_stage': 'code',
            },
        }
    )
    assert result == 'owner-id'
    legacy.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize('condition', ['ready', 'missing', 'foreign_head', 'closed', 'draft'])
async def test_legacy_lookup_never_creates_a_review(monkeypatch, condition):
    from a2a_server import database, forgejo_review_owner, forgejo_webhooks
    from a2a_server.temporal import config

    monkeypatch.setenv('FORGEJO_SINGLE_REVIEW_REPOS', 'owner/repo')
    monkeypatch.setenv('FORGEJO_API_URL', 'https://forgejo.example/api/v1')
    head = 'a' * 40
    task_id, workflow_id = forgejo_review_owner.identities('owner/repo', 7, head)
    pr = {'state': 'closed' if condition == 'closed' else 'open',
          'draft': condition == 'draft', 'head': {'sha': head}}
    task = {'id': task_id, 'tenant_id': 'tenant', 'workspace_id': 'workspace',
            'metadata': {'source': 'forgejo-review-owner', 'review_owner': True,
                         'repo': 'owner/repo', 'pr_number': 7,
                         'pr_head_sha': 'b' * 40 if condition == 'foreign_head' else head,
                         'review_workflow_id': workflow_id}}
    monkeypatch.setattr(forgejo_webhooks, 'forgejo_json', AsyncMock(return_value=pr))
    monkeypatch.setattr(database, 'db_get_task', AsyncMock(return_value=None if condition == 'missing' else task))
    temporal = AsyncMock(side_effect=AssertionError('Rust owns this review'))
    monkeypatch.setattr(config, 'get_temporal_client', temporal)
    if condition == 'ready':
        assert await forgejo_review_owner.ensure_review('owner/repo', 7, expected_sha=head) == task_id
    else:
        with pytest.raises(RuntimeError):
            await forgejo_review_owner.ensure_review('owner/repo', 7, expected_sha=head)
    temporal.assert_not_awaited()
