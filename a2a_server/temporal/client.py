"""Temporal client helpers for Forgejo workflow start and handles."""

from __future__ import annotations

import logging

from contextlib import suppress

from temporalio.client import WorkflowHandle
from temporalio.common import WorkflowIDConflictPolicy, WorkflowIDReusePolicy
from temporalio.exceptions import WorkflowAlreadyStartedError

from .config import get_temporal_client, temporal_settings
from .models import ForgejoAgentWorkflowInput
from .workflows import ForgejoAgentWorkflow


logger = logging.getLogger(__name__)


def forgejo_workflow_id(forgejo_task_id: int) -> str:
    """Return the stable workflow ID for one Forgejo-owned task."""
    return f'forgejo-agent-task-{forgejo_task_id}'


async def start_forgejo_workflow(
    workflow_input: ForgejoAgentWorkflowInput,
) -> str:
    """Start or attach to the idempotent workflow for a Forgejo task."""
    if workflow_input.operation == 'review-remediation':
        raise ValueError('Author remediation requires the native Rust API')
    client = await get_temporal_client()
    workflow_id = forgejo_workflow_id(workflow_input.forgejo_task_id)
    # A retry after a lost response must not rerun terminal work.
    with suppress(WorkflowAlreadyStartedError):
        await client.start_workflow(
            ForgejoAgentWorkflow.run,
            workflow_input,
            id=workflow_id,
            task_queue=temporal_settings().task_queue,
            id_conflict_policy=WorkflowIDConflictPolicy.USE_EXISTING,
            id_reuse_policy=WorkflowIDReusePolicy.REJECT_DUPLICATE,
        )
    return workflow_id


async def workflow_handle(forgejo_task_id: int) -> WorkflowHandle:
    client = await get_temporal_client()
    return client.get_workflow_handle(forgejo_workflow_id(forgejo_task_id))
