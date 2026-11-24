from a2a_server.github_app.settings import TASK_PRIORITY


def test_legacy_forgejo_task_priority_default():
    assert TASK_PRIORITY == 100
