"""Remaining legacy durable-claim routes."""

import logging
from typing import Any, Dict, List, Optional

from fastapi import APIRouter, Header, HTTPException, Query, Request
from pydantic import BaseModel

from .worker_auth import verify_auth

logger = logging.getLogger(__name__)

worker_progress_router = APIRouter()


class ExtendedClaimRequest(BaseModel):
    """Request model for extended task claim."""

    worker_id: str
    agent_name: Optional[str] = None
    capabilities: Optional[List[str]] = None
    models_supported: Optional[List[str]] = None


class ExtendedClaimResponse(BaseModel):
    """Response model for extended task claim."""

    run_id: Optional[str] = None
    task_id: Optional[str] = None
    priority: Optional[int] = None
    target_agent_name: Optional[str] = None
    model_ref: Optional[str] = None
    dispatch_mode: Optional[str] = None
    task_timeout_seconds: Optional[int] = None
    checkpoint: Optional[Dict[str, Any]] = None
    checkpoint_seq: Optional[int] = None
    resume_attempt: Optional[int] = None
    github_issue_url: Optional[str] = None


@worker_progress_router.post('/tasks/claim/extended')
async def claim_extended_task_endpoint(
    request: Request,
    worker_id: Optional[str] = Query(None),
    x_worker_id: Optional[str] = Header(None, alias='X-Worker-ID'),
    x_agent_name: Optional[str] = Header(None, alias='X-Agent-Name'),
):
    """Claim the next available task including long-running task runs."""
    verify_auth(request)

    resolved_worker_id = worker_id or x_worker_id
    if not resolved_worker_id:
        raise HTTPException(
            status_code=400,
            detail='worker_id is required (query param or X-Worker-ID header)',
        )

    from .persistent_worker_pool import claim_extended_task as _do_claim

    result = await _do_claim(
        worker_id=resolved_worker_id,
        agent_name=x_agent_name,
    )

    if not result:
        return {'success': False, 'message': 'No tasks available'}

    try:
        from .worker_sse import get_worker_registry

        registry = get_worker_registry()
        await registry.claim_task(result['task_id'], resolved_worker_id)
    except Exception:
        pass

    return {
        'success': True,
        'run_id': result['run_id'],
        'task_id': result['task_id'],
        'priority': result.get('priority'),
        'dispatch_mode': result.get('dispatch_mode', 'polling'),
        'task_timeout_seconds': result.get('task_timeout_seconds', 600),
        'checkpoint': result.get('checkpoint'),
        'checkpoint_seq': result.get('checkpoint_seq', 0),
        'resume_attempt': result.get('resume_attempt', 0),
        'github_issue_url': result.get('github_issue_url'),
        'model_ref': result.get('model_ref'),
    }


@worker_progress_router.post('/tasks/claim-extended')
async def claim_extended_task_legacy_endpoint(
    request: Request,
    claim: ExtendedClaimRequest,
):
    """Claim the next available task for a persistent worker."""
    verify_auth(request)

    from .persistent_worker_pool import claim_extended_task

    result = await claim_extended_task(
        worker_id=claim.worker_id,
        agent_name=claim.agent_name,
        capabilities=claim.capabilities,
        models_supported=claim.models_supported,
    )
    if not result:
        return ExtendedClaimResponse()
    return ExtendedClaimResponse(**result)
