from types import SimpleNamespace

import pytest

from fastapi import HTTPException

from a2a_server import forgejo_automation as automation
from a2a_server import forgejo_webhooks
from a2a_server.github_app.settings import DEFAULT_MODEL_REF, TASK_PRIORITY


def test_vcs_automation_defaults_to_requested_openai_codex_model():
    assert DEFAULT_MODEL_REF == 'openai-codex/gpt-5.6-luna-fast:max'


PR = {
    'number': 5,
    'state': 'open',
    'html_url': 'https://forge.example/owner/repo/pulls/5',
    'head': {
        'sha': 'abc123',
        'ref': 'feature',
        'repo': {
            'full_name': 'owner/repo',
            'clone_url': 'https://forge.example/owner/repo.git',
        },
    },
}


def review_task(verdict='CHANGES_REQUESTED: tests fail'):
    return {
        'id': 'review-1',
        'status': 'completed',
        'result': verdict,
        'metadata': {
            'source': 'forgejo-webhook',
            'workflow_stage': 'review',
            'workspace_id': 'ws1',
            'repo': 'owner/repo',
            'issue_number': 5,
            'pr_number': 5,
            'branch_name': 'feature',
            'pr_head_sha': 'abc123',
            'forgejo_api_url': 'https://forge.example/api/v1',
            'forgejo_issue_url': PR['html_url'],
            'target_agent_name': 'harvester',
            'required_capabilities': ['persistent-workspace'],
        },
    }


class Acquire:
    def __init__(self, connection):
        self.connection = connection

    async def __aenter__(self):
        return self.connection

    async def __aexit__(self, *args):
        return None


class Pool:
    def __init__(self, connection):
        self.connection = connection

    def acquire(self):
        return Acquire(self.connection)


def install_database(monkeypatch, connection, *, task=None):
    async def get_pool():
        return Pool(connection)

    async def db_get_task(task_id):
        assert task_id == 'review-1'
        return task

    monkeypatch.setattr('a2a_server.database.get_pool', get_pool, raising=False)
    monkeypatch.setattr(
        'a2a_server.database.db_get_task', db_get_task, raising=False
    )


@pytest.mark.asyncio
async def test_publish_review_is_semantic_and_idempotent(monkeypatch):
    calls = []

    async def fake_json(method, base, path, payload=None):
        calls.append((method, base, path, payload))
        if method == 'GET':
            return []
        return {'id': 44}

    monkeypatch.setattr(automation, 'forgejo_json', fake_json)
    result = await automation.publish_forgejo_review(review_task())
    assert result == {
        'published': True,
        'duplicate': False,
        'event': 'REQUEST_CHANGES',
        'review_id': 44,
    }
    assert calls[1][3]['event'] == 'REQUEST_CHANGES'
    assert calls[1][3]['commit_id'] == 'abc123'
    assert automation.review_marker('review-1') in calls[1][3]['body']

    calls.clear()

    async def existing(method, base, path, payload=None):
        calls.append(method)
        return [
            {
                'id': 44,
                'state': 'REQUEST_CHANGES',
                'body': automation.review_marker('review-1'),
            }
        ]

    monkeypatch.setattr(automation, 'forgejo_json', existing)
    duplicate = await automation.publish_forgejo_review(review_task())
    assert duplicate['duplicate'] is True
    assert calls == ['GET']


@pytest.mark.asyncio
async def test_publish_review_comments_when_bot_cannot_approve_own_pr(
    monkeypatch,
):
    calls = []

    async def fake_json(method, base, path, payload=None):
        calls.append((method, payload.copy() if payload else None))
        if method == 'GET':
            return []
        if payload['event'] == 'APPROVED':
            raise HTTPException(
                502,
                'Forgejo API POST failed: '
                '{"message":"approve your own pull is not allowed"}',
            )
        return {'id': 45}

    monkeypatch.setattr(automation, 'forgejo_json', fake_json)

    result = await automation.publish_forgejo_review(
        review_task('APPROVED: no blocking findings')
    )

    assert [
        payload['event'] for method, payload in calls if method == 'POST'
    ] == [
        'APPROVED',
        'COMMENT',
    ]
    assert result == {
        'published': True,
        'duplicate': False,
        'event': 'COMMENT',
        'review_id': 45,
    }


@pytest.mark.asyncio
async def test_publish_review_does_not_mask_unrelated_forgejo_error(
    monkeypatch,
):
    async def fake_json(method, base, path, payload=None):
        if method == 'GET':
            return []
        raise HTTPException(502, 'Forgejo API POST failed: stale commit')

    monkeypatch.setattr(automation, 'forgejo_json', fake_json)

    with pytest.raises(HTTPException, match='stale commit'):
        await automation.publish_forgejo_review(
            review_task('APPROVED: no blocking findings')
        )


