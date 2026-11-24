"""The temporary Python shim must leave schema ownership with Rust."""
import asyncio
import os
from unittest.mock import AsyncMock

os.environ.setdefault('DATABASE_URL', 'postgresql://test:test@localhost/test')
import pytest
from a2a_server import database, native_migrations, schema_startup


@pytest.mark.asyncio
async def test_startup_delegates_without_taking_a_database_lock(monkeypatch):
    expected = {'applied': ['017_perpetual_loops'], 'skipped': [], 'failed': []}
    migrate = AsyncMock(return_value=expected)
    monkeypatch.setattr(database, 'db_run_migrations', migrate)
    assert await schema_startup.ensure_schema() == expected
    migrate.assert_awaited_once_with()


@pytest.mark.asyncio
async def test_startup_propagates_native_failure(monkeypatch):
    monkeypatch.setattr(database, 'db_run_migrations', AsyncMock(side_effect=RuntimeError('failed')))
    with pytest.raises(RuntimeError, match='failed'):
        await schema_startup.ensure_schema()


@pytest.mark.asyncio
async def test_concurrent_pool_requests_wait_for_native_schema(monkeypatch):
    import asyncpg
    monkeypatch.setattr(database, '_pool', None)
    monkeypatch.setattr(database, '_initialized', False)
    monkeypatch.setattr(database, '_pool_lock', asyncio.Lock())
    monkeypatch.setattr(database, '_schema_lock', asyncio.Lock())
    entered, release = asyncio.Event(), asyncio.Event()
    async def migrate(url):
        entered.set()
        await release.wait()
        return {'applied': [], 'skipped': [], 'failed': []}
    run = AsyncMock(side_effect=migrate)
    monkeypatch.setattr(native_migrations, 'run', run)
    pool = object()
    create = AsyncMock(return_value=pool)
    monkeypatch.setattr(asyncpg, 'create_pool', create)
    first = asyncio.create_task(database.get_pool())
    await entered.wait()
    second = asyncio.create_task(database.get_pool())
    await asyncio.sleep(0)
    assert database._pool is None
    create.assert_not_awaited()
    release.set()
    assert await first is pool and await second is pool
    run.assert_awaited_once_with(database.DATABASE_URL)
    create.assert_awaited_once()


@pytest.mark.asyncio
async def test_failed_migration_never_publishes_pool_and_can_retry(monkeypatch):
    import asyncpg
    monkeypatch.setattr(database, '_pool', None)
    monkeypatch.setattr(database, '_initialized', False)
    monkeypatch.setattr(database, '_pool_lock', asyncio.Lock())
    monkeypatch.setattr(database, '_schema_lock', asyncio.Lock())
    run = AsyncMock(side_effect=RuntimeError('migration failed'))
    create = AsyncMock(return_value=object())
    monkeypatch.setattr(native_migrations, 'run', run)
    monkeypatch.setattr(asyncpg, 'create_pool', create)
    with pytest.raises(RuntimeError, match='migration failed'):
        await database.get_pool()
    assert database._pool is None and not database._initialized
    create.assert_not_awaited()
    run.side_effect = None
    run.return_value = {'applied': [], 'skipped': [], 'failed': []}
    assert await database.get_pool() is create.return_value
    assert database._initialized
