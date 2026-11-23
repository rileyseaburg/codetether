"""Legacy dispatch routing; finite Job lifecycle is owned by the Rust scheduler."""

import hashlib
import os


def enabled(metadata):
    """Return whether the repository opted in to finite Job execution."""
    repos = {
        s.strip()
        for s in os.getenv('HARVESTER_JOB_REPOS', '').split(',')
        if s.strip()
    }
    return (
        metadata.get('source') == 'forgejo-webhook'
        and metadata.get('repo') in repos
    )


def route(metadata, workspace_id, timeout):
    """Choose a unique worker before task creation/SSE publication can occur."""
    if not enabled(metadata):
        return metadata
    if metadata.get('preserve_session_workspace'):
        raise RuntimeError('job_legacy_session_requires_explicit_handoff')
    key = metadata.get('forgejo_work_key')
    if not key:
        raise RuntimeError('job_task_requires_idempotency_key')
    name = 'ct-task-' + hashlib.sha256(str(key).encode()).hexdigest()[:32]
    readonly = (
        metadata.get('workflow_stage') == 'review_chunk'
        and metadata.get('agent_type') == 'plan'
    )
    caps = set(metadata.get('required_capabilities') or []) | {'task-job'}
    clean = {
        k: v
        for k, v in metadata.items()
        if k not in ('target_worker_id', 'target_agent_name')
    }
    return {
        **clean,
        'job_execution': True,
        'job_name': name,
        'job_readonly': readonly,
        'job_workspace_id': workspace_id,
        'job_timeout': min(int(timeout), 7200),
        'target_agent_name': name,
        'required_capabilities': sorted(caps),
    }
