"""Legacy Keycloak role and user administration awaiting native migration."""

import logging
import json
from pathlib import Path
from typing import Any, Dict, List, Optional

from fastapi import APIRouter, Depends, HTTPException, Query
from pydantic import BaseModel

from .database import RLS_ENABLED as DB_RLS_ENABLED, get_tenant_by_realm, tenant_scope
from .keycloak_auth import require_admin, UserSession, KEYCLOAK_REALM
from .policy import (
    OPA_LOCAL_MODE,
    POLICIES_DIR,
    require_permission,
)
from .tenant_service import KeycloakTenantService, KeycloakTenantServiceError

logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/admin', tags=['Admin'])


# ========================================
# Response Models
# ========================================


class RBACRoleCatalogResponse(BaseModel):
    """Role catalog for Keycloak + OPA management."""

    realm_name: str
    opa_roles: List[str]
    keycloak_roles: List[str]
    missing_in_keycloak: List[str]
    metadata: Dict[str, Any]


class RBACSyncRolesResponse(BaseModel):
    """Result of syncing OPA roles to Keycloak realm roles."""

    realm_name: str
    created: List[str]
    existing: List[str]
    failed: Dict[str, str]


class RBACUserSummary(BaseModel):
    """User row in RBAC user management list."""

    id: str
    email: str
    username: str
    first_name: Optional[str] = None
    last_name: Optional[str] = None
    name: Optional[str] = None
    enabled: bool = True
    email_verified: bool = False
    roles: List[str] = []
    opa_roles: List[str] = []
    db_opa_roles: List[str] = []
    db_synced: Optional[bool] = None


class RBACUserListResponse(BaseModel):
    """Response model for RBAC user listing."""

    realm_name: str
    users: List[RBACUserSummary]
    total: int
    limit: int
    offset: int
    metadata: Dict[str, Any]


class RBACUserRoleUpdateRequest(BaseModel):
    """Request model to update OPA-managed Keycloak roles for one user."""

    roles: List[str]
    realm_name: Optional[str] = None
    sync_missing_roles: bool = True


class RBACUserRoleUpdateResponse(BaseModel):
    """Response model for user role updates."""

    realm_name: str
    user_id: str
    assigned: List[str]
    removed: List[str]
    roles: List[str]
    tenant_id: Optional[str] = None
    postgres_synced: bool = False
    metadata: Dict[str, Any]


# ========================================
# Data Fetching Functions
# ========================================


def _policy_data_file() -> Path:
    return POLICIES_DIR / 'data.json'


def _opa_role_names() -> List[str]:
    data = _load_policy_data_or_error()
    roles = data.get('roles', {})
    if not isinstance(roles, dict):
        return []
    return sorted(
        role_name
        for role_name in roles.keys()
        if isinstance(role_name, str) and role_name.strip()
    )


def _resolve_realm_name(
    admin: UserSession, explicit_realm_name: Optional[str] = None
) -> str:
    if explicit_realm_name and explicit_realm_name.strip():
        return explicit_realm_name.strip()
    if admin.realm_name:
        return admin.realm_name
    return KEYCLOAK_REALM


async def _resolve_tenant_id_for_realm(
    admin: UserSession, realm_name: str
) -> Optional[str]:
    if admin.tenant_id and (
        not admin.realm_name or admin.realm_name == realm_name
    ):
        return admin.tenant_id

    tenant = await get_tenant_by_realm(realm_name)
    if tenant and tenant.get('id'):
        return str(tenant['id'])
    return None


async def _fetch_postgres_rbac_roles(
    tenant_id: Optional[str], user_ids: List[str]
) -> Dict[str, List[str]]:
    if not tenant_id or not user_ids:
        return {}

    try:
        async with tenant_scope(tenant_id) as conn:
            rows = await conn.fetch(
                """
                SELECT user_id, roles
                FROM rbac_user_roles
                WHERE tenant_id = $1
                  AND user_id = ANY($2::TEXT[])
                """,
                tenant_id,
                user_ids,
            )
    except Exception as e:
        logger.warning(f'Failed to fetch Postgres RBAC role snapshots: {e}')
        return {}

    role_map: Dict[str, List[str]] = {}
    for row in rows:
        roles = row['roles'] or []
        role_map[str(row['user_id'])] = sorted(
            {
                role.strip()
                for role in roles
                if isinstance(role, str) and role.strip()
            }
        )
    return role_map


