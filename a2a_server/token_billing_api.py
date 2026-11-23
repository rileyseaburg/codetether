"""
Token Billing REST API.

Provides endpoints for token usage visibility, budget management,
and model pricing administration.
"""

import logging
from typing import Optional

from fastapi import APIRouter, Depends, HTTPException
from pydantic import BaseModel, Field

from .keycloak_auth import require_auth, UserSession
from .token_billing import (
    TokenBillingService,
    get_token_billing_service,
    MICRO_CENTS_PER_DOLLAR,
)

logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/token-billing', tags=['token-billing'])


# ========================================
# Response Models
# ========================================


class BudgetCheckResponse(BaseModel):
    allowed: bool
    reason: str
    balance_dollars: float
    monthly_spend_dollars: float
    monthly_limit_dollars: Optional[float]
    billing_model: str


class AddCreditsRequest(BaseModel):
    amount_cents: int = Field(..., ge=100, description='Amount in cents to add (min $1.00)')


class AddCreditsResponse(BaseModel):
    new_balance_dollars: float


# ========================================
# Usage Endpoints
# ========================================


@router.get('/budget', response_model=BudgetCheckResponse)
async def check_budget(
    user: UserSession = Depends(require_auth),
    billing: TokenBillingService = Depends(get_token_billing_service),
):
    """Check current budget status for the tenant."""
    tenant_id = getattr(user, 'tenant_id', None)
    if not tenant_id:
        raise HTTPException(status_code=400, detail='No tenant associated')

    check = await billing.check_budget(tenant_id)
    return BudgetCheckResponse(
        allowed=check.allowed,
        reason=check.reason,
        balance_dollars=check.balance_micro_cents / MICRO_CENTS_PER_DOLLAR,
        monthly_spend_dollars=check.monthly_spend_dollars,
        monthly_limit_dollars=(check.monthly_limit_cents / 100) if check.monthly_limit_cents else None,
        billing_model=check.billing_model,
    )


# ========================================
# Credit & Config Endpoints
# ========================================


@router.post('/credits', response_model=AddCreditsResponse)
async def add_credits(
    request: AddCreditsRequest,
    user: UserSession = Depends(require_auth),
    billing: TokenBillingService = Depends(get_token_billing_service),
):
    """Add prepaid credits to the tenant's token balance."""
    tenant_id = getattr(user, 'tenant_id', None)
    if not tenant_id:
        raise HTTPException(status_code=400, detail='No tenant associated')

    new_balance = await billing.add_credits(tenant_id, request.amount_cents)
    if new_balance is None:
        raise HTTPException(status_code=500, detail='Failed to add credits')

    return AddCreditsResponse(new_balance_dollars=new_balance / MICRO_CENTS_PER_DOLLAR)
