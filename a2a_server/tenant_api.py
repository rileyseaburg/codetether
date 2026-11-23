"""
Tenant Management REST API for A2A Server.

Remaining legacy endpoints for tenant management and administration:
- Tenant details retrieval
- Admin management of tenants
- Super-admin listing of all tenants
"""

import logging
from typing import List, Optional

from fastapi import APIRouter, Depends, HTTPException, Query
from pydantic import BaseModel, Field

from .database import (
    get_tenant_by_id,
    list_tenants,
    update_tenant,
)
from .keycloak_auth import require_admin, require_auth, UserSession

logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/tenants', tags=['tenants'])


# ========================================
# Request/Response Models
# ========================================


class TenantResponse(BaseModel):
    """Response model for tenant details."""

    id: str
    realm_name: str
    display_name: Optional[str]
    plan: str
    stripe_customer_id: Optional[str]
    stripe_subscription_id: Optional[str]
    created_at: Optional[str]
    updated_at: Optional[str]


class TenantUpdateRequest(BaseModel):
    """Request model for tenant updates."""

    display_name: Optional[str] = Field(
        default=None, description='Human-readable tenant name'
    )
    plan: Optional[str] = Field(
        default=None, description='Subscription plan (free, pro, enterprise)'
    )


class TenantListResponse(BaseModel):
    """Response model for tenant listing."""

    tenants: List[TenantResponse]
    total: int
    limit: int
    offset: int


# Signup and current-tenant lookup are served exclusively by the Rust API.
# See tenant_signup_http.rs, signup_runtime.rs, and tenant_http.rs in
# rust-api/src/postgres/.


@router.get('/{tenant_id}', response_model=TenantResponse)
async def get_tenant(
    tenant_id: str,
    user: UserSession = Depends(require_admin),
):
    """
    Get tenant details by ID.

    Requires admin role.
    """
    tenant = await get_tenant_by_id(tenant_id)

    if not tenant:
        raise HTTPException(
            status_code=404,
            detail=f'Tenant {tenant_id} not found',
        )

    return TenantResponse(**tenant)


@router.patch('/{tenant_id}', response_model=TenantResponse)
async def update_tenant_details(
    tenant_id: str,
    request: TenantUpdateRequest,
    user: UserSession = Depends(require_admin),
):
    """
    Update tenant details.

    Requires admin role. Only display_name and plan can be updated.
    """
    # Check if tenant exists
    existing = await get_tenant_by_id(tenant_id)
    if not existing:
        raise HTTPException(
            status_code=404,
            detail=f'Tenant {tenant_id} not found',
        )

    # Build update kwargs (only include non-None values)
    update_kwargs = {}
    if request.display_name is not None:
        update_kwargs['display_name'] = request.display_name
    if request.plan is not None:
        update_kwargs['plan'] = request.plan

    if not update_kwargs:
        # Nothing to update, return current tenant
        return TenantResponse(**existing)

    try:
        updated_tenant = await update_tenant(tenant_id, **update_kwargs)
        logger.info(f'Tenant {tenant_id} updated: {update_kwargs}')
        return TenantResponse(**updated_tenant)
    except ValueError as e:
        raise HTTPException(status_code=404, detail=str(e))
    except Exception as e:
        logger.error(f'Failed to update tenant {tenant_id}: {e}')
        raise HTTPException(
            status_code=500,
            detail=f'Failed to update tenant: {str(e)}',
        )


@router.get('', response_model=TenantListResponse)
async def list_all_tenants(
    limit: int = Query(
        default=100, ge=1, le=1000, description='Maximum results'
    ),
    offset: int = Query(default=0, ge=0, description='Results offset'),
    user: UserSession = Depends(require_auth),
):
    """
    List all tenants.

    Requires super-admin role (user must have 'super-admin' in their roles).
    """
    # Check for super-admin role
    if 'super-admin' not in user.roles:
        raise HTTPException(
            status_code=403,
            detail='Super-admin access required to list all tenants',
        )

    tenants = await list_tenants(limit=limit, offset=offset)

    return TenantListResponse(
        tenants=[TenantResponse(**t) for t in tenants],
        total=len(
            tenants
        ),  # Note: This is approximate; full count would require additional query
        limit=limit,
        offset=offset,
    )