async def _upsert_postgres_rbac_roles(
    tenant_id: Optional[str],
    realm_name: str,
    entries: List[Dict[str, Any]],
    updated_by: str,
) -> bool:
    if not tenant_id or not entries:
        return False

    values = []
    for entry in entries:
        roles = entry.get('roles') or []
        normalized_roles = sorted(
            {
                role.strip()
                for role in roles
                if isinstance(role, str) and role.strip()
            }
        )
        values.append(
            (
                tenant_id,
                realm_name,
                str(entry.get('user_id') or ''),
                str(entry.get('email') or ''),
                normalized_roles,
                str(entry.get('source') or 'keycloak_sync'),
                updated_by,
            )
        )

    if not values:
        return False

    try:
        async with tenant_scope(tenant_id) as conn:
            await conn.executemany(
                """
                INSERT INTO rbac_user_roles (
                    tenant_id, realm_name, user_id, email, roles, source, updated_by
                ) VALUES ($1, $2, $3, $4, $5, $6, $7)
                ON CONFLICT (tenant_id, user_id) DO UPDATE SET
                    realm_name = EXCLUDED.realm_name,
                    email = CASE
                        WHEN EXCLUDED.email = '' THEN rbac_user_roles.email
                        ELSE EXCLUDED.email
                    END,
                    roles = EXCLUDED.roles,
                    source = EXCLUDED.source,
                    updated_by = EXCLUDED.updated_by,
                    updated_at = NOW()
                """,
                values,
            )
        return True
    except Exception as e:
        logger.warning(f'Failed to upsert Postgres RBAC role snapshots: {e}')
        return False


def _load_policy_data_or_error() -> Dict[str, Any]:
    policy_file = _policy_data_file()
    if not policy_file.exists():
        raise HTTPException(
            status_code=500,
            detail=f'Policy data file not found: {policy_file}',
        )

    try:
        with open(policy_file, encoding='utf-8') as f:
            data = json.load(f)
    except json.JSONDecodeError as e:
        raise HTTPException(
            status_code=500,
            detail=f'Invalid JSON in policy data file: {e}',
        ) from e
    except OSError as e:
        raise HTTPException(
            status_code=500,
            detail=f'Failed to read policy data file: {e}',
        ) from e

    if not isinstance(data, dict):
        raise HTTPException(
            status_code=500, detail='Policy data file must contain a JSON object'
        )

    roles = data.setdefault('roles', {})
    if not isinstance(roles, dict):
        raise HTTPException(
            status_code=500,
            detail="Policy data file key 'roles' must be an object",
        )

    return data


@router.get('/rbac/roles', response_model=RBACRoleCatalogResponse)
async def get_rbac_roles(
    realm_name: Optional[str] = Query(default=None),
    admin: UserSession = Depends(require_admin),
    _: Dict[str, Any] = Depends(require_permission('admin:manage_users')),
):
    """Get OPA and Keycloak role catalogs for RBAC management."""
    resolved_realm = _resolve_realm_name(admin, realm_name)
    tenant_id = await _resolve_tenant_id_for_realm(admin, resolved_realm)
    opa_roles = _opa_role_names()

    service = KeycloakTenantService()
    try:
        keycloak_roles = await service.get_realm_roles(resolved_realm)
    except KeycloakTenantServiceError as e:
        raise HTTPException(status_code=502, detail=str(e)) from e

    missing_in_keycloak = sorted(
        role_name for role_name in opa_roles if role_name not in keycloak_roles
    )

    return RBACRoleCatalogResponse(
        realm_name=resolved_realm,
        opa_roles=opa_roles,
        keycloak_roles=keycloak_roles,
        missing_in_keycloak=missing_in_keycloak,
        metadata={
            'opa_local_mode': OPA_LOCAL_MODE,
            'opa_role_source': str(_policy_data_file()),
            'tenant_id': tenant_id,
            'postgres_rls_enabled': DB_RLS_ENABLED,
            'postgres_sync_enabled': bool(tenant_id),
            'postgres_table': 'rbac_user_roles',
        },
    )


