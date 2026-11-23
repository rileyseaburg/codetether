"""Routing contract for the remaining Python dispatch adapter."""

from a2a_server import task_jobs as jobs


def test_only_opted_in_forgejo_work_is_targeted_to_a_single_job(monkeypatch):
    monkeypatch.setenv('HARVESTER_JOB_REPOS', 'owner/repo')
    meta = {
        'source': 'forgejo-webhook',
        'repo': 'owner/repo',
        'agent_type': 'build',
        'forgejo_work_key': 'attempt:1',
        'target_worker_id': 'old',
        'required_capabilities': ['persistent-workspace'],
    }
    first = jobs.route(meta, 'workspace', 3600)
    second = jobs.route(meta, 'workspace', 3600)
    assert first == second and first['target_agent_name'].startswith('ct-task-')
    assert (
        'target_worker_id' not in first
        and 'task-job' in first['required_capabilities']
    )
    assert not first['job_readonly']
    assert jobs.route({**meta, 'repo': 'another/repo'}, 'workspace', 3600) == {
        **meta,
        'repo': 'another/repo',
    }
