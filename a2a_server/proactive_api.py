"""
Remaining Python proactive endpoints: marketing integrations.
Rule, health-check, loop, and decision-history endpoints run in native Rust.

Provides marketing integration endpoints during the migration.
"""

import logging

from fastapi import APIRouter


logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/proactive', tags=['proactive'])


# ============================================================================
# Marketing Automation Status
# ============================================================================


@router.get('/marketing/status')
async def get_marketing_status():
    """Get marketing automation status and last performance report."""
    try:
        from .marketing_automation import get_marketing_automation
        service = get_marketing_automation()
        if not service:
            return {'running': False, 'enabled': False, 'last_report': None}

        return {
            **service.get_health(),
            'last_report': service.get_last_report(),
        }
    except Exception:
        return {'running': False, 'enabled': False, 'last_report': None}


# ============================================================================
# Orchestrator Endpoints
# ============================================================================


@router.get('/orchestrator/status')
async def get_orchestrator_status():
    """Get marketing orchestrator status."""
    try:
        from .marketing_orchestrator import get_orchestrator
        orch = get_orchestrator()
        if not orch:
            return {'running': False, 'enabled': False}
        return orch.get_health()
    except Exception:
        return {'running': False, 'enabled': False}