@router.post('/rbac/roles/sync', response_model=RBACSyncRolesResponse)
async def sync_rbac_roles_to_keycloak(
    realm_name: Optional[str] = Query(default=None),
    admin: UserSession = Depends(require_admin),
    _: Dict[str, Any] = Depends(require_permission('admin:manage_users')),
):
    """Create missing Keycloak realm roles for all OPA RBAC roles."""
    resolved_realm = _resolve_realm_name(admin, realm_name)
    opa_roles = _opa_role_names()
    service = KeycloakTenantService()

    try:
        result = await service.ensure_realm_roles(resolved_realm, opa_roles)
    except KeycloakTenantServiceError as e:
        raise HTTPException(status_code=502, detail=str(e)) from e

    logger.info(
        f"Admin {admin.email} synced OPA roles to Keycloak realm '{resolved_realm}'"
    )
    return RBACSyncRolesResponse(
        realm_name=resolved_realm,
        created=result.get('created', []),
        existing=result.get('existing', []),
        failed=result.get('failed', {}),
    )


@router.get('/rbac/users', response_model=RBACUserListResponse)
async def list_rbac_users(
    realm_name: Optional[str] = Query(default=None),
    search: Optional[str] = Query(default=None),
    limit: int = Query(default=50, ge=1, le=200),
    offset: int = Query(default=0, ge=0),
    admin: UserSession = Depends(require_admin),
    _: Dict[str, Any] = Depends(require_permission('admin:manage_users')),
):
    """List Keycloak users and their OPA-managed role assignments."""
    resolved_realm = _resolve_realm_name(admin, realm_name)
    service = KeycloakTenantService()
    opa_roles = set(_opa_role_names())
    tenant_id = await _resolve_tenant_id_for_realm(admin, resolved_realm)

    try:
        users = await service.list_realm_users(
            resolved_realm, search=search, first=offset, max_results=limit
        )
    except KeycloakTenantServiceError as e:
        raise HTTPException(status_code=502, detail=str(e)) from e

    import asyncio

    user_ids = [str(user.get('id')) for user in users if user.get('id')]
    role_lists = await asyncio.gather(
        *[
            service.get_user_realm_roles(resolved_realm, user_id)
            for user_id in user_ids
        ],
        return_exceptions=True,
    )
    roles_by_user_id: Dict[str, List[str]] = {}
    for idx, role_list in enumerate(role_lists):
        if isinstance(role_list, Exception):
            roles_by_user_id[user_ids[idx]] = []
        else:
            roles_by_user_id[user_ids[idx]] = role_list

    db_roles_by_user_id = await _fetch_postgres_rbac_roles(tenant_id, user_ids)
    snapshots_to_upsert: List[Dict[str, Any]] = []

    rows: List[RBACUserSummary] = []
    for user in users:
        user_id = str(user.get('id') or '')
        user_roles = roles_by_user_id.get(user_id, [])
        opa_user_roles = [role for role in user_roles if role in opa_roles]
        db_opa_roles = [
            role
            for role in db_roles_by_user_id.get(user_id, [])
            if role in opa_roles
        ]
        db_synced: Optional[bool]
        if tenant_id:
            db_synced = sorted(opa_user_roles) == sorted(db_opa_roles)
        else:
            db_synced = None
        first_name = user.get('firstName')
        last_name = user.get('lastName')
        full_name = ' '.join(
            part for part in [first_name, last_name] if isinstance(part, str) and part
        ) or None
        snapshots_to_upsert.append(
            {
                'user_id': user_id,
                'email': str(user.get('email') or ''),
                'roles': opa_user_roles,
                'source': 'keycloak_sync',
            }
        )
        rows.append(
            RBACUserSummary(
                id=user_id,
                email=str(user.get('email') or ''),
                username=str(user.get('username') or ''),
                first_name=first_name,
                last_name=last_name,
                name=full_name,
                enabled=bool(user.get('enabled', True)),
                email_verified=bool(user.get('emailVerified', False)),
                roles=user_roles,
                opa_roles=opa_user_roles,
                db_opa_roles=db_opa_roles,
                db_synced=db_synced,
            )
        )

    postgres_synced = await _upsert_postgres_rbac_roles(
        tenant_id=tenant_id,
        realm_name=resolved_realm,
        entries=snapshots_to_upsert,
        updated_by=admin.email,
    )

    return RBACUserListResponse(
        realm_name=resolved_realm,
        users=rows,
        total=len(rows),
        limit=limit,
        offset=offset,
        metadata={
            'opa_roles': sorted(opa_roles),
            'tenant_id': tenant_id,
            'postgres_rls_enabled': DB_RLS_ENABLED,
            'postgres_sync_enabled': bool(tenant_id),
            'postgres_synced': postgres_synced,
            'postgres_table': 'rbac_user_roles',
        },
    )


