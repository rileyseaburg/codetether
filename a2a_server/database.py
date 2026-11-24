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
_schema_lock = asyncio.Lock()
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

        if not _initialized:
            await db_run_migrations()

        try:
            import asyncpg

            _pool = await asyncpg.create_pool(
                DATABASE_URL,
                min_size=1,
                max_size=10,
                command_timeout=30,
            )
            logger.info(f'✓ PostgreSQL connection pool created')

            return _pool
        except ImportError:
            logger.warning(
                'asyncpg not installed, PostgreSQL persistence disabled'
            )
            return None
        except Exception as e:
            logger.error(f'Failed to create PostgreSQL pool: {e}')
            return None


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
    """Apply the bundled Rust schema plan; never hold a database lock in Python."""
    global _initialized
    if migrations_dir is not None:
        raise ValueError('Custom migration directories are not supported by the native runner')
    from .native_migrations import run

    async with _schema_lock:
        report = await run(DATABASE_URL)
        _initialized = True
        return report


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
