"""Legacy cronjob deletion while native cluster cleanup is being migrated."""
from typing import Any, Dict

from fastapi import APIRouter, Depends, HTTPException

from . import database as db
from .user_auth import require_user
from .knative_cron import (
    delete_cronjob_resource,
    get_cron_driver,
    is_knative_cron_available,
    is_knative_cron_requested,
)

router = APIRouter(prefix='/v1/cronjobs', tags=['cronjobs'])


def _active_cron_driver(*, strict: bool) -> str:
    """Resolve active cron execution backend."""
    driver = get_cron_driver()
    if driver == 'disabled' and strict:
        raise HTTPException(
            status_code=503, detail='Cron scheduler is disabled'
        )
    if driver == 'knative' and strict:
        if not is_knative_cron_requested() or not is_knative_cron_available():
            raise HTTPException(
                status_code=503,
                detail='Knative cron driver requested but unavailable',
            )
    if driver in ('disabled', 'knative'):
        return driver
    return 'app'


@router.delete('/{job_id}')
async def delete_cronjob(
    job_id: str,
    current_user: Dict[str, Any] = Depends(require_user),
):
    """Delete a cronjob."""
    driver = _active_cron_driver(strict=True)
    pool = await db.get_pool()
    if not pool:
        raise HTTPException(status_code=500, detail='Database not available')

    async with pool.acquire() as conn:
        async with conn.transaction():
            row = await conn.fetchrow(
                'SELECT * FROM cronjobs WHERE id = $1 AND tenant_id = $2',
                job_id,
                current_user.get('tenant_id'),
            )
            if not row:
                raise HTTPException(status_code=404, detail='Cronjob not found')

            row_dict = dict(row)
            if driver == 'knative':
                await delete_cronjob_resource(
                    job_id=row_dict['id'],
                    tenant_id=row_dict.get('tenant_id'),
                )

            await conn.execute(
                'DELETE FROM cronjobs WHERE id = $1 AND tenant_id = $2',
                job_id,
                current_user.get('tenant_id'),
            )

            return {'success': True, 'message': 'Cronjob deleted'}