@router.put('/rbac/users/{user_id}/roles', response_model=RBACUserRoleUpdateResponse)
async def update_rbac_user_roles(
    user_id: str,
    request: RBACUserRoleUpdateRequest,
    admin: UserSession = Depends(require_admin),
    _: Dict[str, Any] = Depends(require_permission('admin:manage_users')),
):
    """
    Update OPA-managed Keycloak realm roles for one user.

    This endpoint only manages roles that exist in OPA data.json.
    """
    resolved_realm = _resolve_realm_name(admin, request.realm_name)
    tenant_id = await _resolve_tenant_id_for_realm(admin, resolved_realm)
    opa_roles = set(_opa_role_names())
    requested_roles = sorted(
        {
            role.strip()
            for role in request.roles
            if isinstance(role, str) and role.strip()
        }
    )

    invalid_roles = [role for role in requested_roles if role not in opa_roles]
    if invalid_roles:
        raise HTTPException(
            status_code=400,
            detail=f"Requested roles are not defined in OPA policy: {', '.join(invalid_roles)}",
        )

    service = KeycloakTenantService()

    if request.sync_missing_roles:
        try:
            await service.ensure_realm_roles(resolved_realm, list(opa_roles))
        except KeycloakTenantServiceError as e:
            raise HTTPException(status_code=502, detail=str(e)) from e

    try:
        result = await service.set_user_realm_roles(
            realm_name=resolved_realm,
            user_id=user_id,
            role_names=requested_roles,
            managed_roles=list(opa_roles),
        )
    except KeycloakTenantServiceError as e:
        raise HTTPException(status_code=502, detail=str(e)) from e

    logger.info(
        f"Admin {admin.email} updated roles for user {user_id} in realm '{resolved_realm}': {requested_roles}"
    )

    current_opa_roles = [
        role for role in result.get('current', []) if role in opa_roles
    ]
    postgres_synced = await _upsert_postgres_rbac_roles(
        tenant_id=tenant_id,
        realm_name=resolved_realm,
        entries=[
            {
                'user_id': user_id,
                'email': '',
                'roles': current_opa_roles,
                'source': 'admin_update',
            }
        ],
        updated_by=admin.email,
    )

    return RBACUserRoleUpdateResponse(
        realm_name=resolved_realm,
        user_id=user_id,
        assigned=result.get('assigned', []),
        removed=result.get('removed', []),
        roles=result.get('current', []),
        tenant_id=tenant_id,
        postgres_synced=postgres_synced,
        metadata={
            'opa_managed_roles': sorted(opa_roles),
            'postgres_rls_enabled': DB_RLS_ENABLED,
            'postgres_sync_enabled': bool(tenant_id),
            'postgres_table': 'rbac_user_roles',
        },
    )
