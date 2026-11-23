"""The remaining GitHub hook must preserve the released status over a stale read."""

from __future__ import annotations

from unittest.mock import AsyncMock

import pytest

from a2a_server.github_app import task_status_hook as hook

TASK_ID = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'


def _github_task(status: str) -> dict:
    return {
        'id': TASK_ID,
        'status': status,
        'metadata': {
            'source': 'github-app',
            'workflow_stage': 'prepare',
            'temporal_orchestrated': True,
            'installation_id': 33,
            'repo': 'owner/repo',
            'issue_number': 18,
        },
    }


@pytest.fixture
def captured(monkeypatch: pytest.MonkeyPatch) -> list[dict]:
    monkeypatch.setenv("DATABASE_URL", "postgresql://test:test@localhost/test")
    seen: list[dict] = []

    async def _notify(task, worker_id=None):
        seen.append(task)

    monkeypatch.setattr(
        'a2a_server.github_app.task_completion.notify_issue_task_completion',
        _notify,
    )
    monkeypatch.setattr(
        'a2a_server.github_app.checks.ensure_task_check_run', AsyncMock()
    )
    return seen


@pytest.mark.asyncio
async def test_released_status_overrides_stale_database_read(
    monkeypatch: pytest.MonkeyPatch, captured: list[dict]
) -> None:
    async def _get_task(_task_id):
        # The status write has not landed yet.
        return _github_task('running')

    monkeypatch.setattr('a2a_server.database.db_get_task', _get_task)

    await hook.handle_github_app_terminal_task(
        TASK_ID, 'wrk-1', released_status='completed'
    )

    assert len(captured) == 1
    assert captured[0]['status'] == 'completed', (
        'the hook must signal the released status, not the stale read'
    )


@pytest.mark.asyncio
async def test_database_status_used_when_no_release_status_given(
    monkeypatch: pytest.MonkeyPatch, captured: list[dict]
) -> None:
    async def _get_task(_task_id):
        return _github_task('completed')

    monkeypatch.setattr('a2a_server.database.db_get_task', _get_task)

    await hook.handle_github_app_terminal_task(TASK_ID, 'wrk-1')

    assert captured[0]['status'] == 'completed'


@pytest.mark.asyncio
async def test_failed_release_is_reported_as_failed(
    monkeypatch: pytest.MonkeyPatch, captured: list[dict]
) -> None:
    async def _get_task(_task_id):
        return _github_task('running')

    monkeypatch.setattr('a2a_server.database.db_get_task', _get_task)

    await hook.handle_github_app_terminal_task(
        TASK_ID, 'wrk-1', released_status='failed'
    )

    assert captured[0]['status'] == 'failed'


@pytest.mark.asyncio
async def test_original_metadata_is_preserved(
    monkeypatch: pytest.MonkeyPatch, captured: list[dict]
) -> None:
    async def _get_task(_task_id):
        return _github_task('running')

    monkeypatch.setattr('a2a_server.database.db_get_task', _get_task)

    await hook.handle_github_app_terminal_task(
        TASK_ID, 'wrk-1', released_status='completed'
    )

    metadata = captured[0]['metadata']
    assert metadata['installation_id'] == 33
    assert metadata['workflow_stage'] == 'prepare'
    assert metadata['temporal_orchestrated'] is True


@pytest.mark.asyncio
async def test_missing_task_does_not_raise(
    monkeypatch: pytest.MonkeyPatch, captured: list[dict]
) -> None:
    async def _get_task(_task_id):
        return None

    monkeypatch.setattr('a2a_server.database.db_get_task', _get_task)

    await hook.handle_github_app_terminal_task(
        TASK_ID, 'wrk-1', released_status='completed'
    )

    assert captured == []
