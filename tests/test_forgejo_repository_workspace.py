"""Repository identity must not allocate a checkout for every issue branch."""

import pytest

from a2a_server.github_app.workspace import workspace_id


@pytest.mark.parametrize(
    'branch', ['main', 'codetether/issue-1', 'codetether/issue-2', 'fix/review']
)
def test_repository_workspace_is_independent_of_issue_branch(branch):
    remote = 'https://forge.example/owner/repo.git'
    assert workspace_id(remote, branch) == workspace_id(remote, 'main')


@pytest.mark.parametrize(
    'remote',
    [
        'https://forge.example/owner/other.git',
        'https://forge.example/other/repo.git',
        'https://other.example/owner/repo.git',
    ],
)
def test_repository_workspace_does_not_share_across_remotes(remote):
    assert workspace_id(remote, 'main') != workspace_id(
        'https://forge.example/owner/repo.git', 'main'
    )

