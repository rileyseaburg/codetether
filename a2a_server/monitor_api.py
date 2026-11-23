"""Remaining legacy UI, agent bridge and voice endpoints.

Monitoring persistence, reads, exports and event delivery live in the Rust API.
Legacy archive extraction is documented in rust-api/README.md.
"""

import asyncio
import json
import logging
import os
import uuid
from datetime import datetime, timedelta
from functools import lru_cache
from typing import Any, Dict, List, Optional

from fastapi import APIRouter, Depends, HTTPException, Request
from fastapi.responses import (
    FileResponse,
    HTMLResponse,
    JSONResponse,
    StreamingResponse,
)

from pydantic import BaseModel

# Import PostgreSQL persistence layer
from . import database as db
from .policy import require_permission
from .voice_session_access import owned_voice_room, voice_agent_state, voice_owner
from .forgejo_review_remediation import (
    ForgejoReviewRemediationRequest,
    start_review_remediation,
)

logger = logging.getLogger(__name__)

# Router for monitoring endpoints
monitor_router = APIRouter(prefix='/v1/monitor', tags=['monitoring'])


@monitor_router.get('/')
async def serve_monitor_ui():
    """Serve the monitoring UI."""
    # Try new Tailwind UI first
    ui_path = os.path.join(
        os.path.dirname(__file__), '..', 'ui', 'monitor-tailwind.html'
    )
    if os.path.exists(ui_path):
        return FileResponse(ui_path, media_type='text/html')
    # Fallback to old UI
    ui_path = os.path.join(
        os.path.dirname(__file__), '..', 'ui', 'monitor.html'
    )
    if os.path.exists(ui_path):
        return FileResponse(ui_path, media_type='text/html')
    return HTMLResponse(
        content='<h1>Monitor UI not found. Please ensure ui/monitor-tailwind.html exists.</h1>',
        status_code=404,
    )


@monitor_router.get('/classic')
async def serve_classic_ui():
    """Serve the classic monitoring UI."""
    ui_path = os.path.join(
        os.path.dirname(__file__), '..', 'ui', 'monitor.html'
    )
    if os.path.exists(ui_path):
        return FileResponse(ui_path, media_type='text/html')
    return HTMLResponse(
        content='<h1>Classic UI not found.</h1>',
        status_code=404,
    )


@monitor_router.get('/monitor.js')
async def serve_monitor_js():
    """Serve the monitoring JavaScript."""
    js_path = os.path.join(os.path.dirname(__file__), '..', 'ui', 'monitor.js')
    if os.path.exists(js_path):
        return FileResponse(js_path, media_type='application/javascript')
    return HTMLResponse(content='// monitor.js not found', status_code=404)


# ============================================================================
# Agent Integration - Trigger CodeTether agents on registered workspaces
# ============================================================================

# Import agent bridge (lazy load to avoid circular imports)
_agent_bridge = None

# Worker-synced session data: {workspace_id: [session_dicts]}
# Worker-synced messages: {session_id: [message_dicts]}
_worker_messages: Dict[str, List[Dict[str, Any]]] = {}

# Optional Redis backing store for worker-synced sessions/messages.
#
# Why: These in-memory dicts work for single-process dev, but in production
# (multiple replicas / restarts) the UI can appear to show only "local" sessions.
# When Redis is available, we persist worker sync payloads there so any instance
# can serve them.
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


def _redis_key_worker_messages(session_id: str) -> str:
    return f'a2a:agent:sessions:{session_id}:messages'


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


