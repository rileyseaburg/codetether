"""Legacy release mirroring pending Rust-only completion cutover."""

from __future__ import annotations

import logging


logger = logging.getLogger(__name__)


async def mirror_release_to_task_run(
    task_id: str,
    worker_id: str,
    status: str,
    result: str | None,
    error: str | None,
) -> None:
    """Mirror legacy worker release status into the durable task_runs row."""
    try:
        from . import database as db

        pool = await db.get_pool()
        if not pool:
            return

        async with pool.acquire() as conn:
            await conn.execute(
                """
                UPDATE task_runs
                SET status = $3,
                    result_summary = COALESCE($4, result_summary),
                    last_error = COALESCE($5, last_error),
                    completed_at = CASE
                        WHEN $3 IN ('completed', 'failed', 'cancelled') THEN NOW()
                        ELSE completed_at
                    END,
                    lease_owner = COALESCE(lease_owner, $2),
                    last_heartbeat_at = NOW(),
                    updated_at = NOW()
                WHERE task_id = $1
                  AND (lease_owner IS NULL OR lease_owner = $2 OR status IN ('queued', 'running'))
                """,
                task_id,
                worker_id,
                status,
                result,
                error,
            )
    except Exception as exc:
        logger.debug('Could not mirror release to task_runs for %s: %s', task_id, exc)
