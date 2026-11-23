"""
Remaining Python proactive endpoints: status and marketing integrations.
Rule, health-check, loop, and decision-history endpoints run in native Rust.

Provides status and marketing integration endpoints during the migration.
"""

import logging
from typing import Any, Dict, Optional

from fastapi import APIRouter, HTTPException, Query

from . import database as db

logger = logging.getLogger(__name__)

router = APIRouter(prefix='/v1/proactive', tags=['proactive'])


# ============================================================================
# Status / Dashboard
# ============================================================================


@router.get('/status')
async def get_proactive_status():
    """Get overall proactive layer status: rule engine, health monitor, perpetual loops."""
    result: Dict[str, Any] = {}

    try:
        from .rule_engine import get_rule_engine
        engine = get_rule_engine()
        result['rule_engine'] = engine.get_health() if engine else {'running': False}
    except Exception:
        result['rule_engine'] = {'running': False}

    try:
        from .health_monitor import get_health_monitor
        monitor = get_health_monitor()
        result['health_monitor'] = monitor.get_health() if monitor else {'running': False}
    except Exception:
        result['health_monitor'] = {'running': False}

    # Perpetual loops status (Phase 3)
    try:
        from .perpetual_loop import get_perpetual_manager
        manager = get_perpetual_manager()
        result['perpetual_loops'] = manager.get_health() if manager else {'running': False}
    except Exception:
        result['perpetual_loops'] = {'running': False}

    # Marketing automation status
    try:
        from .marketing_automation import get_marketing_automation
        marketing = get_marketing_automation()
        result['marketing_automation'] = marketing.get_health() if marketing else {'running': False}
    except Exception:
        result['marketing_automation'] = {'running': False}

    # Conversion tracker status
    try:
        from .conversion_tracker import get_conversion_tracker
        tracker = get_conversion_tracker()
        result['conversion_tracker'] = tracker.get_health() if tracker else {'running': False}
    except Exception:
        result['conversion_tracker'] = {'running': False}

    # Marketing orchestrator status
    try:
        from .marketing_orchestrator import get_orchestrator
        orch = get_orchestrator()
        result['marketing_orchestrator'] = orch.get_health() if orch else {'running': False}
    except Exception:
        result['marketing_orchestrator'] = {'running': False}

    # Summary counts
    try:
        pool = await db.get_pool()
        if pool:
            async with pool.acquire() as conn:
                result['counts'] = {
                    'active_rules': await conn.fetchval(
                        'SELECT count(*) FROM agent_rules WHERE enabled = true'
                    ),
                    'active_health_checks': await conn.fetchval(
                        'SELECT count(*) FROM health_checks WHERE enabled = true'
                    ),
                    'rule_triggers_today': await conn.fetchval(
                        """SELECT count(*) FROM agent_rule_runs
                           WHERE started_at >= CURRENT_DATE
                             AND status = 'task_created'"""
                    ),
                    'failed_health_checks': await conn.fetchval(
                        "SELECT count(*) FROM health_checks WHERE last_status = 'failed'"
                    ),
                    'running_loops': await conn.fetchval(
                        "SELECT count(*) FROM perpetual_loops WHERE status = 'running'"
                    ),
                    'loop_iterations_today': await conn.fetchval(
                        "SELECT count(*) FROM perpetual_loop_iterations WHERE started_at >= CURRENT_DATE"
                    ),
                    'marketing_decisions_today': await conn.fetchval(
                        """SELECT count(*) FROM autonomous_decisions
                           WHERE source IN ('marketing_automation', 'marketing_orchestrator')
                             AND created_at >= CURRENT_DATE"""
                    ),
                }
    except Exception:
        result['counts'] = {}

    return result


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


@router.get('/marketing/decisions')
async def list_marketing_decisions(
    limit: int = Query(50, ge=1, le=200),
    offset: int = Query(0, ge=0),
):
    """List marketing automation decisions from the audit trail."""
    pool = await db.get_pool()
    if not pool:
        raise HTTPException(503, 'Database not available')

    async with pool.acquire() as conn:
        rows = await conn.fetch(
            """SELECT * FROM autonomous_decisions
               WHERE source IN ('marketing_automation', 'marketing_orchestrator', 'marketing_loop')
               ORDER BY created_at DESC LIMIT $1 OFFSET $2""",
            limit, offset,
        )

    return [dict(r) for r in rows]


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


@router.get('/conversions/funnel-state')
async def get_funnel_state():
    """Get the latest FunnelBrain state snapshot."""
    try:
        from .conversion_tracker import get_conversion_tracker
        tracker = get_conversion_tracker()
        if not tracker:
            raise HTTPException(503, 'Conversion tracker not running')
        state = await tracker.restore_funnel_state()
        if not state:
            return {'snapshot': None, 'message': 'No snapshots available'}
        return {'snapshot': state}
    except HTTPException:
        raise
    except Exception:
        raise HTTPException(500, 'Failed to retrieve funnel state')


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
