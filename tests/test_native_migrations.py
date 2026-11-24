"""Bounded subprocess transport while Python callers finish migrating."""
import asyncio
from unittest.mock import AsyncMock

import pytest
from a2a_server import native_migrations as native


class Process:
    def __init__(self, raw=None, status=0):
        self.stdout = asyncio.StreamReader()
        if raw is not None:
            self.stdout.feed_data(raw)
            self.stdout.feed_eof()
        self.status = status
        self.returncode = None
        self.killed = False

    async def wait(self):
        self.returncode = self.status
        return self.status

    def kill(self):
        self.killed = True
        self.status = -9


@pytest.mark.asyncio
async def test_run_uses_environment_and_waits_for_exit(monkeypatch):
    process = Process(b'{"applied":["001_test"],"skipped":[],"failed":[]}')
    spawn = AsyncMock(return_value=process)
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', spawn)
    monkeypatch.setenv('CODETETHER_MIGRATE_BIN', '/fixture/migrate')
    result = await native.run('postgresql://secret@localhost/test')
    assert result['applied'] == ['001_test']
    assert spawn.call_args.args == ('/fixture/migrate', '--json')
    assert spawn.call_args.kwargs['env']['DATABASE_URL'] == 'postgresql://secret@localhost/test'
    assert process.returncode == 0


@pytest.mark.parametrize('raw,status', [
    (b'{}', 0), (b'broken', 0),
    (b'{"applied":[],"skipped":[],"failed":[]}', 1),
    (b'{"applied":["same"],"skipped":["same"],"failed":[]}', 0),
    (b'{"applied":[],"skipped":[],"failed":["bad"]}', 0),
    (b'x' * 65537, 0),
])
@pytest.mark.asyncio
async def test_invalid_or_failed_output_is_not_success(monkeypatch, raw, status):
    process = Process(raw, status)
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', AsyncMock(return_value=process))
    with pytest.raises(RuntimeError):
        await native.run('private-sentinel')
    assert process.returncode is not None


@pytest.mark.asyncio
async def test_timeout_reaps_child(monkeypatch):
    process = Process()
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', AsyncMock(return_value=process))
    monkeypatch.setattr(native, '_TIMEOUT', .01)
    with pytest.raises(RuntimeError, match='timed out'):
        await native.run('unused')
    assert process.killed and process.returncode == -9


@pytest.mark.asyncio
async def test_cancellation_reaps_child(monkeypatch):
    process = Process()
    spawn = AsyncMock(return_value=process)
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', spawn)
    task = asyncio.create_task(native.run('unused'))
    await asyncio.sleep(0)
    spawn.assert_awaited_once()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert process.killed and process.returncode == -9


@pytest.mark.asyncio
async def test_fragmented_report_waits_for_eof(monkeypatch):
    process = Process()
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', AsyncMock(return_value=process))
    task = asyncio.create_task(native.run('unused'))
    await asyncio.sleep(0)
    process.stdout.feed_data(b'{"applied":[],')
    await asyncio.sleep(0)
    assert not task.done()
    process.stdout.feed_data(b'"skipped":[],"failed":[]}')
    process.stdout.feed_eof()
    assert await task == {'applied': [], 'skipped': [], 'failed': []}


@pytest.mark.asyncio
async def test_missing_binary_has_safe_actionable_error(monkeypatch):
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', AsyncMock(side_effect=OSError('private-sentinel')))
    with pytest.raises(RuntimeError) as error:
        await native.run('private-sentinel')
    assert 'CODETETHER_MIGRATE_BIN' in str(error.value)
    assert 'private-sentinel' not in str(error.value)


@pytest.mark.asyncio
async def test_rls_is_explicit_and_failure_propagates(monkeypatch):
    process = Process(b'{"applied":[],"skipped":[],"failed":[]}', status=1)
    spawn = AsyncMock(return_value=process)
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', spawn)
    monkeypatch.setenv('CODETETHER_MIGRATE_BIN', '/fixture/migrate')
    with pytest.raises(RuntimeError):
        await native.run('unused', enable_rls=True)
    assert spawn.call_args.args == ('/fixture/migrate', '--json', '--enable-rls')
