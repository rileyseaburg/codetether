"""Persisted task-run routing fields used by remaining Python producers."""
from datetime import datetime, timezone, timedelta
from a2a_server.task_queue import TaskRun


class TestTaskRunRouting:
    """Test TaskRun dataclass with routing fields."""

    def test_task_run_with_routing_fields(self):
        """TaskRun should properly store routing fields."""
        deadline = datetime.now(timezone.utc) + timedelta(minutes=5)

        run = TaskRun(
            id='run-123',
            task_id='task-456',
            target_agent_name='agent-alpha',
            required_capabilities=['coding', 'testing'],
            deadline_at=deadline,
        )

        assert run.target_agent_name == 'agent-alpha'
        assert run.required_capabilities == ['coding', 'testing']
        assert run.deadline_at == deadline
        assert run.routing_failed_at is None
        assert run.routing_failure_reason is None

    def test_task_run_without_routing_fields(self):
        """TaskRun should work without routing fields (backwards compatible)."""
        run = TaskRun(
            id='run-123',
            task_id='task-456',
        )

        assert run.target_agent_name is None
        assert run.required_capabilities is None
        assert run.deadline_at is None
