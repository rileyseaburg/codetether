"""Remaining task cancellation helper for Python Temporal activities."""

async def _cancel_codetether_task(task_id: str) -> bool:
    """Atomically cancel a task and its latest active run."""
    from a2a_server import database as db

    pool = await db.get_pool()
    if not pool:
        return False
    async with pool.acquire() as conn:
        result = await conn.execute(
            """
            UPDATE tasks
            SET status = 'cancelled', updated_at = NOW(), completed_at = NOW()
            WHERE id = $1
              AND status IN ('pending', 'queued', 'assigned', 'running', 'in_progress')
            """,
            task_id,
        )
        await conn.execute(
            """
            UPDATE task_runs
            SET status = 'cancelled', completed_at = NOW(),
                lease_expires_at = NOW()
            WHERE task_id = $1 AND status IN ('queued', 'running')
            """,
            task_id,
        )
    return result.endswith('1')
