"""Transcript continuity and streaming-fault classification.

Two defects observed on a live run of issue #21:

* A truncated stream (`SSE stream error: error decoding response body`) was
  classified as neither transient nor permanent, so the task failed outright
  instead of being requeued.
* The worker's own session id overwrote the derived `task-<id>` session that 77
  recorded transcript rows were stored under, so the Forgejo panel went from 77
  rows back to empty. Session persistence is now covered by Rust release tests
  and the PostgreSQL integration suite.
"""

from __future__ import annotations

import pytest

from a2a_server import transient_retry


@pytest.mark.parametrize(
    'error',
    [
        'Error: SSE stream error: error decoding response body',
        'SSE stream error: connection closed',
        'error decoding response body',
        'unexpected EOF while reading stream',
        'incomplete message received',
    ],
)
def test_streaming_faults_are_transient(error: str) -> None:
    assert transient_retry.is_transient_failure(error) is True
    assert transient_retry.is_permanent_failure(error) is False
    assert transient_retry.should_requeue('failed', error, {}) is True


@pytest.mark.parametrize(
    'error',
    [
        'OpenRouter API error: Insufficient credits',
        'package has expired',
        'Error: provider rejected prompt as too long after RLM compaction',
    ],
)
def test_permanent_faults_still_win(error: str) -> None:
    assert transient_retry.is_transient_failure(error) is False
    assert transient_retry.should_requeue('failed', error, {}) is False
