"""Legacy signed PR event adapters; periodic reconciliation runs in Rust."""

from a2a_server import database as db
from a2a_server.forgejo_review_owner import enabled, ensure_review
from a2a_server.temporal.config import get_temporal_client


SELF_ACTORS = {'codetether-bot', 'codetether', 'spotless-agent'}
REVIEW_ACTIONS = {
    'opened',
    'synchronize',
    'synchronized',
    'reopened',
    'ready_for_review',
}


async def _signal_retry(workflow_id, attempt) -> None:
    client = await get_temporal_client()
    await client.get_workflow_handle(workflow_id).signal('retry', attempt)


async def handle_event(payload):
    """Route one signed pull-request event to its single review owner."""
    repo = (payload.get('repository') or {}).get('full_name', '')
    if not enabled(repo):
        return None
    pr = payload.get('pull_request') or {}
    number = int(pr.get('number') or payload.get('number') or 0)
    action = payload.get('action')
    if action == 'review_requested':
        actor = (payload.get('sender') or {}).get('login', '')
        if actor.lower() in SELF_ACTORS:
            return {'accepted': False, 'reason': 'self-review-request'}
        task_id = await ensure_review(repo, number)
        task = await db.db_get_task(task_id)
        meta = task['metadata']
        if (
            task['status'] in {'failed', 'cancelled', 'completed'}
            and meta.get('review_verdict') != 'APPROVED'
        ):
            await _signal_retry(
                meta['review_workflow_id'],
                int(meta.get('review_attempt', 1)) + 1,
            )
        return {'accepted': True, 'review_task_id': task_id}
    if not number:
        return {'accepted': False, 'reason': 'invalid-pr'}
    if action in REVIEW_ACTIONS:
        task_id = await ensure_review(repo, number)
        return {'accepted': True, 'review_task_id': task_id}
    if action == 'closed':
        await cancel_old_reviews(repo, number, None)
    return {'accepted': False, 'reason': 'no-review-action'}


async def cancel_old_reviews(repo, number, current_sha):
    """Cancel live review owners bound to any other head of this PR."""
    pool = await db.get_pool()
    async with pool.acquire() as conn:
        rows = await conn.fetch(
            """SELECT metadata->>'review_workflow_id' AS workflow
            FROM tasks WHERE metadata->>'source'='forgejo-review-owner'
            AND metadata->>'repo'=$1 AND metadata->>'pr_number'=$2
            AND ($3::text IS NULL OR metadata->>'pr_head_sha'!=$3)
            AND status NOT IN ('completed','failed','cancelled')""",
            repo,
            str(number),
            current_sha,
        )
    client = await get_temporal_client()
    for row in rows:
        await client.get_workflow_handle(row['workflow']).signal('cancel')