async def _get_session_messages_impl(
    workspace_id: str, session_id: str, limit: int = 100
):
    """Internal implementation for get_session_messages_by_id."""
    import aiohttp

    try:
        bridge = get_agent_bridge()
        workspace = (
            bridge.get_workspace(workspace_id) if bridge is not None else None
        )
    except Exception as e:
        logger.warning(
            f'Failed to get bridge/workspace for session messages: {e}'
        )
        workspace = None
        bridge = None

    # Check Redis-backed worker-synced messages first.
    try:
        redis_client = await _get_redis_client()
    except Exception as e:
        logger.warning(f'Failed to get Redis client for session messages: {e}')
        redis_client = None

    if redis_client is not None:
        try:
            raw = await redis_client.get(_redis_key_worker_messages(session_id))
            if raw:
                payload = json.loads(raw)
                messages = (
                    payload.get('messages')
                    if isinstance(payload, dict)
                    else None
                )
                if messages:
                    return {
                        'messages': messages[:limit],
                        'session_id': session_id,
                        'source': 'worker_sync',
                        'synced_at': payload.get('updated_at')
                        if isinstance(payload, dict)
                        else None,
                    }
        except Exception as e:
            logger.debug(f'Failed to read worker messages from Redis: {e}')

    # Check if we have worker-synced messages
    if session_id in _worker_messages and _worker_messages[session_id]:
        messages = _worker_messages[session_id][:limit]
        return {
            'messages': messages,
            'session_id': session_id,
            'source': 'worker_sync',
        }

    # If we don't have a workspace locally, try to rehydrate it so we can query
    # the agent API / local state for local workspaces.
    if workspace is None and bridge is not None:
        try:
            workspace = await _rehydrate_workspace_into_bridge(workspace_id)
        except Exception as e:
            logger.warning(
                f'Failed to rehydrate workspace for session messages: {e}'
            )
            workspace = None

    # If there's a running agent instance, query its API
    if workspace and workspace.agent_port:
        try:
            base_url = bridge._get_agent_base_url(workspace.agent_port)
            async with aiohttp.ClientSession() as session:
                async with session.get(
                    f'{base_url}/session/{session_id}/message',
                    params={'directory': workspace.path, 'limit': limit},
                ) as resp:
                    if resp.status == 200:
                        messages = await resp.json()
                        return {'messages': messages, 'session_id': session_id}
        except Exception as e:
            logger.warning(f'Failed to query agent API: {e}')

    # Fallback: Read from local state (only works when the server has filesystem access).
    if workspace:
        try:
            messages = await _read_local_session_messages(
                workspace.path, session_id
            )
            if messages:
                return {
                    'messages': messages[:limit],
                    'session_id': session_id,
                    'source': 'local_state',
                }
        except Exception as e:
            logger.warning(f'Failed to read local session messages: {e}')

    # Final fallback: PostgreSQL persistence (common for remote workers).
    try:
        persisted = await db.db_list_messages(
            session_id=session_id, limit=limit
        )
        if persisted:
            # Normalize DB rows into the shape expected by the Swift client
            # (SessionMessage: {id, sessionID, role, info{...}, time{created}, model, ...}).
            normalized: List[Dict[str, Any]] = []
            for row in persisted:
                role = row.get('role')
                model = row.get('model')
                content = row.get('content')
                created_at = row.get('created_at')
                normalized.append(
                    {
                        'id': row.get('id'),
                        'sessionID': session_id,
                        'role': role,
                        'info': {
                            'role': role,
                            'model': model,
                            'content': content,
                        },
                        'time': {'created': created_at},
                        'model': model,
                        'cost': row.get('cost'),
                        'tokens': row.get('tokens', {}),
                    }
                )
            return {
                'messages': normalized,
                'session_id': session_id,
                'source': 'database',
            }
    except Exception as e:
        logger.debug(f'Failed to read session messages from PostgreSQL: {e}')

    return {'messages': [], 'session_id': session_id, 'source': 'local_state'}


async def _read_local_session(
    workspace_path: str, session_id: str
) -> Optional[Dict[str, Any]]:
    """Read a specific session from agent's local state directory."""
    session_file = os.path.join(
        workspace_path, '.codetether', 'state', 'session', f'{session_id}.json'
    )

    if not os.path.exists(session_file):
        return None

    try:
        with open(session_file, 'r') as f:
            return json.load(f)
    except Exception as e:
        logger.warning(f'Failed to read session file {session_file}: {e}')
        return None


async def _read_local_session_messages(
    workspace_path: str, session_id: str
) -> List[Dict[str, Any]]:
    """Read messages from a session's local state."""
    session_data = await _read_local_session(workspace_path, session_id)
    if session_data:
        return session_data.get('messages', [])
    return []


# Helper function to integrate monitoring with existing A2A server


# ========================================
# Worker Registration & Management
# ========================================

# In-memory worker registry (workers are transient - they re-register on start)
_registered_workers: Dict[str, Dict[str, Any]] = {}


# Worker profiles and agent definition CRUD are served by the native Rust API.


# ========================================
# Task Reaper / Stuck Task Recovery
# ========================================


# ========================================
# Authentication & User Session Management
# ========================================

# Authentication status and OIDC login are served by the native Rust API.


# Provider credentials and workspace transfers are served by the native Rust API.

AVAILABLE_VOICES = [
    {
        'id': '960f89fc',
        'name': 'Riley',
        'description': 'Local Qwen TTS cloned voice',
    },
]


class VoiceSessionRequest(BaseModel):
    workspace_id: Optional[str] = None
    worker_id: Optional[str] = None
    session_id: Optional[str] = None
    voice: str = '960f89fc'
    mode: str = 'chat'
    playback_style: str = 'verbatim'
    user_id: Optional[str] = None


class VoiceSessionResponse(BaseModel):
    room_name: str
    access_token: str
    livekit_url: str
    voice: str
    mode: str
    playback_style: str
    expires_at: str
    user_id: str


