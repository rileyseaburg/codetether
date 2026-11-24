"""
PostgreSQL database persistence layer for A2A Server.

Provides durable storage for workers, workspaces, tasks, and sessions
that survives server restarts and works across multiple replicas.

Configuration:
    DATABASE_URL: PostgreSQL connection string
        Format: postgresql://user:password@host:port/database
        Example: postgresql://a2a:secret@localhost:5432/a2a_server

Row-Level Security (RLS):
    RLS_ENABLED: Enable database-level tenant isolation (default: false)
    RLS_STRICT_MODE: Require tenant context for all queries (default: false)

    When RLS is enabled, the database enforces tenant isolation at the row level.
    Use the tenant_scope() context manager or set_tenant_context() to set the
    tenant context before executing queries.

    See a2a_server/rls.py for RLS utilities and documentation.
"""

import asyncio
import json
import logging
import os
import uuid
from contextlib import asynccontextmanager
from datetime import datetime
from typing import Any, Dict, List, Optional, Union

logger = logging.getLogger(__name__)

# Database URL from environment — no hardcoded fallback.
# One of DATABASE_URL or A2A_DATABASE_URL MUST be set.
DATABASE_URL = os.environ.get('DATABASE_URL') or os.environ.get('A2A_DATABASE_URL')
if not DATABASE_URL:
    raise RuntimeError(
        'DATABASE_URL (or A2A_DATABASE_URL) environment variable is required. '
        'Example: postgresql://user:pass@host:5432/dbname'
    )

# Module-level state
_pool = None
_pool_lock = asyncio.Lock()
_initialized = False

# RLS Configuration (can be overridden by environment)
# RLS is enabled by default for multi-tenant isolation.
RLS_ENABLED = os.environ.get('RLS_ENABLED', 'true').lower() == 'true'
RLS_STRICT_MODE = os.environ.get('RLS_STRICT_MODE', 'false').lower() == 'true'


def _parse_timestamp(value: Union[str, datetime, None]) -> Optional[datetime]:
    """Parse a timestamp from string or datetime to datetime object."""
    if value is None:
        return None
    if isinstance(value, datetime):
        return value
    if isinstance(value, str):
        try:
            # Try ISO format first
            return datetime.fromisoformat(value.replace('Z', '+00:00'))
        except ValueError:
            try:
                # Try common formats
                return datetime.strptime(value, '%Y-%m-%dT%H:%M:%S.%f')
            except ValueError:
                try:
                    return datetime.strptime(value, '%Y-%m-%dT%H:%M:%S')
                except ValueError:
                    return datetime.utcnow()
    return datetime.utcnow()


async def get_pool():
    """Get or create the asyncpg connection pool."""
    global _pool, _initialized

    if _pool is not None:
        return _pool

    if not DATABASE_URL:
        return None

    async with _pool_lock:
        if _pool is not None:
            return _pool

        try:
            import asyncpg

            _pool = await asyncpg.create_pool(
                DATABASE_URL,
                min_size=1,
                max_size=10,
                command_timeout=30,
            )
            logger.info(f'✓ PostgreSQL connection pool created')

            # Initialize schema if needed
            if not _initialized:
                await _init_schema()
                _initialized = True

            return _pool
        except ImportError:
            logger.warning(
                'asyncpg not installed, PostgreSQL persistence disabled'
            )
            return None
        except Exception as e:
            logger.error(f'Failed to create PostgreSQL pool: {e}')
            return None


