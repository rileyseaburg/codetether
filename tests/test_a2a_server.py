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
from a2a_server.agent_card import create_agent_card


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


class TestAgentCard:
    """Test agent card functionality."""

    def test_create_agent_card(self):
        """Test creating an agent card with builder."""
        card = (create_agent_card(
            name="Test Agent",
            description="A test agent for testing",
            url="http://localhost:8000",
            organization="Test Organization",
            organization_url="https://test-org.com"
        )
        .with_streaming()
        .with_push_notifications()
        .with_skill(
            skill_id="test-skill",
            name="Test Skill",
            description="A test skill",
            input_modes=["text"],
            output_modes=["text"]
        )
        .build())

        assert card.card.name == "Test Agent"
        assert card.card.capabilities.streaming is True
        assert card.card.capabilities.push_notifications is True
        assert len(card.card.skills) == 1
        assert card.card.skills[0].id == "test-skill"

    def test_agent_card_serialization(self):
        """Test agent card JSON serialization."""
        card = create_agent_card(
            name="Test Agent",
            description="A test agent",
            url="http://localhost:8000",
            organization="Test Org",
            organization_url="https://test.com"
        ).build()

        # Test JSON serialization
        json_str = card.to_json()
        assert "Test Agent" in json_str

        # Test round-trip
        from a2a_server.agent_card import AgentCard
        restored_card = AgentCard.from_json(json_str)
        assert restored_card.card.name == "Test Agent"


if __name__ == "__main__":
    # Run tests with pytest
    pytest.main([__file__, "-v"])