voice_router = APIRouter(prefix='/v1/voice', tags=['voice'])


_livekit_bridge_instance = None


def get_livekit_bridge():
    """Get or create the cached LiveKit bridge singleton."""
    global _livekit_bridge_instance
    if _livekit_bridge_instance is not None:
        return _livekit_bridge_instance
    try:
        from .livekit_bridge import create_livekit_bridge

        bridge = create_livekit_bridge()
        if bridge:
            logger.info('LiveKit bridge initialized for voice API')
            _livekit_bridge_instance = bridge
        else:
            logger.info(
                'LiveKit bridge not configured - voice features disabled'
            )
        return bridge
    except Exception as e:
        logger.warning(f'Failed to initialize LiveKit bridge: {e}')
        return None


@voice_router.on_event('shutdown')
async def voice_shutdown():
    """Close LiveKit bridge resources on shutdown."""
    global _livekit_bridge_instance
    if _livekit_bridge_instance is not None:
        await _livekit_bridge_instance.close()
        _livekit_bridge_instance = None


@voice_router.get('/voices')
async def list_voices():
    """List available voice options."""
    return {'voices': AVAILABLE_VOICES}


@voice_router.post('/sessions', response_model=VoiceSessionResponse)
async def create_voice_session(
    request: VoiceSessionRequest,
    user: Dict[str, Any] = Depends(require_permission('voice:write')),
):
    """Start a new voice session."""
    bridge = get_livekit_bridge()
    if not bridge:
        raise HTTPException(
            status_code=503,
            detail='LiveKit not available - voice sessions require LiveKit configuration',
        )

    if request.voice not in [v['id'] for v in AVAILABLE_VOICES]:
        raise HTTPException(
            status_code=400,
            detail=f'Invalid voice: {request.voice}. Available voices: {[v["id"] for v in AVAILABLE_VOICES]}',
        )

    if request.mode not in ['chat', 'playback']:
        raise HTTPException(
            status_code=400, detail='Mode must be "chat" or "playback"'
        )

    if request.playback_style not in ['verbatim', 'summary']:
        raise HTTPException(
            status_code=400,
            detail='Playback style must be "verbatim" or "summary"',
        )

    room_name = f'voice-{uuid.uuid4().hex[:12]}'
    workspace_id = (
        request.workspace_id.strip() if request.workspace_id else None
    )
    worker_id = request.worker_id.strip() if request.worker_id else None

    # Authorize execution targets before dispatching an agent. Room ownership
    # alone must not grant access to someone else's workspace or session.
    if request.session_id:
        session = await db.db_get_session(request.session_id)
        session_workspace = session.get('workspace_id') if session else None
        if not session_workspace or (
            workspace_id and session_workspace != workspace_id
        ):
            raise HTTPException(status_code=404, detail='Voice target not found')
        workspace_id = session_workspace
    if workspace_id:
        workspace = await db.db_get_workspace(workspace_id)
        if not workspace or (
            (workspace.get('tenant_id') or None)
            != (user.get('tenant_id') or None)
        ):
            raise HTTPException(status_code=404, detail='Voice target not found')
        if worker_id and worker_id != workspace.get('worker_id'):
            raise HTTPException(status_code=404, detail='Voice target not found')
    elif worker_id:
        raise HTTPException(
            status_code=400,
            detail='A workspace is required when selecting a voice worker',
        )

    metadata = {
        'voice': request.voice,
        'mode': request.mode,
        'playback_style': request.playback_style,
        'workspace_id': workspace_id,
        'codebase_id': workspace_id,
        'session_id': request.session_id,
        **voice_owner(user),
        'worker_id': worker_id,
        'target_worker_id': worker_id,
    }

    try:
        await bridge.create_room(room_name=room_name, metadata=metadata)
    except Exception as e:
        logger.error(f'Failed to create LiveKit room: {e}')
        raise HTTPException(
            status_code=500, detail=f'Failed to create voice room: {str(e)}'
        )

    voice_agent_name = os.getenv(
        'LIVEKIT_VOICE_AGENT_NAME',
        os.getenv('VOICE_AGENT_NAME', 'codetether-voice-agent'),
    )
    try:
        dispatch = await bridge.dispatch_agent(
            room_name=room_name,
            agent_name=voice_agent_name,
            metadata=json.dumps(metadata),
        )
        logger.info(
            f'Created voice dispatch for room {room_name} '
            f'(agent={voice_agent_name}, dispatch_id={dispatch.get("id")})'
        )
    except Exception as e:
        logger.error(
            f'Failed to create voice dispatch for room {room_name}: {e}'
        )
        try:
            await bridge.delete_room(room_name)
        except Exception:
            pass
        raise HTTPException(
            status_code=500,
            detail='Failed to dispatch voice agent. '
            'Ensure voice worker is online and LIVEKIT_VOICE_AGENT_NAME matches.',
        )

    # Never mint another principal's token using a client-supplied identity.
    user_identity = metadata['user_id']

    try:
        access_token = bridge.mint_access_token(
            identity=user_identity,
            room_name=room_name,
            a2a_role='participant',
            metadata=json.dumps(metadata),
            ttl_minutes=60,
        )
    except Exception as e:
        logger.error(f'Failed to mint access token: {e}')
        try:
            await bridge.delete_room(room_name)
        except Exception:
            pass
        raise HTTPException(
            status_code=500, detail=f'Failed to generate access token: {str(e)}'
        )

    expires_at = datetime.now() + timedelta(minutes=60)

    logger.info(f'Created voice session {room_name} with voice {request.voice}')

    return VoiceSessionResponse(
        room_name=room_name,
        access_token=access_token,
        livekit_url=bridge.public_url,
        voice=request.voice,
        mode=request.mode,
        playback_style=request.playback_style,
        expires_at=expires_at.isoformat(),
        user_id=user_identity,
    )


