"""
Basic tests for A2A Server implementation.
"""

import pytest
import pytest_asyncio
import asyncio
from datetime import datetime

from a2a_server.models import (
    AgentCard, AgentProvider, AgentCapabilities, AgentSkill,
    Task, TaskStatus, Message, Part, JSONRPCRequest
)


class TestModels:
    """Test Pydantic models."""

    def test_agent_card_creation(self):
        """Test creating an agent card."""
        provider = AgentProvider(
            organization="Test Org",
            url="https://test.com"
        )

        card = AgentCard(
            name="Test Agent",
            description="A test agent",
            url="http://localhost:8000",
            provider=provider
        )

        assert card.name == "Test Agent"
        assert card.provider.organization == "Test Org"

    def test_task_model(self):
        """Test task model."""
        task = Task(
            id="test-task",
            status=TaskStatus.PENDING,
            created_at=datetime.utcnow(),
            updated_at=datetime.utcnow()
        )

        assert task.id == "test-task"
        assert task.status == TaskStatus.PENDING

    def test_message_model(self):
        """Test message model."""
        # Legacy format still accepted via validator
        message = Message(parts=[
            Part(type="text", content="Hello world")
        ])

        assert len(message.parts) == 1
        assert message.parts[0].kind == "text"
        assert message.parts[0].text == "Hello world"


if __name__ == "__main__":
    # Run tests with pytest
    pytest.main([__file__, "-v"])
