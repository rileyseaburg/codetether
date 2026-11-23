"""
FinOps REST API.

Provides endpoints for cost analytics, anomaly detection, forecasting,
budget policies, alerts, and optimization recommendations.
"""

import logging
from typing import List, Optional

from fastapi import APIRouter, Depends, HTTPException, Query
from pydantic import BaseModel

from .keycloak_auth import require_auth, UserSession
from .finops import (
    FinOpsService,
    get_finops_service,
)

logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/finops', tags=['finops'])


# ========================================
# Response Models
# ========================================


class CostAnomalyResponse(BaseModel):
    anomaly_type: str
    severity: str
    model: Optional[str] = None
    provider: Optional[str] = None
    description: str
    expected_value: float
    actual_value: float
    deviation_factor: float


class EnforceBudgetResponse(BaseModel):
    allowed: bool
    reason: Optional[str] = None


# ========================================
# Helper
# ========================================


def _get_tenant_id(user: UserSession) -> str:
    tenant_id = getattr(user, 'tenant_id', None)
    if not tenant_id:
        raise HTTPException(status_code=400, detail='No tenant associated')
    return tenant_id


# ========================================
# Anomaly Detection
# ========================================


@router.get('/anomalies', response_model=List[CostAnomalyResponse])
async def detect_anomalies(
    lookback_days: int = Query(default=14, ge=3, le=90),
    user: UserSession = Depends(require_auth),
    finops: FinOpsService = Depends(get_finops_service),
):
    """Detect cost anomalies by comparing today's usage against historical baseline."""
    tenant_id = _get_tenant_id(user)
    anomalies = await finops.detect_anomalies(tenant_id, lookback_days=lookback_days)
    return [
        CostAnomalyResponse(
            anomaly_type=a.anomaly_type,
            severity=a.severity,
            model=a.model,
            provider=a.provider,
            description=a.description,
            expected_value=a.expected_value,
            actual_value=a.actual_value,
            deviation_factor=a.deviation_factor,
        )
        for a in anomalies
    ]


# ========================================
# Budget Policies
# ========================================


@router.post('/policies/evaluate')
async def evaluate_policies(
    user: UserSession = Depends(require_auth),
    finops: FinOpsService = Depends(get_finops_service),
):
    """Evaluate all active budget policies and return any breached ones."""
    tenant_id = _get_tenant_id(user)
    results = await finops.evaluate_policies(tenant_id)
    return {
        'breached_count': len(results),
        'breaches': [
            {
                'policy_id': r.policy_id,
                'policy_name': r.policy_name,
                'level': r.breached_level,
                'current_spend_dollars': r.current_spend_cents / 100,
                'limit_dollars': r.limit_cents / 100,
                'action': r.action,
            }
            for r in results
        ],
    }


# ========================================
# Budget Check (Public for UI)
# ========================================


@router.get('/budget-check', response_model=EnforceBudgetResponse)
async def check_budget(
    user: UserSession = Depends(require_auth),
    finops: FinOpsService = Depends(get_finops_service),
):
    """Check if the tenant's budget allows new AI operations."""
    tenant_id = _get_tenant_id(user)
    allowed, reason = await finops.enforce_budget(tenant_id)
    return EnforceBudgetResponse(allowed=allowed, reason=reason)