@voice_router.get('/sessions/{room_name}')
async def get_voice_session(
    room_name: str,
    user_id: Optional[str] = None,
    user: Dict[str, Any] = Depends(require_permission('voice:read')),
):
    """Get session info for a voice session.

    If user_id is provided, a new access token will be generated for reconnection.
    """
    bridge = get_livekit_bridge()
    if not bridge:
        raise HTTPException(status_code=503, detail='LiveKit not available')

    room_info, metadata = await owned_voice_room(bridge, room_name, user)

    response = {
        'room_name': room_name,
        'status': 'active',
        'num_participants': room_info.get('num_participants', 0),
        'created_at': room_info.get('creation_time'),
        'voice': metadata.get('voice'),
        'mode': metadata.get('mode'),
        'playback_style': metadata.get('playback_style'),
        'workspace_id': metadata.get('workspace_id'),
        'worker_id': metadata.get('worker_id'),
        'session_id': metadata.get('session_id'),
        'livekit_url': bridge.public_url,
        'user_id': metadata['user_id'],
    }

    if user_id:
        try:
            access_token = bridge.mint_access_token(
                identity=metadata['user_id'],
                room_name=room_name,
                a2a_role='participant',
                metadata=json.dumps(metadata),
                ttl_minutes=60,
            )
            response['access_token'] = access_token
            response['expires_at'] = (
                datetime.now() + timedelta(minutes=60)
            ).isoformat()
        except Exception as e:
            logger.warning(f'Failed to mint access token for reconnection: {e}')
            raise HTTPException(
                status_code=503, detail='Failed to generate reconnection token'
            ) from e

    return response


@voice_router.delete('/sessions/{room_name}')
async def delete_voice_session(
    room_name: str,
    user: Dict[str, Any] = Depends(require_permission('voice:delete')),
):
    """End a voice session."""
    bridge = get_livekit_bridge()
    if not bridge:
        raise HTTPException(status_code=503, detail='LiveKit not available')

    await owned_voice_room(bridge, room_name, user)
    success = await bridge.delete_room(room_name)
    if not success:
        raise HTTPException(
            status_code=500, detail=f'Failed to delete room {room_name}'
        )

    logger.info(f'Deleted voice session {room_name}')
    return {'success': True, 'room_name': room_name}


@voice_router.get('/sessions/{room_name}/state')
async def get_voice_session_state(
    room_name: str,
    user: Dict[str, Any] = Depends(require_permission('voice:read')),
):
    """Get the current agent state for a voice session.

    Returns the agent's current state: idle, listening, thinking, speaking, or error.
    This endpoint is used by voice clients to update their UI with the agent's status.

    State comes from the agent participant's LiveKit attributes. A worker
    without state telemetry is 'unknown'; service outages return HTTP 503.
    """
    bridge = get_livekit_bridge()
    if not bridge:
        raise HTTPException(status_code=503, detail='LiveKit not available')

    try:
        await owned_voice_room(bridge, room_name, user)
        return await voice_agent_state(bridge, room_name)

    except HTTPException:
        raise
    except Exception as e:
        logger.warning(f'Failed to get session state for {room_name}: {e}')
        raise HTTPException(
            status_code=503,
            detail='Voice session state unavailable',
        ) from e


# Export the monitoring service, routers and helpers
__all__ = [
    'monitor_router',
    'agent_router',
    'agent_router_alias',  # backward-compat alias for agent_router
    'voice_router',
    'get_agent_bridge',
]