@pytest.mark.asyncio
async def test_review_request_rejects_bots_and_requests_human(monkeypatch):
    calls = []

    async def fake_json(*args):
        calls.append(args)
        return []

    monkeypatch.setattr(automation, 'forgejo_json', fake_json)
    assert not await automation.request_forgejo_review(
        base='https://forge.example/api/v1',
        repo='owner/repo',
        pr_number=5,
        reviewer='codetether-bot',
    )
    assert await automation.request_forgejo_review(
        base='https://forge.example/api/v1',
        repo='owner/repo',
        pr_number=5,
        reviewer='alice',
    )
    assert calls[0][3] == {'reviewers': ['alice']}


@pytest.mark.asyncio
async def test_changes_requested_creates_exactly_one_fix(monkeypatch):
    dispatched = []

    class Connection:
        async def fetchrow(self, query, *params):
            assert "workflow_stage' = 'fix'" in query
            return {
                'attempts': 0,
                'active': False,
                'review_already_handled': False,
            }

    install_database(monkeypatch, Connection())

    async def fake_json(method, base, path, payload=None):
        assert method == 'GET'
        return PR

    async def fake_dispatch(**kwargs):
        dispatched.append(kwargs)
        return 'fix-1'

    monkeypatch.setattr(automation, 'forgejo_json', fake_json)
    monkeypatch.setattr(
        'a2a_server.persistent_worker_pool.create_and_dispatch_task',
        fake_dispatch,
    )
    task_id = await automation.create_forgejo_fix_followup(review_task())
    assert task_id == 'fix-1'
    assert dispatched[0]['priority'] == TASK_PRIORITY
    assert dispatched[0]['model_ref'] == DEFAULT_MODEL_REF
    assert dispatched[0]['metadata']['fix_followup'] == 'true'
    assert dispatched[0]['metadata']['review_task_id'] == 'review-1'

    class ActiveConnection:
        async def fetchrow(self, query, *params):
            return {
                'attempts': 1,
                'active': True,
                'review_already_handled': False,
            }

    install_database(monkeypatch, ActiveConnection())
    assert await automation.create_forgejo_fix_followup(review_task()) is None
    assert len(dispatched) == 1

    class CompletedSameReviewConnection:
        async def fetchrow(self, query, *params):
            assert params[-1] == 'review-1'
            return {
                'attempts': 1,
                'active': False,
                'review_already_handled': True,
            }

    install_database(monkeypatch, CompletedSameReviewConnection())
    assert await automation.create_forgejo_fix_followup(review_task()) is None
    assert len(dispatched) == 1


@pytest.mark.asyncio
async def test_issue_code_completion_discovers_created_pr_by_branch(
    monkeypatch,
):
    dispatched = []

    class Connection:
        async def fetchrow(self, query, *params):
            return None

    install_database(monkeypatch, Connection())

    async def fake_json(method, base, path, payload=None):
        assert method == 'GET'
        assert 'state=open' in path
        return [PR]

    async def fake_dispatch(**kwargs):
        dispatched.append(kwargs)
        return 'review-issue-pr'

    async def fake_request(**kwargs):
        return True

    monkeypatch.setattr(automation, 'forgejo_json', fake_json)
    monkeypatch.setattr(automation, 'request_forgejo_review', fake_request)
    monkeypatch.setattr(
        'a2a_server.persistent_worker_pool.create_and_dispatch_task',
        fake_dispatch,
    )
    code_task = {
        'id': 'code-issue-1',
        'status': 'completed',
        'metadata': {
            'source': 'forgejo-webhook',
            'workflow_stage': 'code',
            'workspace_id': 'ws1',
            'repo': 'owner/repo',
            'issue_number': 12,
            'pr_number': None,
            'branch_name': 'feature',
            'forgejo_api_url': 'https://forge.example/api/v1',
            'trigger_actor_login': 'alice',
        },
    }
    task_id = await automation.create_forgejo_review_task(code_task)
    assert task_id == 'review-issue-pr'
    assert dispatched[0]['metadata']['pr_number'] == 5
    assert dispatched[0]['metadata']['pr_head_sha'] == 'abc123'
    assert dispatched[0]['model_ref'] == DEFAULT_MODEL_REF
    assert dispatched[0]['priority'] == TASK_PRIORITY





def test_forgejo_work_key_is_first_class():
    from a2a_server.persistent_worker_pool import _github_work_key

    metadata = {
        'source': 'forgejo-webhook',
        'forgejo_work_key': 'forgejo:owner/repo:5:review:abc123',
    }
    assert _github_work_key(metadata) == metadata['forgejo_work_key']
