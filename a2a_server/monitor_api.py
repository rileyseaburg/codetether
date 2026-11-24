"""Remaining legacy agent bridge endpoints.

Monitoring persistence, reads, exports and event delivery live in the Rust API.
Legacy archive extraction is documented in rust-api/README.md.
"""

import logging

from fastapi import APIRouter


# Import PostgreSQL persistence layer
from . import database as db

logger = logging.getLogger(__name__)


# ============================================================================
# Agent Integration - Trigger CodeTether agents on registered workspaces
# ============================================================================

# Import agent bridge (lazy load to avoid circular imports)
_agent_bridge = None


def get_agent_bridge():
    """Get or create the Agent bridge instance."""
    global _agent_bridge
    if _agent_bridge is None:
        try:
            from .agent_bridge import AgentBridge

            _agent_bridge = AgentBridge()
            logger.info('Agent bridge initialized')

        except Exception as e:
            logger.warning(f'Failed to initialize agent bridge: {e}')
            _agent_bridge = None
    return _agent_bridge


async def _rehydrate_workspace_into_bridge(workspace_id: str):
    """Best-effort: load a workspace from PostgreSQL into this instance's bridge.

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

    try:
        meta = await db.db_get_workspace(workspace_id)
    except Exception:
        return None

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


__all__ = [
    'agent_router',
    'agent_router_alias',  # backward-compat alias for agent_router
    'get_agent_bridge',
]
