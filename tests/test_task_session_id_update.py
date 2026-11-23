# ruff: noqa: PLR2004, SLF001

"""Regression tests for attaching CodeTether session IDs to running tasks.

We want workers to be able to report the active CodeTether `session_id` while a
long-running task is executing, so UIs can deep-link into the live session and
fetch messages.

Bridge timestamps remain idempotent while remaining Python producers migrate.
The retired HTTP status setter is covered by the native integration suite.
"""

import pytest


from a2a_server.agent_bridge import AgentBridge, AgentTaskStatus


@pytest.mark.asyncio
async def test_bridge_running_updates_preserve_started_at_and_set_session_id(
    tmp_path,
):
    bridge = AgentBridge(auto_start=False)

    cb = await bridge.register_codebase(
        name='test',
        path=str(tmp_path),
        description='',
        worker_id='wrk_test',
    )
    task = await bridge.create_task(codebase_id=cb.id, title='t', prompt='p')
    assert task is not None

    t1 = await bridge.update_task_status(
        task.id, status=AgentTaskStatus.RUNNING
    )
    assert t1 is not None
    started_at_1 = t1.started_at
    assert started_at_1 is not None

    t2 = await bridge.update_task_status(
        task.id,
        status=AgentTaskStatus.RUNNING,
        session_id='ses_test_123',
    )
    assert t2 is not None
    assert t2.session_id == 'ses_test_123'
    assert t2.started_at == started_at_1