async def _init_schema():
    """Initialize database schema if tables don't exist."""
    pool = await get_pool()
    if not pool:
        return

    async with pool.acquire() as conn:
        # Tenants table (multi-tenant support)
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS tenants (
                id TEXT PRIMARY KEY,
                realm_name TEXT UNIQUE NOT NULL,
                display_name TEXT,
                plan TEXT DEFAULT 'free',
                stripe_customer_id TEXT,
                stripe_subscription_id TEXT,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                updated_at TIMESTAMPTZ DEFAULT NOW()
            )
        """)

        # Workers table
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS workers (
                worker_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                capabilities JSONB DEFAULT '[]'::jsonb,
                hostname TEXT,
                models JSONB DEFAULT '[]'::jsonb,
                global_workspace_id TEXT,
                registered_at TIMESTAMPTZ DEFAULT NOW(),
                last_seen TIMESTAMPTZ DEFAULT NOW(),
                status TEXT DEFAULT 'active',
                tenant_id TEXT REFERENCES tenants(id)
            )
        """)

        # Migration: Add models column if it doesn't exist
        try:
            await conn.execute(
                "ALTER TABLE workers ADD COLUMN IF NOT EXISTS models JSONB DEFAULT '[]'::jsonb"
            )
        except Exception:
            pass

        # Migration: Add global_workspace_id column if it doesn't exist
        try:
            await conn.execute(
                'ALTER TABLE workers ADD COLUMN IF NOT EXISTS global_workspace_id TEXT'
            )
        except Exception:
            pass

        # Migration: Add tenant_id column to workers if it doesn't exist
        try:
            await conn.execute(
                'ALTER TABLE workers ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id)'
            )
        except Exception:
            pass

        # Workspaces table
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS workspaces (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                path TEXT NOT NULL,
                description TEXT DEFAULT '',
                worker_id TEXT REFERENCES workers(worker_id) ON DELETE SET NULL,
                agent_config JSONB DEFAULT '{}'::jsonb,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                updated_at TIMESTAMPTZ DEFAULT NOW(),
                status TEXT DEFAULT 'active',
                session_id TEXT,
                agent_port INTEGER,
                tenant_id TEXT REFERENCES tenants(id),
                minio_path TEXT,
                last_sync_at TIMESTAMPTZ
            )
        """)

        # Migration: Add tenant_id column to workspaces if it doesn't exist
        try:
            await conn.execute(
                'ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id)'
            )
        except Exception:
            pass

        # Migration: Add MinIO columns to workspaces
        try:
            await conn.execute(
                'ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS minio_path TEXT'
            )
        except Exception:
            pass
        try:
            await conn.execute(
                'ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS last_sync_at TIMESTAMPTZ'
            )
        except Exception:
            pass

        # Migration: Add Git repo columns to workspaces
        for col_def in [
            'git_url TEXT',
            'git_branch TEXT DEFAULT \'main\'',
        ]:
            try:
                await conn.execute(
                    f'ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS {col_def}'
                )
            except Exception:
                pass

        # Tasks table
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                workspace_id TEXT REFERENCES workspaces(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                prompt TEXT NOT NULL,
                agent_type TEXT DEFAULT 'build',
                status TEXT DEFAULT 'pending',
                priority INTEGER DEFAULT 0,
                worker_id TEXT REFERENCES workers(worker_id) ON DELETE SET NULL,
                result TEXT,
                error TEXT,
                metadata JSONB DEFAULT '{}'::jsonb,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                updated_at TIMESTAMPTZ DEFAULT NOW(),
                started_at TIMESTAMPTZ,
                completed_at TIMESTAMPTZ,
                tenant_id TEXT REFERENCES tenants(id)
            )
        """)

        # Migration: Add tenant_id column to tasks if it doesn't exist
        try:
            await conn.execute(
                'ALTER TABLE tasks ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id)'
            )
        except Exception:
            pass

        # Migration: Add model column to tasks if it doesn't exist
        try:
            await conn.execute(
                'ALTER TABLE tasks ADD COLUMN IF NOT EXISTS model TEXT'
            )
        except Exception:
            pass

        # Migration: Rename codebase_id -> workspace_id across all tables
        for _tbl in ['tasks', 'sessions', 'inbound_emails', 'outbound_emails',
                      'ralph_runs', 'prd_chat_sessions', 'perpetual_loops']:
            try:
                await conn.execute(
                    f'ALTER TABLE {_tbl} RENAME COLUMN codebase_id TO workspace_id'
                )
            except Exception:
                pass

        # Migration: Rename opencode_port -> agent_port in workspaces
        try:
            await conn.execute(
                'ALTER TABLE workspaces RENAME COLUMN opencode_port TO agent_port'
            )
        except Exception:
            pass

        # Sessions table (for worker-synced sessions)
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                workspace_id TEXT REFERENCES workspaces(id) ON DELETE CASCADE,
                project_id TEXT,
                directory TEXT,
                title TEXT,
                version TEXT,
                summary JSONB DEFAULT '{}'::jsonb,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                updated_at TIMESTAMPTZ DEFAULT NOW(),
                tenant_id TEXT REFERENCES tenants(id),
                knative_service_name TEXT,
                worker_status TEXT DEFAULT 'pending',
                last_activity_at TIMESTAMPTZ
            )
        """)

        # Migration: Add tenant_id column to sessions if it doesn't exist
        try:
            await conn.execute(
                'ALTER TABLE sessions ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id)'
            )
        except Exception:
            pass

        # Migration: Add Knative session worker columns to sessions
        try:
            await conn.execute(
                'ALTER TABLE sessions ADD COLUMN IF NOT EXISTS knative_service_name TEXT'
            )
        except Exception:
            pass
        try:
            await conn.execute(
                "ALTER TABLE sessions ADD COLUMN IF NOT EXISTS worker_status TEXT DEFAULT 'pending'"
            )
        except Exception:
            pass
        try:
            await conn.execute(
                'ALTER TABLE sessions ADD COLUMN IF NOT EXISTS last_activity_at TIMESTAMPTZ'
            )
        except Exception:
            pass

        # Messages table (for session messages)
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS session_messages (
                id TEXT PRIMARY KEY,
                session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
                role TEXT,
                content TEXT,
                model TEXT,
                cost REAL,
                tokens JSONB DEFAULT '{}'::jsonb,
                tool_calls JSONB DEFAULT '[]'::jsonb,
                created_at TIMESTAMPTZ DEFAULT NOW()
            )
        """)

        # Monitor messages table (for agent monitoring)
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS monitor_messages (
                id TEXT PRIMARY KEY,
                timestamp TIMESTAMPTZ DEFAULT NOW(),
                type TEXT NOT NULL,
                agent_name TEXT NOT NULL,
                content TEXT NOT NULL,
                metadata JSONB DEFAULT '{}'::jsonb,
                response_time REAL,
                tokens INTEGER,
                error TEXT
            )
        """)

        # Inbound emails table (for email reply tracking)
        # Note: task_id is not a FK because tasks may be in-memory only
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS inbound_emails (
                id TEXT PRIMARY KEY,
                from_email TEXT NOT NULL,
                to_email TEXT NOT NULL,
                subject TEXT,
                body_text TEXT,
                body_html TEXT,
                session_id TEXT,
                workspace_id TEXT,
                task_id TEXT,
                sender_ip TEXT,
                spf_result TEXT,
                status TEXT DEFAULT 'received',
                error TEXT,
                metadata JSONB DEFAULT '{}'::jsonb,
                received_at TIMESTAMPTZ DEFAULT NOW(),
                processed_at TIMESTAMPTZ,
                tenant_id TEXT REFERENCES tenants(id)
            )
        """)

        # Outbound emails table (for sent email tracking)
        # Note: task_id is not a FK because tasks may be in-memory only
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS outbound_emails (
                id TEXT PRIMARY KEY,
                to_email TEXT NOT NULL,
                from_email TEXT NOT NULL,
                reply_to TEXT,
                subject TEXT NOT NULL,
                body_html TEXT,
                body_text TEXT,
                task_id TEXT,
                session_id TEXT,
                workspace_id TEXT,
                worker_id TEXT,
                status TEXT DEFAULT 'queued',
                sendgrid_message_id TEXT,
                error TEXT,
                metadata JSONB DEFAULT '{}'::jsonb,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                sent_at TIMESTAMPTZ,
                tenant_id TEXT REFERENCES tenants(id)
            )
        """)

        # Ralph runs table for autonomous development
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS ralph_runs (
                id TEXT PRIMARY KEY,
                prd JSONB NOT NULL,
                workspace_id TEXT,
                model TEXT,
                status TEXT DEFAULT 'pending',
                max_iterations INTEGER DEFAULT 10,
                current_iteration INTEGER DEFAULT 0,
                run_mode TEXT DEFAULT 'sequential',
                max_parallel INTEGER DEFAULT 3,
                story_results JSONB DEFAULT '[]'::jsonb,
                logs JSONB DEFAULT '[]'::jsonb,
                error TEXT,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                started_at TIMESTAMPTZ,
                completed_at TIMESTAMPTZ,
                tenant_id TEXT REFERENCES tenants(id)
            )
        """)

        # Cronjobs table
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS cronjobs (
                id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                tenant_id TEXT REFERENCES tenants(id),
                user_id TEXT,
                name TEXT NOT NULL,
                description TEXT,
                cron_expression TEXT NOT NULL,
                task_template JSONB DEFAULT '{}'::jsonb,
                timezone TEXT DEFAULT 'UTC',
                enabled BOOLEAN DEFAULT true,
                run_count INTEGER DEFAULT 0,
                last_run_at TIMESTAMPTZ,
                next_run_at TIMESTAMPTZ,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                updated_at TIMESTAMPTZ DEFAULT NOW()
            )
        """)

        # Cronjob runs table
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS cronjob_runs (
                id TEXT PRIMARY KEY,
                cronjob_id UUID REFERENCES cronjobs(id) ON DELETE CASCADE,
                tenant_id TEXT REFERENCES tenants(id),
                status TEXT DEFAULT 'pending',
                task_id TEXT,
                error TEXT,
                duration_ms DOUBLE PRECISION,
                started_at TIMESTAMPTZ DEFAULT NOW(),
                completed_at TIMESTAMPTZ
            )
        """)

        # Create indexes
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workers_status ON workers(status)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workers_last_seen ON workers(last_seen)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workspaces_worker ON workspaces(worker_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workspaces_status ON workspaces(status)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workspaces_path ON workspaces(path)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_tasks_workspace ON tasks(workspace_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_tasks_worker ON tasks(worker_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_tasks_priority ON tasks(priority DESC, created_at ASC)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_messages_session ON session_messages(session_id)'
        )

        # Cronjob indexes
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_cronjobs_tenant ON cronjobs(tenant_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_cronjobs_next_run ON cronjobs(next_run_at) WHERE enabled = true'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_cronjob_runs_job ON cronjob_runs(cronjob_id)'
        )

        # Tenant indexes
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_tenants_realm ON tenants(realm_name)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workers_tenant ON workers(tenant_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_workspaces_tenant ON workspaces(tenant_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_tasks_tenant ON tasks(tenant_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_sessions_tenant ON sessions(tenant_id)'
        )

        # Email indexes
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_inbound_emails_session ON inbound_emails(session_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_inbound_emails_from ON inbound_emails(from_email)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_inbound_emails_received ON inbound_emails(received_at DESC)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_inbound_emails_status ON inbound_emails(status)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_outbound_emails_task ON outbound_emails(task_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_outbound_emails_session ON outbound_emails(session_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_outbound_emails_to ON outbound_emails(to_email)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_outbound_emails_created ON outbound_emails(created_at DESC)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_outbound_emails_status ON outbound_emails(status)'
        )

        # Ralph indexes
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_ralph_runs_status ON ralph_runs(status)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_ralph_runs_created ON ralph_runs(created_at DESC)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_ralph_runs_workspace ON ralph_runs(workspace_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_ralph_runs_tenant ON ralph_runs(tenant_id)'
        )

        # Agent Definitions table (custom agents per worker)
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS agent_definitions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                mode TEXT DEFAULT 'primary',
                native BOOLEAN DEFAULT FALSE,
                hidden BOOLEAN DEFAULT FALSE,
                model TEXT,
                temperature REAL,
                top_p REAL,
                max_steps INTEGER,
                system_prompt TEXT,
                worker_id TEXT REFERENCES workers(worker_id) ON DELETE CASCADE,
                tenant_id TEXT REFERENCES tenants(id),
                created_at TIMESTAMPTZ DEFAULT NOW(),
                updated_at TIMESTAMPTZ DEFAULT NOW(),
                UNIQUE(worker_id, name)
            )
        """)

        # Index for listing agents by worker
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_agent_definitions_worker ON agent_definitions(worker_id)'
        )
        await conn.execute(
            'CREATE INDEX IF NOT EXISTS idx_agent_definitions_tenant ON agent_definitions(tenant_id)'
        )

        logger.info('✓ PostgreSQL schema initialized')


async def close_pool():
    """Close the database connection pool."""
    global _pool
    if _pool:
        await _pool.close()
        _pool = None
        logger.info('PostgreSQL connection pool closed')


# ========================================
# Worker Operations
# ========================================


async def db_list_workers(
    status: Optional[str] = None,
    tenant_id: Optional[str] = None,
    *, strict: bool = False,
) -> List[Dict[str, Any]]:
    """List all workers, optionally filtered by status or tenant."""
    pool = await get_pool()
    if not pool:
        if strict:
            raise RuntimeError('Worker database unavailable')
        return []

    try:
        async with pool.acquire() as conn:
            query = 'SELECT * FROM workers WHERE 1=1'
            params = []
            param_idx = 1

            if status:
                query += f' AND status = ${param_idx}'
                params.append(status)
                param_idx += 1

            if tenant_id:
                query += f' AND tenant_id = ${param_idx}'
                params.append(tenant_id)
                param_idx += 1

            query += ' ORDER BY last_seen DESC'

            rows = await conn.fetch(query, *params)
            return [_row_to_worker(row) for row in rows]
    except Exception as e:
        logger.error(f'Failed to list workers: {e}')
        if strict:
            raise
        return []


# ========================================
# Agent Definition Operations
# ========================================


def _row_to_worker(row) -> Dict[str, Any]:
    """Convert a database row to a worker dict."""
    return {
        'worker_id': row['worker_id'],
        'name': row['name'],
        'capabilities': json.loads(row['capabilities'])
        if isinstance(row['capabilities'], str)
        else row['capabilities'],
        'hostname': row['hostname'],
        'models': json.loads(row['models'])
        if isinstance(row['models'], str)
        else row['models'],
        'global_workspace_id': row['global_workspace_id'],
        'registered_at': row['registered_at'].isoformat()
        if row['registered_at']
        else None,
        'last_seen': row['last_seen'].isoformat() if row['last_seen'] else None,
        'status': row['status'],
    }


# ========================================
# Workspace Operations
# ========================================


async def db_upsert_workspace(
    workspace: Dict[str, Any], tenant_id: Optional[str] = None
) -> bool:
    """Insert or update a workspace in the database.

    Args:
        workspace: The workspace data dict
        tenant_id: Optional tenant ID for multi-tenant isolation
    """
    pool = await get_pool()
    if not pool:
        return False

    try:
        # Handle both 'created_at' and 'registered_at' field names
        created_at = workspace.get('created_at') or workspace.get('registered_at')
        # Use provided tenant_id or fall back to workspace dict
        effective_tenant_id = tenant_id or workspace.get('tenant_id')

        async with pool.acquire() as conn:
            await conn.execute(
                """
                INSERT INTO workspaces (id, name, path, description, worker_id, agent_config, created_at, updated_at, status, session_id, agent_port, tenant_id, git_url, git_branch)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
                ON CONFLICT (id)
                DO UPDATE SET
                    name = EXCLUDED.name,
                    path = EXCLUDED.path,
                    description = EXCLUDED.description,
                    worker_id = EXCLUDED.worker_id,
                    agent_config = EXCLUDED.agent_config,
                    updated_at = NOW(),
                    status = EXCLUDED.status,
                    session_id = EXCLUDED.session_id,
                    agent_port = EXCLUDED.agent_port,
                    tenant_id = COALESCE(EXCLUDED.tenant_id, workspaces.tenant_id),
                    git_url = COALESCE(EXCLUDED.git_url, workspaces.git_url),
                    git_branch = COALESCE(EXCLUDED.git_branch, workspaces.git_branch)
            """,
                workspace.get('id'),
                workspace.get('name'),
                workspace.get('path'),
                workspace.get('description', ''),
                workspace.get('worker_id'),
                json.dumps(workspace.get('agent_config', {})),
                _parse_timestamp(created_at) or datetime.utcnow(),
                _parse_timestamp(workspace.get('updated_at'))
                or datetime.utcnow(),
                workspace.get('status', 'active'),
                workspace.get('session_id'),
                workspace.get('agent_port'),
                effective_tenant_id,
                workspace.get('git_url'),
                workspace.get('git_branch', 'main'),
            )
        return True
    except Exception as e:
        logger.error(f'Failed to upsert workspace: {e}')
        return False


async def db_get_workspace(workspace_id: str) -> Optional[Dict[str, Any]]:
    """Get a workspace by ID."""
    pool = await get_pool()
    if not pool:
        return None

    try:
        async with pool.acquire() as conn:
            row = await conn.fetchrow(
                'SELECT * FROM workspaces WHERE id = $1', workspace_id
            )
            if row:
                return _row_to_workspace(row)
        return None
    except Exception as e:
        logger.error(f'Failed to get workspace: {e}')
        return None


def _row_to_workspace(row) -> Dict[str, Any]:
    """Convert a database row to a workspace dict."""
    agent_config = row['agent_config']
    if isinstance(agent_config, str):
        agent_config = json.loads(agent_config)
    elif agent_config is None:
        agent_config = {}

    return {
        'id': row['id'],
        'name': row['name'],
        'path': row['path'],
        'description': row['description'],
        'worker_id': row['worker_id'],
        'agent_config': agent_config,
        'created_at': row['created_at'].isoformat()
        if row['created_at']
        else None,
        'updated_at': row['updated_at'].isoformat()
        if row['updated_at']
        else None,
        'status': row['status'],
        'session_id': row['session_id'],
        'agent_port': row['agent_port'],
        'minio_path': row.get('minio_path'),
        'last_sync_at': row['last_sync_at'].isoformat()
        if row.get('last_sync_at')
        else None,
    }


# ========================================
# Backward Compatibility Aliases
# ========================================
# These aliases allow legacy code to continue using 'codebase' function names.
# They delegate to the equivalent 'workspace' functions.

# Alias for db_upsert_workspace
db_upsert_codebase = db_upsert_workspace

# ========================================
# Task Operations
# ========================================


async def db_upsert_task(
    task: Dict[str, Any], tenant_id: Optional[str] = None
) -> bool:
    """Insert or update a task in the database.

    Args:
        task: The task data dict
        tenant_id: Optional tenant ID for multi-tenant isolation
    """
    pool = await get_pool()
    if not pool:
        return False

    try:
        # Use provided tenant_id or fall back to task dict
        effective_tenant_id = tenant_id or task.get('tenant_id')
        workspace_id = task.get('workspace_id') or task.get('codebase_id')

        async with pool.acquire() as conn:
            params = (
                task.get('id'),
                workspace_id,
                task.get('title'),
                task.get('prompt'),
                task.get('agent_type', 'build'),
                task.get('status', 'pending'),
                task.get('priority', 0),
                task.get('worker_id'),
                task.get('result'),
                task.get('error'),
                json.dumps(task.get('metadata', {})),
                _parse_timestamp(task.get('created_at')) or datetime.utcnow(),
                _parse_timestamp(task.get('updated_at')) or datetime.utcnow(),
                _parse_timestamp(task.get('started_at')),
                _parse_timestamp(task.get('completed_at')),
                effective_tenant_id,
            )
            try:
                await conn.execute(
                    """
                    INSERT INTO tasks (id, workspace_id, title, prompt, agent_type, status, priority, worker_id, result, error, metadata, created_at, updated_at, started_at, completed_at, tenant_id)
                    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
                    ON CONFLICT (id)
                    DO UPDATE SET
                        status = EXCLUDED.status,
                        worker_id = EXCLUDED.worker_id,
                        result = EXCLUDED.result,
                        error = EXCLUDED.error,
                        updated_at = NOW(),
                        started_at = COALESCE(tasks.started_at, EXCLUDED.started_at),
                        completed_at = EXCLUDED.completed_at,
                        tenant_id = COALESCE(EXCLUDED.tenant_id, tasks.tenant_id)
                """,
                    *params,
                )
            except Exception as e:
                # Backward compatibility: some DBs still use codebase_id.
                if (
                    'workspace_id' in str(e).lower()
                    and 'column' in str(e).lower()
                ):
                    await conn.execute(
                        """
                        INSERT INTO tasks (id, codebase_id, title, prompt, agent_type, status, priority, worker_id, result, error, metadata, created_at, updated_at, started_at, completed_at, tenant_id)
                        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
                        ON CONFLICT (id)
                        DO UPDATE SET
                            status = EXCLUDED.status,
                            worker_id = EXCLUDED.worker_id,
                            result = EXCLUDED.result,
                            error = EXCLUDED.error,
                            updated_at = NOW(),
                            started_at = COALESCE(tasks.started_at, EXCLUDED.started_at),
                            completed_at = EXCLUDED.completed_at,
                            tenant_id = COALESCE(EXCLUDED.tenant_id, tasks.tenant_id)
                    """,
                        *params,
                    )
                else:
                    raise
        return True
    except Exception as e:
        logger.error(f'Failed to upsert task: {e}')
        return False


async def db_get_task(task_id: str) -> Optional[Dict[str, Any]]:
    """Get a task by ID."""
    pool = await get_pool()
    if not pool:
        return None

    try:
        async with pool.acquire() as conn:
            row = await conn.fetchrow(
                'SELECT * FROM tasks WHERE id = $1', task_id
            )
            if row:
                return _row_to_task(row)
        return None
    except Exception as e:
        logger.error(f'Failed to get task: {e}')
        return None


async def db_list_tasks(
    workspace_id: Optional[str] = None,
    codebase_id: Optional[str] = None,
    status: Optional[str] = None,
    worker_id: Optional[str] = None,
    limit: int = 100,
    tenant_id: Optional[str] = None,
    agent_name: Optional[str] = None,
) -> List[Dict[str, Any]]:
    """List tasks with optional filters including tenant isolation."""
    pool = await get_pool()
    if not pool:
        return []

    try:
        # Backward compatibility for legacy callers.
        if not workspace_id and codebase_id:
            workspace_id = codebase_id

        async with pool.acquire() as conn:
            def _build_query(workspace_column: str):
                query = 'SELECT * FROM tasks WHERE 1=1'
                params = []
                param_idx = 1

                if workspace_id:
                    query += f' AND {workspace_column} = ${param_idx}'
                    params.append(workspace_id)
                    param_idx += 1

                if status:
                    query += f' AND status = ${param_idx}'
                    params.append(status)
                    param_idx += 1

                    # Fire-and-forget tasks with active task_runs are managed by
                    # the extended claim path (claim_next_task_run_extended).
                    # Keep them visible when they are unscoped or explicitly
                    # targeted to the polling worker, so a missed SSE delivery
                    # does not strand the task forever.
                    if status == 'pending':
                        ff_visibility = [
                            "dispatch_mode IS NULL OR dispatch_mode != 'fire_and_forget'",
                            'NOT EXISTS ('
                            '  SELECT 1 FROM task_runs tr'
                            '  WHERE tr.task_id = tasks.id'
                            "  AND tr.status IN ('queued', 'running')"
                            ' )',
                            '('
                            "metadata->>'target_worker_id' IS NULL"
                            " OR metadata->>'target_worker_id' = ''"
                            ') AND ('
                            "metadata->>'target_agent_name' IS NULL"
                            " OR metadata->>'target_agent_name' = ''"
                            ')',
                        ]
                        if worker_id:
                            ff_visibility.append(
                                f"metadata->>'target_worker_id' = ${param_idx}"
                            )
                            params.append(worker_id)
                            param_idx += 1
                        if agent_name:
                            ff_visibility.append(
                                'EXISTS ('
                                '  SELECT 1 FROM workers w'
                                "  WHERE w.worker_id = metadata->>'target_worker_id'"
                                f'  AND w.name = ${param_idx}'
                                "  AND w.status = 'active'"
                                ' )'
                            )
                            ff_visibility.append(
                                f"metadata->>'target_agent_name' = ${param_idx}"
                            )
                            params.append(agent_name)
                            param_idx += 1

                        query += (
                            ' AND ('
                            + ' OR '.join(ff_visibility)
                            + ')'
                        )

                        # Exclude tasks targeted at a different agent.
                        # Workers should only see tasks they are eligible to
                        # claim — unscoped tasks (no target_agent_name) are
                        # always visible.  When agent_name is provided, only
                        # show unscoped + matching tasks.  When agent_name is
                        # absent (legacy workers), hide ALL targeted tasks
                        # since they would fail the SSE claim anyway.
                        if agent_name:
                            query += (
                                " AND (metadata->>'target_agent_name' IS NULL"
                                " OR metadata->>'target_agent_name' = ''"
                                f" OR metadata->>'target_agent_name' = ${param_idx}"
                                ')'
                            )
                            params.append(agent_name)
                            param_idx += 1
                        else:
                            query += (
                                " AND (metadata->>'target_agent_name' IS NULL"
                                " OR metadata->>'target_agent_name' = '')"
                            )

                        if worker_id:
                            query += (
                                " AND (metadata->>'target_worker_id' IS NULL"
                                " OR metadata->>'target_worker_id' = ''"
                                f" OR metadata->>'target_worker_id' = ${param_idx}"
                                ')'
                            )
                            params.append(worker_id)
                            param_idx += 1
                        elif agent_name:
                            query += (
                                " AND (metadata->>'target_worker_id' IS NULL"
                                " OR metadata->>'target_worker_id' = ''"
                                ' OR EXISTS ('
                                '  SELECT 1 FROM workers w'
                                "  WHERE w.worker_id = metadata->>'target_worker_id'"
                                f'  AND w.name = ${param_idx}'
                                "  AND w.status = 'active'"
                                ' ))'
                            )
                            params.append(agent_name)
                            param_idx += 1
                        else:
                            query += (
                                " AND (metadata->>'target_worker_id' IS NULL"
                                " OR metadata->>'target_worker_id' = '')"
                            )

                if worker_id and status != 'pending':
                    query += f' AND worker_id = ${param_idx}'
                    params.append(worker_id)
                    param_idx += 1

                if tenant_id:
                    query += f' AND tenant_id = ${param_idx}'
                    params.append(tenant_id)
                    param_idx += 1

                # Pending work is a queue and uses the claim order. Every
                # other listing (dashboard Tasks page, history views) is
                # capped by LIMIT, so it must be strictly newest-first or the
                # highest-priority historical tasks crowd out recent ones.
                order = (
                    task_claim_order()
                    if status == 'pending'
                    else 'created_at DESC'
                )
                query += f' ORDER BY {order} LIMIT ${param_idx}'
                params.append(limit)
                return query, params

            try:
                query, params = _build_query('workspace_id')
                rows = await conn.fetch(query, *params)
            except Exception as e:
                # Backward compatibility: some DBs still use codebase_id.
                if (
                    workspace_id
                    and 'workspace_id' in str(e).lower()
                    and 'column' in str(e).lower()
                ):
                    query, params = _build_query('codebase_id')
                    rows = await conn.fetch(query, *params)
                else:
                    raise

            return [_row_to_task(row) for row in rows]
    except Exception as e:
        logger.error(f'Failed to list tasks: {e}')
        return []


# Ordering used when a worker selects which pending task to claim.
#
# Historically this was `created_at ASC`, so a large backlog meant workers
# always picked the oldest queued item and never reached the issue a user had
# just filed. Newest-first keeps @codetether responsive to current activity;
# set CODETETHER_TASK_CLAIM_ORDER=oldest to restore FIFO drain behaviour.
TASK_CLAIM_ORDER_NEWEST = 'priority DESC, created_at DESC'
TASK_CLAIM_ORDER_OLDEST = 'priority DESC, created_at ASC'


def task_claim_order() -> str:
    """Return the SQL ORDER BY clause used to pick the next pending task.

    Returns:
        `priority DESC, created_at DESC` (newest eligible task first) unless
        `CODETETHER_TASK_CLAIM_ORDER` is set to `oldest`.
    """
    configured = os.environ.get('CODETETHER_TASK_CLAIM_ORDER', 'newest')
    if configured.strip().lower() == 'oldest':
        return TASK_CLAIM_ORDER_OLDEST
    return TASK_CLAIM_ORDER_NEWEST


def _row_to_task(row) -> Dict[str, Any]:
    """Convert a database row to a task dict."""
    metadata = row['metadata']
    if isinstance(metadata, str):
        metadata = json.loads(metadata)
    elif metadata is None:
        metadata = {}

    workspace_id = row.get('workspace_id') or row.get('codebase_id')

    return {
        'id': row['id'],
        'workspace_id': workspace_id,
        # Keep a legacy alias for old API clients.
        'codebase_id': workspace_id,
        'title': row['title'],
        'prompt': row['prompt'],
        'agent_type': row['agent_type'],
        'status': row['status'],
        'priority': row['priority'],
        'worker_id': row['worker_id'],
        'result': row['result'],
        'error': row['error'],
        'metadata': metadata,
        'created_at': row['created_at'].isoformat()
        if row['created_at']
        else None,
        'updated_at': row['updated_at'].isoformat()
        if row['updated_at']
        else None,
        'started_at': row['started_at'].isoformat()
        if row['started_at']
        else None,
        'completed_at': row['completed_at'].isoformat()
        if row['completed_at']
        else None,
    }


# ========================================
# Session Operations
# ========================================


# ========================================
# Session Message Operations
# ========================================


# ========================================
# Health Check
# ========================================


# ========================================
# Tenant Operations (Multi-tenant support)
# ========================================


async def create_tenant(
    realm_name: str, display_name: str, plan: str = 'free'
) -> dict:
    """Create a new tenant.

    Args:
        realm_name: Unique realm identifier (e.g., "acme.codetether.run")
        display_name: Human-readable tenant name
        plan: Subscription plan ('free', 'pro', 'enterprise')

    Returns:
        The created tenant dict
    """
    pool = await get_pool()
    if not pool:
        raise RuntimeError('Database not available')

    tenant_id = str(uuid.uuid4())
    now = datetime.utcnow()

    try:
        async with pool.acquire() as conn:
            await conn.execute(
                """
                INSERT INTO tenants (id, realm_name, display_name, plan, created_at, updated_at)
                VALUES ($1, $2, $3, $4, $5, $6)
            """,
                tenant_id,
                realm_name,
                display_name,
                plan,
                now,
                now,
            )

        return {
            'id': tenant_id,
            'realm_name': realm_name,
            'display_name': display_name,
            'plan': plan,
            'stripe_customer_id': None,
            'stripe_subscription_id': None,
            'created_at': now.isoformat(),
            'updated_at': now.isoformat(),
        }
    except Exception as e:
        logger.error(f'Failed to create tenant: {e}')
        raise


async def get_tenant_by_realm(realm_name: str) -> Optional[dict]:
    """Get a tenant by realm name.

    Args:
        realm_name: The realm identifier (e.g., "acme.codetether.run")

    Returns:
        Tenant dict or None if not found
    """
    pool = await get_pool()
    if not pool:
        return None

    try:
        async with pool.acquire() as conn:
            row = await conn.fetchrow(
                'SELECT * FROM tenants WHERE realm_name = $1', realm_name
            )
            if row:
                return _row_to_tenant(row)
        return None
    except Exception as e:
        logger.error(f'Failed to get tenant by realm: {e}')
        return None


async def get_tenant_by_id(tenant_id: str) -> Optional[dict]:
    """Get a tenant by ID.

    Args:
        tenant_id: The tenant UUID

    Returns:
        Tenant dict or None if not found
    """
    pool = await get_pool()
    if not pool:
        return None

    try:
        async with pool.acquire() as conn:
            row = await conn.fetchrow(
                'SELECT * FROM tenants WHERE id = $1', tenant_id
            )
            if row:
                return _row_to_tenant(row)
        return None
    except Exception as e:
        logger.error(f'Failed to get tenant by id: {e}')
        return None


async def list_tenants(limit: int = 100, offset: int = 0) -> List[dict]:
    """List all tenants with pagination.

    Args:
        limit: Maximum number of tenants to return
        offset: Number of tenants to skip

    Returns:
        List of tenant dicts
    """
    pool = await get_pool()
    if not pool:
        return []

    try:
        async with pool.acquire() as conn:
            rows = await conn.fetch(
                """
                SELECT * FROM tenants
                ORDER BY created_at DESC
                LIMIT $1 OFFSET $2
            """,
                limit,
                offset,
            )
            return [_row_to_tenant(row) for row in rows]
    except Exception as e:
        logger.error(f'Failed to list tenants: {e}')
        return []


async def update_tenant(tenant_id: str, **kwargs) -> dict:
    """Update tenant fields.

    Args:
        tenant_id: The tenant UUID
        **kwargs: Fields to update (realm_name, display_name, plan)

    Returns:
        The updated tenant dict

    Raises:
        ValueError: If tenant not found
    """
    pool = await get_pool()
    if not pool:
        raise RuntimeError('Database not available')

    allowed_fields = {'realm_name', 'display_name', 'plan'}
    updates = []
    params = [tenant_id]
    param_idx = 2

    for field, value in kwargs.items():
        if field in allowed_fields:
            updates.append(f'{field} = ${param_idx}')
            params.append(value)
            param_idx += 1

    if not updates:
        # No valid fields to update, just return current tenant
        tenant = await get_tenant_by_id(tenant_id)
        if not tenant:
            raise ValueError(f'Tenant {tenant_id} not found')
        return tenant

    updates.append('updated_at = NOW()')

    try:
        async with pool.acquire() as conn:
            result = await conn.execute(
                f'UPDATE tenants SET {", ".join(updates)} WHERE id = $1',
                *params,
            )
            if 'UPDATE 0' in result:
                raise ValueError(f'Tenant {tenant_id} not found')

        tenant = await get_tenant_by_id(tenant_id)
        if not tenant:
            raise ValueError(f'Tenant {tenant_id} not found')
        return tenant
    except ValueError:
        raise
    except Exception as e:
        logger.error(f'Failed to update tenant: {e}')
        raise


async def update_tenant_stripe(
    tenant_id: str, customer_id: str, subscription_id: str
) -> dict:
    """Update tenant Stripe billing information.

    Args:
        tenant_id: The tenant UUID
        customer_id: Stripe customer ID
        subscription_id: Stripe subscription ID

    Returns:
        The updated tenant dict

    Raises:
        ValueError: If tenant not found
    """
    pool = await get_pool()
    if not pool:
        raise RuntimeError('Database not available')

    try:
        async with pool.acquire() as conn:
            result = await conn.execute(
                """
                UPDATE tenants
                SET stripe_customer_id = $2,
                    stripe_subscription_id = $3,
                    updated_at = NOW()
                WHERE id = $1
            """,
                tenant_id,
                customer_id,
                subscription_id,
            )
            if 'UPDATE 0' in result:
                raise ValueError(f'Tenant {tenant_id} not found')

        tenant = await get_tenant_by_id(tenant_id)
        if not tenant:
            raise ValueError(f'Tenant {tenant_id} not found')
        return tenant
    except ValueError:
        raise
    except Exception as e:
        logger.error(f'Failed to update tenant Stripe info: {e}')
        raise


def _row_to_tenant(row) -> dict:
    """Convert a database row to a tenant dict."""
    return {
        'id': row['id'],
        'realm_name': row['realm_name'],
        'display_name': row['display_name'],
        'plan': row['plan'],
        'stripe_customer_id': row['stripe_customer_id'],
        'stripe_subscription_id': row['stripe_subscription_id'],
        'created_at': row['created_at'].isoformat()
        if row['created_at']
        else None,
        'updated_at': row['updated_at'].isoformat()
        if row['updated_at']
        else None,
    }


# ========================================
# Row-Level Security (RLS) Support
# ========================================


async def set_tenant_context(conn, tenant_id: str) -> None:
    """Set the tenant context for the current database connection.

    This sets the PostgreSQL session variable 'app.current_tenant_id' which
    is used by RLS policies to filter rows by tenant.

    Args:
        conn: asyncpg connection object
        tenant_id: The tenant UUID to set as context

    Example:
        async with pool.acquire() as conn:
            await set_tenant_context(conn, tenant_id)
            results = await conn.fetch("SELECT * FROM workers")
            await clear_tenant_context(conn)
    """
    if not tenant_id:
        logger.warning('set_tenant_context called with empty tenant_id')
        return

    if not RLS_ENABLED:
        logger.debug(f'RLS disabled, skipping tenant context: {tenant_id}')
        return

    try:
        await conn.execute(
            "SELECT set_config('app.current_tenant_id', $1, false)", tenant_id
        )
        logger.debug(f'Set tenant context: {tenant_id}')
    except Exception as e:
        logger.error(f'Failed to set tenant context: {e}')
        raise


async def clear_tenant_context(conn) -> None:
    """Clear the tenant context for the current database connection.

    This resets the PostgreSQL session variable 'app.current_tenant_id' to NULL,
    which allows access to all rows when RLS policies check for NULL context.

    Args:
        conn: asyncpg connection object
    """
    if not RLS_ENABLED:
        return

    try:
        await conn.execute('RESET app.current_tenant_id')
        logger.debug('Cleared tenant context')
    except Exception as e:
        logger.warning(f'Failed to clear tenant context: {e}')


async def get_tenant_context(conn) -> Optional[str]:
    """Get the current tenant context from the database connection.

    Args:
        conn: asyncpg connection object

    Returns:
        The current tenant ID or None if not set
    """
    if not RLS_ENABLED:
        return None

    try:
        result = await conn.fetchval(
            "SELECT current_setting('app.current_tenant_id', true)"
        )
        return result
    except Exception as e:
        logger.debug(f'Failed to get tenant context: {e}')
        return None


@asynccontextmanager
async def tenant_scope(tenant_id: str):
    """Context manager for tenant-scoped database operations.

    Acquires a connection from the pool, sets the tenant context,
    yields the connection, and ensures the context is cleared afterward.

    This is the recommended way to perform tenant-scoped operations
    when RLS is enabled.

    Args:
        tenant_id: The tenant UUID to scope operations to

    Yields:
        asyncpg connection with tenant context set

    Example:
        async with tenant_scope("tenant-uuid") as conn:
            results = await conn.fetch("SELECT * FROM workers")

    Raises:
        RuntimeError: If database pool is not available
    """
    pool = await get_pool()
    if not pool:
        raise RuntimeError('Database pool not available')

    conn = await pool.acquire()
    try:
        await set_tenant_context(conn, tenant_id)
        yield conn
    finally:
        try:
            await clear_tenant_context(conn)
        finally:
            await pool.release(conn)


@asynccontextmanager
async def admin_scope():
    """Context manager for admin operations that bypass RLS.

    This acquires a connection without setting tenant context, which
    allows access to all rows when RLS policies allow NULL context.

    WARNING: Use sparingly and only for legitimate administrative operations
    like migrations, auditing, or cross-tenant reporting.

    Yields:
        asyncpg connection with admin-level access

    Example:
        async with admin_scope() as conn:
            # Can access all tenants' data
            results = await conn.fetch("SELECT COUNT(*) FROM workers")
    """
    pool = await get_pool()
    if not pool:
        raise RuntimeError('Database pool not available')

    conn = await pool.acquire()
    try:
        # Clear any existing tenant context to use admin bypass
        if RLS_ENABLED:
            await conn.execute('RESET app.current_tenant_id')
        yield conn
    finally:
        await pool.release(conn)


async def db_execute_as_tenant(tenant_id: str, query: str, *args) -> Any:
    """Execute a query with tenant context.

    Convenience function for executing a single query within tenant scope.

    Args:
        tenant_id: The tenant UUID
        query: SQL query to execute
        *args: Query parameters

    Returns:
        Query result
    """
    async with tenant_scope(tenant_id) as conn:
        return await conn.execute(query, *args)


async def db_fetch_as_tenant(tenant_id: str, query: str, *args) -> List[Any]:
    """Fetch rows with tenant context.

    Convenience function for fetching rows within tenant scope.

    Args:
        tenant_id: The tenant UUID
        query: SQL query to execute
        *args: Query parameters

    Returns:
        List of rows
    """
    async with tenant_scope(tenant_id) as conn:
        return await conn.fetch(query, *args)


async def db_fetchrow_as_tenant(
    tenant_id: str, query: str, *args
) -> Optional[Any]:
    """Fetch a single row with tenant context.

    Args:
        tenant_id: The tenant UUID
        query: SQL query to execute
        *args: Query parameters

    Returns:
        Single row or None
    """
    async with tenant_scope(tenant_id) as conn:
        return await conn.fetchrow(query, *args)


async def db_fetchval_as_tenant(
    tenant_id: str, query: str, *args
) -> Optional[Any]:
    """Fetch a single value with tenant context.

    Args:
        tenant_id: The tenant UUID
        query: SQL query to execute
        *args: Query parameters

    Returns:
        Single value or None
    """
    async with tenant_scope(tenant_id) as conn:
        return await conn.fetchval(query, *args)


# ========================================
# RLS Migration Support
# ========================================


async def db_run_migrations(
    migrations_dir: Optional[str] = None,
) -> Dict[str, Any]:
    """Run SQL migration files from the migrations directory.

    Executes all .sql files in the migrations directory that haven't been
    applied yet, tracking them in the schema_migrations table.

    Args:
        migrations_dir: Path to migrations directory (default: a2a_server/migrations)

    Returns:
        Dict with migration results:
            - applied: List of newly applied migrations
            - skipped: List of already applied migrations
            - failed: List of failed migrations with errors
    """
    from pathlib import Path

    if migrations_dir is None:
        migrations_path = Path(__file__).parent / 'migrations'
    else:
        migrations_path = Path(migrations_dir)

    if not migrations_path.exists():
        logger.warning(f'Migrations directory not found: {migrations_path}')
        return {'applied': [], 'skipped': [], 'failed': []}

    pool = await get_pool()
    if not pool:
        raise RuntimeError('Database pool not available')

    results: Dict[str, List[Any]] = {'applied': [], 'skipped': [], 'failed': []}

    async with pool.acquire() as conn:
        # Ensure schema_migrations table exists
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS schema_migrations (
                id SERIAL PRIMARY KEY,
                migration_name TEXT NOT NULL UNIQUE,
                applied_at TIMESTAMPTZ DEFAULT NOW(),
                checksum TEXT
            )
        """)

        # Get already applied migrations
        applied = await conn.fetch(
            'SELECT migration_name FROM schema_migrations'
        )
        applied_set = {row['migration_name'] for row in applied}

        # Get all .sql files sorted by name
        migration_files = sorted(migrations_path.glob('*.sql'))

        for migration_file in migration_files:
            migration_name = migration_file.stem

            if migration_name in applied_set:
                results['skipped'].append(migration_name)
                logger.info(
                    f'Skipping already applied migration: {migration_name}'
                )
                continue

            try:
                logger.info(f'Applying migration: {migration_name}')

                # Read and execute migration
                sql_content = migration_file.read_text()

                # Execute in a transaction
                async with conn.transaction():
                    await conn.execute(sql_content)

                    # Record migration
                    await conn.execute(
                        """
                        INSERT INTO schema_migrations (migration_name, checksum)
                        VALUES ($1, $2)
                        ON CONFLICT (migration_name) DO NOTHING
                        """,
                        migration_name,
                        str(hash(sql_content)),
                    )

                results['applied'].append(migration_name)
                logger.info(f'Successfully applied migration: {migration_name}')

            except Exception as e:
                logger.error(f'Failed to apply migration {migration_name}: {e}')
                results['failed'].append(
                    {'name': migration_name, 'error': str(e)}
                )

    return results


async def db_enable_rls() -> Dict[str, Any]:
    """Enable RLS by running the enable_rls.sql migration.

    This enables Row-Level Security on all tenant-scoped tables:
    - workers
    - workspaces
    - tasks
    - sessions
    - rbac_user_roles

    Returns:
        Dict with migration result
    """
    from pathlib import Path

    migrations_path = Path(__file__).parent / 'migrations'
    enable_rls_file = migrations_path / 'enable_rls.sql'

    if not enable_rls_file.exists():
        return {
            'status': 'error',
            'message': f'RLS migration not found: {enable_rls_file}',
        }

    pool = await get_pool()
    if not pool:
        return {'status': 'error', 'message': 'Database pool not available'}

    try:
        async with pool.acquire() as conn:
            sql_content = enable_rls_file.read_text()
            await conn.execute(sql_content)

        logger.info('RLS enabled successfully')
        return {
            'status': 'success',
            'message': 'RLS enabled on all tenant-scoped tables',
        }
    except Exception as e:
        logger.error(f'Failed to enable RLS: {e}')
        return {'status': 'error', 'message': str(e)}


async def db_disable_rls() -> Dict[str, Any]:
    """Disable RLS by running the disable_rls.sql migration.

    This disables Row-Level Security and removes all policies.

    Returns:
        Dict with migration result
    """
    from pathlib import Path

    migrations_path = Path(__file__).parent / 'migrations'
    disable_rls_file = migrations_path / 'disable_rls.sql'

    if not disable_rls_file.exists():
        return {
            'status': 'error',
            'message': f'RLS rollback not found: {disable_rls_file}',
        }

    pool = await get_pool()
    if not pool:
        return {'status': 'error', 'message': 'Database pool not available'}

    try:
        async with pool.acquire() as conn:
            sql_content = disable_rls_file.read_text()
            await conn.execute(sql_content)

        logger.info('RLS disabled successfully')
        return {
            'status': 'success',
            'message': 'RLS disabled on all tenant-scoped tables',
        }
    except Exception as e:
        logger.error(f'Failed to disable RLS: {e}')
        return {'status': 'error', 'message': str(e)}


async def get_rls_status() -> Dict[str, Any]:
    """Get the current RLS status for all tenant-scoped tables.

    Returns:
        Dict with RLS status for each table and overall configuration
    """
    pool = await get_pool()
    if not pool:
        return {'enabled': False, 'database_available': False, 'tables': {}}

    try:
        async with pool.acquire() as conn:
            # Check RLS status on each table
            rows = await conn.fetch("""
                SELECT
                    schemaname,
                    tablename,
                    rowsecurity as rls_enabled,
                    forcerowsecurity as rls_forced
                FROM pg_tables
                WHERE schemaname = 'public'
                AND tablename IN ('workers', 'workspaces', 'tasks', 'sessions', 'rbac_user_roles')
            """)

            tables = {}
            all_enabled = True

            for row in rows:
                tables[row['tablename']] = {
                    'rls_enabled': row['rls_enabled'],
                    'rls_forced': row['rls_forced'],
                }
                if not row['rls_enabled']:
                    all_enabled = False

            # Check for policies
            policies = await conn.fetch("""
                SELECT tablename, policyname
                FROM pg_policies
                WHERE schemaname = 'public'
                AND tablename IN ('workers', 'workspaces', 'tasks', 'sessions', 'rbac_user_roles')
            """)

            policy_count: Dict[str, int] = {}
            for policy in policies:
                table = policy['tablename']
                if table not in policy_count:
                    policy_count[table] = 0
                policy_count[table] += 1

            for table in tables:
                tables[table]['policy_count'] = policy_count.get(table, 0)

            return {
                'enabled': all_enabled and len(tables) == 5,
                'database_available': True,
                'rls_env_enabled': RLS_ENABLED,
                'strict_mode': RLS_STRICT_MODE,
                'tables': tables,
            }

    except Exception as e:
        logger.error(f'Failed to get RLS status: {e}')
        return {
            'enabled': False,
            'database_available': True,
            'error': str(e),
            'tables': {},
        }


def init_rls_config() -> None:
    """Initialize RLS configuration from environment.

    Call this at application startup to configure RLS settings.
    Updates the module-level RLS_ENABLED and RLS_STRICT_MODE variables.
    """
    global RLS_ENABLED, RLS_STRICT_MODE

    RLS_ENABLED = os.environ.get('RLS_ENABLED', 'false').lower() == 'true'
    RLS_STRICT_MODE = (
        os.environ.get('RLS_STRICT_MODE', 'false').lower() == 'true'
    )

    logger.info(
        f'RLS Configuration: enabled={RLS_ENABLED}, strict={RLS_STRICT_MODE}'
    )
