"""Worker database read failures remain distinct from empty results."""
from unittest.mock import AsyncMock, MagicMock
import pytest
from a2a_server import database


@pytest.mark.asyncio
async def test_database_strict_mode_distinguishes_missing_pool(monkeypatch):
    monkeypatch.setattr(database, 'get_pool', AsyncMock(return_value=None))
    assert await database.db_list_workers() == []
    with pytest.raises(RuntimeError, match='Worker database unavailable'):
        await database.db_list_workers(tenant_id='tenant-a', strict=True)


@pytest.mark.asyncio
async def test_database_strict_mode_propagates_query_failure(monkeypatch):
    pool = MagicMock()
    pool.acquire.return_value.__aenter__ = AsyncMock(
        side_effect=RuntimeError('connection unavailable')
    )
    pool.acquire.return_value.__aexit__ = AsyncMock(return_value=False)
    monkeypatch.setattr(database, 'get_pool', AsyncMock(return_value=pool))
    assert await database.db_list_workers() == []
    with pytest.raises(RuntimeError, match='connection unavailable'):
        await database.db_list_workers(tenant_id='tenant-a', strict=True)
