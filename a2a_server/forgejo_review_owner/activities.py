"""Read-only task snapshot used by the remaining legacy Temporal workflow."""

from temporalio import activity
from temporalio.exceptions import ApplicationError

from a2a_server import database as db
from a2a_server.temporal.activities import safe_activity


@activity.defn(name='forgejo_review_snapshot')
@safe_activity('review_snapshot_failed')
async def snapshot(task_id):
    task = await db.db_get_task(task_id)
    if not task:
        raise ApplicationError('review_record_missing', non_retryable=True)
    return {
        'status': task['status'],
        'review_owner': bool((task.get('metadata') or {}).get('review_owner')),
        'verdict': (task.get('metadata') or {}).get('review_verdict', ''),
    }
