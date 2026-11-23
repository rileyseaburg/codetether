"""Legacy Keycloak role and user administration awaiting native migration."""

import logging
import json
from pathlib import Path
from typing import Any, Dict, List, Optional

from fastapi import APIRouter, Depends, HTTPException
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
