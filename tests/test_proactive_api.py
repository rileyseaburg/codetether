"""
Tests for the remaining Python perpetual-loop API models.

Tests cover the Pydantic response models and helper functions that transform
database rows to API responses. These don't require a live DB.
"""

import json
import pytest
from datetime import datetime, timezone

from a2a_server.proactive_api import (
    _loop_row_to_response,
    _iteration_row_to_response,
    LoopCreate,
)


def _make_loop_row(**overrides):
    base = {
        'id': 'loop-1',
        'tenant_id': 'tenant-1',
        'user_id': 'user-1',
        'persona_slug': 'monitor',
        'codebase_id': None,
        'status': 'running',
        'state': json.dumps({'focus': 'latency'}),
        'iteration_count': 42,
        'iterations_today': 5,
        'iteration_interval_seconds': 300,
        'max_iterations_per_day': 100,
        'daily_cost_ceiling_cents': 500,
        'cost_today_cents': 120,
        'cost_total_cents': 4500,
        'last_iteration_at': datetime(2025, 1, 1, 12, 0, tzinfo=timezone.utc),
        'last_heartbeat': datetime(2025, 1, 1, 12, 5, tzinfo=timezone.utc),
        'created_at': datetime(2025, 1, 1, tzinfo=timezone.utc),
        'updated_at': datetime(2025, 1, 1, tzinfo=timezone.utc),
    }
    base.update(overrides)

    class FakeRow(dict):
        def get(self, key, default=None):
            return super().get(key, default)

    return FakeRow(base)


def _make_iteration_row(**overrides):
    base = {
        'id': 'iter-1',
        'loop_id': 'loop-1',
        'iteration_number': 1,
        'task_id': 'task-1',
        'input_state': json.dumps({'focus': 'latency'}),
        'output_state': json.dumps({'focus': 'latency', 'result': 'OK'}),
        'cost_cents': 10,
        'duration_seconds': 45,
        'started_at': datetime(2025, 1, 1, 12, 0, tzinfo=timezone.utc),
        'completed_at': datetime(2025, 1, 1, 12, 0, 45, tzinfo=timezone.utc),
    }
    base.update(overrides)

    class FakeRow(dict):
        def get(self, key, default=None):
            return super().get(key, default)

    return FakeRow(base)


# ============================================================================
# Row-to-response helpers
# ============================================================================


class TestLoopRowToResponse:
    def test_basic_conversion(self):
        row = _make_loop_row()
        resp = _loop_row_to_response(row)
        assert resp.id == 'loop-1'
        assert resp.persona_slug == 'monitor'
        assert resp.status == 'running'
        assert resp.state == {'focus': 'latency'}
        assert resp.iteration_count == 42
        assert resp.iterations_today == 5
        assert resp.cost_today_cents == 120
        assert resp.cost_total_cents == 4500

    def test_dict_state(self):
        row = _make_loop_row(state={'already': 'dict'})
        resp = _loop_row_to_response(row)
        assert resp.state == {'already': 'dict'}

    def test_empty_state(self):
        row = _make_loop_row(state='')
        resp = _loop_row_to_response(row)
        assert resp.state == {}


class TestIterationRowToResponse:
    def test_basic_conversion(self):
        row = _make_iteration_row()
        resp = _iteration_row_to_response(row)
        assert resp.id == 'iter-1'
        assert resp.loop_id == 'loop-1'
        assert resp.iteration_number == 1
        assert resp.task_id == 'task-1'
        assert resp.cost_cents == 10
        assert resp.duration_seconds == 45
        assert resp.input_state == {'focus': 'latency'}
        assert resp.output_state == {'focus': 'latency', 'result': 'OK'}

    def test_empty_states(self):
        row = _make_iteration_row(input_state='', output_state='')
        resp = _iteration_row_to_response(row)
        assert resp.input_state == {}
        assert resp.output_state == {}


# ============================================================================
# Pydantic model validation
# ============================================================================


class TestLoopCreateValidation:
    def test_valid_loop(self):
        l = LoopCreate(persona_slug='monitor')
        assert l.persona_slug == 'monitor'
        assert l.iteration_interval_seconds == 300  # default
        assert l.max_iterations_per_day == 100  # default
        assert l.daily_cost_ceiling_cents == 500  # default

    def test_empty_persona_fails(self):
        with pytest.raises(Exception):
            LoopCreate(persona_slug='')

    def test_interval_too_short(self):
        with pytest.raises(Exception):
            LoopCreate(persona_slug='monitor', iteration_interval_seconds=10)
