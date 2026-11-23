"""Remaining legacy agent bridge endpoints.

Monitoring persistence, reads, exports and event delivery live in the Rust API.
Legacy archive extraction is documented in rust-api/README.md.
"""

import asyncio
import json
import logging
import os
from functools import lru_cache
from typing import Any, Dict, Optional

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import (
    JSONResponse,
    StreamingResponse,
)


# Import PostgreSQL persistence layer
from . import database as db
from .forgejo_review_remediation import (
    ForgejoReviewRemediationRequest,
    start_review_remediation,
)

logger = logging.getLogger(__name__)


# ============================================================================
# Agent Integration - Trigger CodeTether agents on registered workspaces
# ============================================================================

# Import agent bridge (lazy load to avoid circular imports)
_agent_bridge = None


# Legacy workspace metadata cache. Session reads and transcript publication
# are owned by the Rust API and use tenant-scoped PostgreSQL data.
try:
    import redis.asyncio as aioredis  # type: ignore

    _REDIS_AVAILABLE = True
except Exception:  # pragma: no cover
    aioredis = None
    _REDIS_AVAILABLE = False

_redis_lock = asyncio.Lock()
_redis_client = None
_redis_checked = False


async def _get_redis_client():
    """Return a shared async Redis client if configured and reachable."""
    global _redis_client, _redis_checked

    if not _REDIS_AVAILABLE:
        return None

    redis_url = os.environ.get('A2A_REDIS_URL')
    if not redis_url:
        return None

    if _redis_client is not None:
        return _redis_client

    async with _redis_lock:
        if _redis_client is not None:
            return _redis_client
        if _redis_checked:
            return None
        _redis_checked = True

        try:
            client = aioredis.from_url(
                redis_url,
                encoding='utf-8',
                decode_responses=True,
            )
            await client.ping()
            _redis_client = client
            logger.info('✓ Agent worker sync store using Redis')
            return _redis_client
        except Exception as e:
            logger.warning(
                f'Agent worker sync store: Redis unavailable ({e}); falling back to in-memory'
            )
            _redis_client = None
            return None


def _redis_key_workspaces_index() -> str:
    return 'a2a:agent:workspaces:index'


def _redis_key_workspace_meta(workspace_id: str) -> str:
    return f'a2a:agent:workspaces:{workspace_id}:meta'


async def _redis_upsert_workspace_meta(workspace: Dict[str, Any]) -> None:
    """Best-effort: mirror workspace registry to Redis for multi-replica setups."""
    client = await _get_redis_client()
    if not client:
        return

    workspace_id = workspace.get('id')
    if not workspace_id:
        return

    try:
        await client.sadd(_redis_key_workspaces_index(), workspace_id)
        await client.set(
            _redis_key_workspace_meta(workspace_id), json.dumps(workspace)
        )
    except Exception as e:
        logger.debug(f'Failed to persist workspace meta to Redis: {e}')


async def _redis_get_workspace_meta(
    workspace_id: str,
) -> Optional[Dict[str, Any]]:
    client = await _get_redis_client()
    if not client:
        return None

    try:
        raw = await client.get(_redis_key_workspace_meta(workspace_id))
        if not raw:
            return None
        return json.loads(raw)
    except Exception as e:
        logger.debug(f'Failed to get workspace meta from Redis: {e}')
        return None


def get_agent_bridge():
    """Get or create the Agent bridge instance."""
    global _agent_bridge
    if _agent_bridge is None:
        try:
            from .agent_bridge import AgentBridge

            _agent_bridge = AgentBridge()
            logger.info('Agent bridge initialized')

            # Deduplicate workspaces on startup to clean up any stale entries
            # This runs async in background to not block initialization
            async def _deduplicate_on_startup():
                try:
                    results = await db.db_deduplicate_all_workspaces()
                    if results:
                        total = sum(results.values())
                        logger.info(
                            f'Startup deduplication: removed {total} duplicate workspace entries'
                        )
                except Exception as e:
                    logger.warning(
                        f'Failed to deduplicate workspaces on startup: {e}'
                    )

            import asyncio

            try:
                loop = asyncio.get_event_loop()
                if loop.is_running():
                    asyncio.create_task(_deduplicate_on_startup())
                else:
                    loop.run_until_complete(_deduplicate_on_startup())
            except RuntimeError:
                # No event loop, skip initialization
                logger.debug(
                    'No event loop available for startup initialization'
                )

            # Set up SSE worker notification hook for task updates
            try:
                from .worker_sse import notify_workers_of_new_task

                async def _on_task_update(task):
                    """Notify SSE-connected workers when a task is created/updated."""
                    # Only notify for pending tasks (new tasks that need workers)
                    if (
                        hasattr(task, 'status')
                        and task.status.value == 'pending'
                    ):
                        # Skip SSE notification for Knative tasks - they're routed via CloudEvents
                        is_knative_task = (
                            task.metadata.get('knative', False)
                            if hasattr(task, 'metadata') and task.metadata
                            else False
                        )
                        if is_knative_task:
                            logger.info(
                                f'Task {task.id} is Knative task, skipping SSE notification'
                            )
                            return

                        task_data = {
                            'id': task.id,
                            'title': task.title,
                            'description': task.prompt,
                            'workspace_id': getattr(task, 'codebase_id', None),
                            'agent_type': task.agent_type,
                            'model': task.model,
                            'priority': task.priority,
                            'status': task.status.value,
                            'created_at': task.created_at.isoformat()
                            if task.created_at
                            else None,
                        }
                        try:
                            notified = await notify_workers_of_new_task(
                                task_data
                            )
                            if notified:
                                logger.debug(
                                    f'Task {task.id} notified {len(notified)} SSE workers'
                                )
                        except Exception as e:
                            logger.warning(
                                f'Failed to notify SSE workers of task {task.id}: {e}'
                            )

                _agent_bridge.on_task_update(_on_task_update)
                logger.info(
                    'SSE worker notification hook installed on agent bridge'
                )
            except ImportError:
                logger.debug(
                    'worker_sse not available, SSE notifications disabled'
                )
            except Exception as e:
                logger.warning(f'Failed to set up SSE worker hook: {e}')

        except Exception as e:
            logger.warning(f'Failed to initialize agent bridge: {e}')
            _agent_bridge = None
    return _agent_bridge


