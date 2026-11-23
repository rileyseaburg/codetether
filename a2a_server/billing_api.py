"""
Billing REST API for A2A Server.

Provides endpoints for subscription billing, customer management, and usage tracking:
- Customer setup has moved to rust-api
- Checkout and portal sessions have moved to rust-api
- Manage subscriptions (view, cancel, change)
- Usage and invoice reads have moved to rust-api
"""

import logging
from datetime import datetime
from typing import Optional

from fastapi import APIRouter, Depends, HTTPException
from pydantic import BaseModel, Field

from .billing_service import (
    BillingService,
    BillingServiceError,
    PlanNotFoundError,
    SubscriptionNotFoundError,
    PLANS,
    get_billing_service,
)
from .database import (
    get_tenant_by_id,
    update_tenant_stripe,
)
from .keycloak_auth import require_auth, UserSession

logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/billing', tags=['billing'])


# ========================================
# Request/Response Models
# ========================================


class SubscriptionResponse(BaseModel):
    """Response model for subscription details."""

    plan: str = Field(..., description='Current plan name')
    status: str = Field(
        ...,
        description='Subscription status (active, canceled, past_due, etc.)',
    )
    current_period_end: Optional[datetime] = Field(
        None, description='End of current billing period'
    )
    cancel_at_period_end: bool = Field(
        ..., description='Whether subscription will cancel at period end'
    )


class CancelSubscriptionRequest(BaseModel):
    """Request model for subscription cancellation."""

    at_period_end: bool = Field(
        default=True,
        description='If True, cancel at end of billing period. If False, cancel immediately.',
    )


class ChangeSubscriptionRequest(BaseModel):
    """Request model for subscription plan change."""

    new_plan: str = Field(
        ..., description='New plan to switch to (free, pro, enterprise)'
    )


# ========================================
# Endpoints
# ========================================


@router.post('/subscription/cancel', response_model=SubscriptionResponse)
async def cancel_subscription(
    request: CancelSubscriptionRequest,
    user: UserSession = Depends(require_auth),
    billing: BillingService = Depends(get_billing_service),
):
    """
    Cancel the current subscription.
    """
    tenant_id = getattr(user, 'tenant_id', None)
    if not tenant_id:
        raise HTTPException(
            status_code=400, detail='No tenant associated with this user'
        )

    tenant = await get_tenant_by_id(tenant_id)
    if not tenant:
        raise HTTPException(status_code=404, detail='Tenant not found')

    subscription_id = tenant.get('stripe_subscription_id')
    if not subscription_id:
        raise HTTPException(
            status_code=400, detail='No active subscription to cancel'
        )

    try:
        sub = await billing.cancel_subscription(
            subscription_id=subscription_id,
            at_period_end=request.at_period_end,
        )

        current_period_end = sub.get('current_period_end')
        if current_period_end and isinstance(current_period_end, int):
            current_period_end = datetime.fromtimestamp(current_period_end)

        # Determine plan from price ID
        plan = tenant.get('plan', 'free')
        if sub.get('items'):
            price_id = sub['items'][0].get('price_id')
            for plan_name, plan_data in PLANS.items():
                if plan_data.get('price_id') == price_id:
                    plan = plan_name
                    break

        logger.info(
            f'Subscription {subscription_id} cancelled for tenant {tenant_id}'
        )

        return SubscriptionResponse(
            plan=plan,
            status=sub.get('status', 'canceled'),
            current_period_end=current_period_end,
            cancel_at_period_end=sub.get('cancel_at_period_end', True),
        )
    except SubscriptionNotFoundError:
        raise HTTPException(status_code=404, detail='Subscription not found')
    except BillingServiceError as e:
        logger.error(f'Failed to cancel subscription: {e}')
        raise HTTPException(status_code=500, detail=str(e))


@router.post('/subscription/change', response_model=SubscriptionResponse)
async def change_subscription(
    request: ChangeSubscriptionRequest,
    user: UserSession = Depends(require_auth),
    billing: BillingService = Depends(get_billing_service),
):
    """
    Change the subscription to a new plan.
    """
    tenant_id = getattr(user, 'tenant_id', None)
    if not tenant_id:
        raise HTTPException(
            status_code=400, detail='No tenant associated with this user'
        )

    tenant = await get_tenant_by_id(tenant_id)
    if not tenant:
        raise HTTPException(status_code=404, detail='Tenant not found')

    subscription_id = tenant.get('stripe_subscription_id')
    if not subscription_id:
        raise HTTPException(
            status_code=400,
            detail='No active subscription. Use /v1/billing/checkout to subscribe.',
        )

    # Get new plan price ID
    try:
        plan = billing.get_plan(request.new_plan)
        new_price_id = plan.get('price_id')
        if not new_price_id:
            raise HTTPException(
                status_code=400,
                detail=f'Plan {request.new_plan} is not available for purchase',
            )
    except PlanNotFoundError:
        raise HTTPException(
            status_code=400, detail=f'Unknown plan: {request.new_plan}'
        )

    try:
        sub = await billing.update_subscription(
            subscription_id=subscription_id,
            new_price_id=new_price_id,
        )

        current_period_end = sub.get('current_period_end')
        if current_period_end and isinstance(current_period_end, int):
            current_period_end = datetime.fromtimestamp(current_period_end)

        logger.info(
            f'Subscription {subscription_id} changed to {request.new_plan} '
            f'for tenant {tenant_id}'
        )

        return SubscriptionResponse(
            plan=request.new_plan,
            status=sub.get('status', 'active'),
            current_period_end=current_period_end,
            cancel_at_period_end=sub.get('cancel_at_period_end', False),
        )
    except SubscriptionNotFoundError:
        raise HTTPException(status_code=404, detail='Subscription not found')
    except BillingServiceError as e:
        logger.error(f'Failed to change subscription: {e}')
        raise HTTPException(status_code=500, detail=str(e))
