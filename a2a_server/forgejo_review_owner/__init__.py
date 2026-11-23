"""Single durable review owner for each Forgejo PR head."""

import hashlib
import os
import uuid


STATUS_CONTEXT = 'CodeTether / Harvester Review'


def enabled(repo):
    return repo in {
        r.strip()
        for r in os.getenv('FORGEJO_SINGLE_REVIEW_REPOS', '').split(',')
        if r.strip()
    }


def identities(repo, number, sha):
    key = f'forgejo-review-owner:{repo}:{number}:{sha}'
    return str(
        uuid.uuid5(uuid.NAMESPACE_URL, key)
    ), 'forgejo-review-' + hashlib.sha256(key.encode()).hexdigest()[:40]


async def ensure_review(repo, number, *, expected_sha=None):
    """Attach a legacy caller to the current Rust-owned review; never create one."""
    from urllib.parse import quote

    from a2a_server import database
    from a2a_server.forgejo_automation_policy import pr_is_paused
    from a2a_server.forgejo_webhooks import forgejo_json

    if not enabled(repo):
        raise RuntimeError('single_review_not_enabled')
    if pr_is_paused(repo, number):
        raise RuntimeError('review_paused')
    owner, name = repo.split('/', 1)
    base = os.environ['FORGEJO_API_URL'].rstrip('/')
    path = f'/repos/{quote(owner, safe="")}/{quote(name, safe="")}/pulls/{number}'
    pr = await forgejo_json('GET', base, path)
    if pr.get('state') != 'open':
        raise RuntimeError('review_pr_closed')
    if (pr.get('draft') or pr.get('work_in_progress')
            or str(pr.get('title', '')).lower().startswith(('wip:', '[wip]', 'draft:'))):
        raise RuntimeError('review_pr_not_ready')
    sha = pr['head']['sha']
    if expected_sha and sha != expected_sha:
        raise RuntimeError('review_head_advanced')
    task_id, workflow_id = identities(repo, number, sha)
    task = await database.db_get_task(task_id)
    if not task:
        raise RuntimeError('rust_review_owner_pending')
    meta = task.get('metadata') or {}
    expected = {
        'source': 'forgejo-review-owner', 'review_owner': True, 'repo': repo,
        'pr_number': number, 'pr_head_sha': sha, 'review_workflow_id': workflow_id,
    }
    if (not task.get('tenant_id') or not task.get('workspace_id')
            or any(meta.get(key) != value for key, value in expected.items())):
        raise RuntimeError('rust_review_owner_binding_mismatch')
    return task_id