async def _rehydrate_workspace_into_bridge(workspace_id: str):
    """Best-effort: load a workspace from Redis/PostgreSQL into this instance's bridge.

    Some endpoints historically required the workspace to exist in the in-memory
    Agent bridge registry. In multi-replica setups or after restarts, the
    bridge can be empty while PostgreSQL still has durable workspace/session data.

    Returns the registered workspace (if successful) or None.
    """
    bridge = get_agent_bridge()
    if bridge is None:
        return None

    existing = bridge.get_workspace(workspace_id)
    if existing is not None:
        return existing

    meta: Optional[Dict[str, Any]] = None
    try:
        meta = await _redis_get_workspace_meta(workspace_id)
    except Exception:
        meta = None

    if not meta:
        try:
            meta = await db.db_get_workspace(workspace_id)
        except Exception:
            meta = None

    if not meta:
        return None

    name = meta.get('name') or workspace_id
    path = meta.get('path')
    if not isinstance(path, str) or not path:
        return None

    agent_config = meta.get('agent_config')
    if not isinstance(agent_config, dict):
        agent_config = {}

    desired_id = meta.get('id') or workspace_id
    try:
        workspace = await bridge.register_workspace(
            name=name,
            path=path,
            description=meta.get('description') or '',
            agent_config=agent_config,
            worker_id=meta.get('worker_id'),
            workspace_id=desired_id,
        )
        return workspace
    except Exception as e:
        logger.debug(
            f'Failed to rehydrate workspace {workspace_id} into bridge: {e}'
        )
        return None


# Agent API Router (primary - used by codetether-agent workers via SSE)
agent_router = APIRouter(prefix='/v1/agent', tags=['agent'])
from .workspace_session_access import router as session_access_router
agent_router.include_router(session_access_router)

# Backward-compatible alias (deprecated — will be removed in a future release)
agent_router_alias = agent_router


@agent_router.on_event('startup')
async def agent_startup():
    """Load workspaces from PostgreSQL on startup."""
    try:
        bridge = None
        try:
            bridge = get_agent_bridge()
        except Exception:
            pass

        if bridge:
            await bridge._load_codebases_from_db()
    except Exception as e:
        logger.warning(f'Failed to load workspaces on startup: {e}')


@lru_cache(maxsize=1)
def _get_auth_tokens_set() -> set:
    """Return the set of configured auth tokens (values only)."""
    raw = os.environ.get('A2A_AUTH_TOKENS')
    if not raw:
        return set()
    tokens: set = set()
    for pair in raw.split(','):
        pair = pair.strip()
        if not pair:
            continue
        if ':' in pair:
            _, token = pair.split(':', 1)
            token = token.strip()
            if token:
                tokens.add(token)
    return tokens


def _require_ingest_auth(request: Request) -> None:
    """Optionally require Bearer auth when A2A_AUTH_TOKENS is configured."""
    tokens = _get_auth_tokens_set()
    if not tokens:
        return
    auth = (
        request.headers.get('authorization')
        or request.headers.get('Authorization')
        or ''
    )
    if not auth.startswith('Bearer '):
        raise HTTPException(status_code=401, detail='Missing Bearer token')
    token = auth.removeprefix('Bearer ').strip()
    if not token or token not in tokens:
        raise HTTPException(status_code=403, detail='Invalid token')


# ========================================
# Agent Task Management Endpoints
# ========================================


async def get_current_policy_user(request: Request) -> dict:
    """Return the OIDC/self-service/API-key user resolved by policy middleware."""
    user = getattr(request.state, 'policy_user', None)
    if user:
        return user

    from .policy import _resolve_user as resolve_policy_user

    user = await resolve_policy_user(request)
    if not user:
        raise HTTPException(status_code=401, detail='Authentication required')
    return user


@agent_router_alias.post('/forgejo/review-remediations')
async def create_forgejo_review_remediation(
    raw_request: Request,
    request: ForgejoReviewRemediationRequest,
) -> dict[str, object]:
    """Start one idempotent Temporal remediation for an immutable PR head."""
    _require_ingest_auth(raw_request)
    try:
        return await start_review_remediation(request)
    except ValueError as exc:
        raise HTTPException(status_code=422, detail=str(exc)) from None
    except Exception as exc:
        logger.warning(
            'Forgejo review remediation start failed: %s',
            type(exc).__name__,
        )
        raise HTTPException(
            status_code=503,
            detail='Forgejo review remediation is temporarily unavailable',
        ) from None


# ========================================
# Session Management Endpoints
# ========================================


# Helper function to integrate monitoring with existing A2A server


# ========================================
# Worker Registration & Management
# ========================================


# Worker profiles and agent definition CRUD are served by the native Rust API.


# ========================================
# Task Reaper / Stuck Task Recovery
# ========================================


# ========================================
# Authentication & User Session Management
# ========================================

# Authentication status and OIDC login are served by the native Rust API.


# Provider credentials and workspace transfers are served by the native Rust API.

# Voice sessions are served by the native Rust API.


# Export the monitoring service, routers and helpers
__all__ = [
    'agent_router',
    'agent_router_alias',  # backward-compat alias for agent_router
    'get_agent_bridge',
]
