"""Legacy PRD chat endpoints; Ralph execution and recovery run in Rust."""

import uuid
from typing import List, Dict, Optional
from datetime import datetime, timezone
from fastapi import APIRouter, HTTPException
from pydantic import BaseModel

from . import database as db

ralph_router = APIRouter(prefix='/v1/ralph', tags=['ralph'])


class PRDChatRequest(BaseModel):
    """Request for PRD chat."""

    message: str
    conversation_id: Optional[str] = 'prd-builder'
    history: Optional[List[Dict[str, str]]] = None
    model: Optional[str] = None
    worker_id: Optional[str] = None  # Route to specific worker
    codebase_id: Optional[str] = None  # Target codebase


class PRDChatResponse(BaseModel):
    """Response from PRD chat."""

    task_id: str
    status: str


PRD_SYSTEM_PROMPT = """You are a helpful assistant that helps users create Product Requirements Documents (PRDs) for software development.

Your role is to:
1. Ask clarifying questions about the feature/project
2. Understand the user's requirements
3. Generate a structured PRD with user stories

When you have enough information, generate a PRD in this JSON format:
```json
{
  "project": "Project Name",
  "branchName": "feature/branch-name",
  "description": "Brief description of the feature",
  "userStories": [
    {
      "id": "US-001",
      "title": "Story title",
      "description": "As a [user], I want [feature] so that [benefit]",
      "acceptanceCriteria": ["Criteria 1", "Criteria 2"],
      "priority": 1
    }
  ]
}
```

Keep responses concise. Ask one or two questions at a time. When ready to generate the PRD, include the JSON block in your response."""


@ralph_router.post('/chat')
async def prd_chat(request: PRDChatRequest):
    """Chat endpoint for AI-assisted PRD generation - creates a task for workers."""
    from .monitor_api import get_agent_bridge

    bridge = get_agent_bridge()
    if not bridge:
        raise HTTPException(
            status_code=500, detail='Agent bridge not available'
        )

    # Build conversation context
    conversation_history = ''
    if request.history:
        for msg in request.history:
            role = 'User' if msg.get('role') == 'user' else 'Assistant'
            conversation_history += f'{role}: {msg.get("content", "")}\n\n'

    prompt = f'{PRD_SYSTEM_PROMPT}\n\nPrevious conversation:\n{conversation_history}\nUser: {request.message}'

    # Use provided codebase_id, or None for global tasks
    codebase_id = (
        request.codebase_id
        if request.codebase_id and request.codebase_id != 'global'
        else None
    )

    # Create a session to track PRD chat history
    # Use conversation_id as the session identifier to group related messages
    session_id = request.conversation_id or 'prd-builder'

    # Generate a unique session UUID if codebase_id is provided
    if codebase_id:
        # Check if session exists for this conversation_id + codebase_id
        existing_sessions = await db.db_list_sessions(codebase_id)
        existing_prd_session = None
        for s in existing_sessions:
            if (
                s.get('metadata', {}).get('conversation_id')
                == request.conversation_id
            ):
                existing_prd_session = s
                break

        if existing_prd_session:
            session_id = existing_prd_session.get('id')
        else:
            # Create new session
            session_id = str(uuid.uuid4())
            await db.db_upsert_session(
                {
                    'id': session_id,
                    'codebase_id': codebase_id,
                    'title': f'PRD Chat: {request.message[:50]}',
                    'metadata': {
                        'prd_chat': True,
                        'conversation_id': request.conversation_id
                        or 'prd-builder',
                    },
                }
            )

        # Track this as a PRD chat session (upsert to prd_chat_sessions table)
        if session_id:
            await db.db_upsert_prd_chat_session(
                codebase_id=codebase_id,
                session_id=session_id,
                title=f'PRD Chat: {request.message[:50]}',
            )

        # Store user message in session
        await db.db_upsert_message(
            {
                'id': str(uuid.uuid4()),
                'session_id': session_id,
                'role': 'user',
                'content': request.message,
                'created_at': datetime.now(timezone.utc).isoformat(),
            }
        )

    # Create task for workers to pick up
    metadata = {
        'prd_chat': True,
        'conversation_id': request.conversation_id,
    }
    if codebase_id:
        metadata['session_id'] = session_id
    # If worker_id specified, add to metadata for routing
    if request.worker_id:
        metadata['target_worker_id'] = request.worker_id

    task = await bridge.create_task(
        codebase_id=codebase_id,
        title=f'PRD Chat: {request.message[:50]}',
        prompt=prompt,
        agent_type='general',
        priority=5,
        model=request.model,
        metadata=metadata,
    )

    if not task:
        raise HTTPException(status_code=500, detail='Failed to create task')

    return PRDChatResponse(task_id=task.id, status=task.status.value)


# ============================================================================
# PRD Chat Sessions Endpoint
# ============================================================================


class PRDChatSession(BaseModel):
    """A PRD chat session."""

    id: str
    codebase_id: str
    session_id: str
    title: Optional[str] = None
    message_count: int = 0
    created_at: Optional[str] = None
    updated_at: Optional[str] = None


class PRDChatSessionsResponse(BaseModel):
    """Response for listing PRD chat sessions."""

    sessions: List[PRDChatSession]


@ralph_router.get('/chat/sessions/{codebase_id}')
async def list_prd_chat_sessions(
    codebase_id: str, limit: int = 50
) -> PRDChatSessionsResponse:
    """List PRD chat sessions for a codebase."""
    rows = await db.db_list_prd_chat_sessions(codebase_id, limit)

    sessions = []
    for row in rows:
        created = row.get('created_at')
        updated = row.get('updated_at')
        sessions.append(
            PRDChatSession(
                id=str(row.get('id', '')),
                codebase_id=row.get('codebase_id', ''),
                session_id=row.get('session_id', ''),
                title=row.get('title'),
                message_count=row.get('message_count', 0),
                created_at=created.isoformat() if created else None,
                updated_at=updated.isoformat() if updated else None,
            )
        )

    return PRDChatSessionsResponse(sessions=sessions)
