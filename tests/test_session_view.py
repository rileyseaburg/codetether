# ruff: noqa: I001

import os
import time


os.environ.setdefault(
    'DATABASE_URL', 'postgresql://test:test@localhost:5432/test'
)

import pytest


from a2a_server import session_view



@pytest.fixture
def configured(monkeypatch):
    monkeypatch.setenv('CODETETHER_SESSION_VIEW_SECRET', 'test-session-secret')
    monkeypatch.setenv('CODETETHER_PUBLIC_URL', 'https://api.codetether.run')






def test_task_session_url_is_task_scoped(monkeypatch, configured):
    expires = int(time.time()) + 300
    first = session_view.build_task_session_url('task-1', expires=expires)
    second = session_view.build_task_session_url('task-2', expires=expires)
    assert first and second and first != second
    assert '/sessions/tasks/task-1?' in first
    assert '/sessions/tasks/task-2?' in second
    assert first.split('signature=', 1)[1] != second.split('signature=', 1)[1]


def test_missing_configuration_does_not_publish_link(monkeypatch):
    monkeypatch.delenv('CODETETHER_SESSION_VIEW_SECRET', raising=False)
    monkeypatch.delenv('FORGEJO_WEBHOOK_SECRET', raising=False)
    monkeypatch.setenv('CODETETHER_PUBLIC_URL', 'https://api.codetether.run')
    assert session_view.build_task_session_url('task-1') is None
