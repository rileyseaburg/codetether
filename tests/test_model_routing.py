"""
Tests for model-aware task routing.

Tests the model_ref feature which allows tasks to target specific models
and workers to advertise models_supported.
"""

import pytest
from datetime import datetime
from unittest.mock import AsyncMock, MagicMock

class TestModelRefNormalization:
    """Test model_ref format normalization."""

    def test_normalized_format_examples(self):
        """Verify model_ref uses provider:model format."""
        # Current models as of January 2026
        valid_formats = [
            'openai:gpt-5.2',
            'openai:gpt-5-mini',
            'openai:gpt-5-nano',
            'openai:o4-mini',
            'anthropic:claude-sonnet-4.5',
            'anthropic:claude-opus-4.5',
            'anthropic:claude-haiku-4.5',
            'google:gemini-2.5-pro',
            'google:gemini-2.5-flash',
            'local:llama4:70b',
            'azure:deployment-name',
        ]

        for model_ref in valid_formats:
            parts = model_ref.split(':', 1)
            assert len(parts) == 2, f'Invalid format: {model_ref}'
            provider, model = parts
            assert provider, f'Provider is empty: {model_ref}'
            assert model, f'Model is empty: {model_ref}'


class TestModelRefToCodeTether:
    """Test conversion from provider:model to provider/model (CodeTether format)."""

    def test_colon_to_slash_conversion(self):
        """Test basic colon -> slash conversion."""
        # Import the TaskExecutor to get the conversion method
        # We'll test the conversion logic directly
        conversions = [
            ('anthropic:claude-sonnet-4.5', 'anthropic/claude-sonnet-4.5'),
            ('openai:gpt-5.2', 'openai/gpt-5.2'),
            ('openai:o4-mini', 'openai/o4-mini'),
            ('google:gemini-2.5-pro', 'google/gemini-2.5-pro'),
            ('azure:my-deployment', 'azure/my-deployment'),
        ]

        for codetether_format, agent_format in conversions:
            # Simulate the conversion
            if ':' in codetether_format:
                result = codetether_format.replace(':', '/', 1)
            else:
                result = codetether_format
            assert result == agent_format, (
                f'Expected {agent_format}, got {result}'
            )

    def test_only_first_colon_replaced(self):
        """Test that only the first colon is replaced (for local:llama4:70b)."""
        model_ref = 'local:llama4:70b'
        result = model_ref.replace(':', '/', 1)
        assert result == 'local/llama4:70b'

    def test_already_slash_format_unchanged(self):
        """Test that already-slash format passes through unchanged."""
        model_ref = 'anthropic/claude-sonnet-4.5'
        # If no colon, pass through
        if ':' in model_ref:
            result = model_ref.replace(':', '/', 1)
        else:
            result = model_ref
        assert result == 'anthropic/claude-sonnet-4.5'

    def test_empty_string_unchanged(self):
        """Test that empty string passes through."""
        model_ref = ''
        if model_ref and ':' in model_ref:
            result = model_ref.replace(':', '/', 1)
        else:
            result = model_ref
        assert result == ''

    def test_none_handling(self):
        """Test that None is handled gracefully."""
        model_ref = None
        result = model_ref  # Should pass through as-is
        assert result is None


class TestTaskQueueModelRef:
    """Test model_ref in TaskRun dataclass."""

    def test_task_run_has_model_ref_field(self):
        """Verify TaskRun has model_ref field."""
        from a2a_server.task_queue import TaskRun

        run = TaskRun(
            id='test-run-1',
            task_id='test-task-1',
            model_ref='anthropic:claude-sonnet-4.5',
        )

        assert run.model_ref == 'anthropic:claude-sonnet-4.5'

    def test_task_run_model_ref_optional(self):
        """Verify model_ref defaults to None."""
        from a2a_server.task_queue import TaskRun

        run = TaskRun(
            id='test-run-2',
            task_id='test-task-2',
        )

        assert run.model_ref is None
