"""Duplicate webhook deliveries must not produce duplicate bot replies.

Forgejo delivered the same `comment.id` through both a repository hook and the
instance-wide system hook, ~80ms apart, so the bot posted "Picked this up"
twice on issue #4857.
"""

from __future__ import annotations

import pytest

from a2a_server import forgejo_delivery_claim as claim


def _ctx(comment_id: int = 0, number: int = 4857, repo: str = 'riley/spotlessbinco'):
    return {'repo': repo, 'number': number, 'comment_id': comment_id}


def test_comment_deliveries_share_one_key() -> None:
    first = claim.delivery_key('issue_comment', _ctx(comment_id=8737))
    second = claim.delivery_key('pull_request_comment', _ctx(comment_id=8737))

    assert first == second, (
        'the same comment delivered via two hooks must collapse to one key'
    )


def test_distinct_comments_get_distinct_keys() -> None:
    a = claim.delivery_key('issue_comment', _ctx(comment_id=8737))
    b = claim.delivery_key('issue_comment', _ctx(comment_id=8738))

    assert a != b, 'a genuinely new mention must not be suppressed'


def test_opened_issue_uses_a_body_key() -> None:
    key = claim.delivery_key('issues', _ctx(comment_id=0))

    assert key is not None
    assert key.endswith(':body'), key


def test_opened_issue_and_later_comment_are_separate() -> None:
    body = claim.delivery_key('issues', _ctx(comment_id=0))
    comment = claim.delivery_key('issue_comment', _ctx(comment_id=8737))

    assert body != comment


def test_different_repos_do_not_collide() -> None:
    a = claim.delivery_key('issue_comment', _ctx(comment_id=1, repo='riley/a'))
    b = claim.delivery_key('issue_comment', _ctx(comment_id=1, repo='riley/b'))

    assert a != b


@pytest.mark.parametrize(
    'ctx',
    [
        {'repo': '', 'number': 1, 'comment_id': 5},
        {'repo': 'riley/x', 'number': 0, 'comment_id': 5},
        {'repo': 'riley/x', 'comment_id': 5},
    ],
)
def test_unusable_context_yields_no_key(ctx: dict) -> None:
    assert claim.delivery_key('issue_comment', ctx) is None


def test_corrupt_comment_id_falls_back_to_body_key() -> None:
    key = claim.delivery_key(
        'issue_comment', {'repo': 'riley/x', 'number': 3, 'comment_id': 'nope'}
    )

    assert key is not None
    assert key.endswith(':body')
