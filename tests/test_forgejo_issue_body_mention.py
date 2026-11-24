"""Mentions in a newly opened issue body must be handled.

Issue #4820 was filed with `@codetether handle this issue` in the body and the
bot never responded. Forgejo delivers that as `issues`/`opened`, but the webhook
only built a context for `issue_comment`, so the mention was dropped.
"""

from __future__ import annotations

import pytest

pytest.importorskip('fastapi')

from a2a_server import forgejo_webhooks as fw  # noqa: E402

REPO = {'full_name': 'riley/spotlessbinco', 'html_url': 'https://forgejo.example/riley/spotlessbinco'}


def _opened(body: str, *, author: str = 'riley', number: int = 4820) -> dict:
    return {
        'action': 'opened',
        'issue': {
            'number': number,
            'body': body,
            'html_url': f'https://forgejo.example/riley/spotlessbinco/issues/{number}',
            'user': {'login': author},
        },
        'repository': REPO,
        'sender': {'login': author},
    }


def test_bot_authored_issue_is_self_authored() -> None:
    payload = _opened('@codetether handle this', author='codetether-bot')

    assert fw._is_self_authored(payload, 'issues') is True


def test_human_comment_on_bot_issue_is_not_self_authored() -> None:
    payload = {
        'action': 'created',
        'comment': {'id': 5, 'body': '@codetether handle this', 'user': {'login': 'riley'}},
        'issue': {'number': 10, 'user': {'login': 'codetether-bot'}},
        'repository': REPO,
        'sender': {'login': 'riley'},
    }

    assert fw._is_self_authored(payload, 'issue_comment') is False, (
        'the bot owns some repos; human comments there are real requests'
    )


def test_bot_comment_is_self_authored() -> None:
    payload = {
        'action': 'created',
        'comment': {'id': 6, 'body': 'progress update', 'user': {'login': 'codetether-bot'}},
        'issue': {'number': 10, 'user': {'login': 'riley'}},
        'repository': REPO,
        'sender': {'login': 'codetether-bot'},
    }

    assert fw._is_self_authored(payload, 'issue_comment') is True
