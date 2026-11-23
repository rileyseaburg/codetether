"""
Remaining Python proactive endpoints: marketing integrations.
Rule, health-check, loop, and decision-history endpoints run in native Rust.

Provides marketing integration endpoints during the migration.
"""

import logging

from fastapi import APIRouter, HTTPException, Query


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
# Conversion Tracking Status
# ============================================================================


@router.get('/conversions/stats')
async def get_conversion_stats(
    days: int = Query(30, ge=1, le=365),
):
    """Get conversion tracking statistics."""
    try:
        from .conversion_tracker import get_conversion_tracker
        tracker = get_conversion_tracker()
        if not tracker:
            return {'enabled': False, 'stats': {}}
        stats = await tracker.get_conversion_stats(days=days)
        return {
            'enabled': True,
            **tracker.get_health(),
            'stats': stats,
        }
    except Exception:
        return {'enabled': False, 'stats': {}}


@router.post('/conversions/retry')
async def retry_failed_conversions():
    """Retry forwarding for conversion events that failed to reach marketing-site."""
    try:
        from .conversion_tracker import get_conversion_tracker
        tracker = get_conversion_tracker()
        if not tracker:
            raise HTTPException(503, 'Conversion tracker not running')
        retried = await tracker.retry_failed_forwards()
        return {'retried': retried}
    except HTTPException:
        raise
    except Exception:
        raise HTTPException(500, 'Retry failed')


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


@router.post('/orchestrator/run/{playbook_name}')
async def run_playbook(playbook_name: str):
    """Manually trigger a marketing orchestration playbook."""
    from .marketing_orchestrator import get_orchestrator, PLAYBOOKS
    orch = get_orchestrator()
    if not orch:
        raise HTTPException(503, 'Orchestrator not running')
    if playbook_name not in PLAYBOOKS:
        raise HTTPException(404, f'Unknown playbook: {playbook_name}')

    result = await orch.run_playbook(playbook_name, trigger_data={'source': 'manual'})
    return result.to_dict()


@router.get('/orchestrator/playbooks')
async def list_playbooks():
    """List available orchestration playbooks."""
    from .marketing_orchestrator import PLAYBOOKS
    return {
        name: [
            {'name': s.name, 'description': s.description, 'action': s.action, 'condition': s.condition}
            for s in steps
        ]
        for name, steps in PLAYBOOKS.items()
    }
