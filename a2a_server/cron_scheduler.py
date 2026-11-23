"""Legacy Knative cron reconciliation.

App-mode polling and dispatch live in the Rust API. Configure
CRON_DRIVER=app, CODETETHER_CRONJOB_WORKSPACES and
CODETETHER_SERVICE_TOKEN_FILE there. This module remains only until
Knative reconciliation has migrated.
"""

import asyncio
import logging
import os
from dataclasses import dataclass, field
from datetime import datetime
from typing import Any, Dict, List, Optional

from .knative_cron import (
    get_cron_driver,
    is_knative_cron_available,
    reconcile_all_cronjob_resources,
)

logger = logging.getLogger(__name__)

# Configuration from environment
SCHEDULER_ENABLED = (
    os.environ.get('CRON_SCHEDULER_ENABLED', 'true').lower() == 'true'
)
CHECK_INTERVAL_SECONDS = int(
    os.environ.get('CRON_CHECK_INTERVAL_SECONDS', '60')
)


@dataclass
class SchedulerStats:
    """Statistics from a scheduler run."""

    checked_at: datetime = field(default_factory=datetime.utcnow)
    jobs_checked: int = 0
    jobs_triggered: int = 0
    jobs_failed: int = 0
    errors: List[str] = field(default_factory=list)

    def to_dict(self) -> Dict[str, Any]:
        return {
            'checked_at': self.checked_at.isoformat(),
            'jobs_checked': self.jobs_checked,
            'jobs_triggered': self.jobs_triggered,
            'jobs_failed': self.jobs_failed,
            'errors': self.errors,
        }


class CronScheduler:
    """
    Background service that schedules and triggers cronjobs.

    Checks for jobs where next_run_at <= NOW() and triggers them.
    """

    def __init__(
        self,
        check_interval: int = CHECK_INTERVAL_SECONDS,
    ):
        self.check_interval = check_interval
        self._running = False
        self._task: Optional[asyncio.Task] = None
        self._last_stats: Optional[SchedulerStats] = None

    async def start(self) -> None:
        """Start the background scheduler loop."""
        driver = get_cron_driver()
        if driver == 'disabled':
            logger.info('Cron scheduler disabled via CRON_DRIVER=disabled')
            return

        if driver == 'app':
            logger.info('App cron scheduling has moved to the Rust API')
            return

        if driver == 'knative' and not is_knative_cron_available():
            logger.error(
                'Cron scheduler requested Knative mode but it is unavailable'
            )
            return

        if self._running:
            logger.warning('Cron scheduler already running')
            return

        self._running = True
        self._task = asyncio.create_task(self._scheduler_loop())
        logger.info(
            'Cron scheduler started (driver=%s interval=%ss)',
            driver,
            self.check_interval,
        )

    async def stop(self) -> None:
        """Stop the background scheduler loop."""
        self._running = False
        if self._task:
            self._task.cancel()
            try:
                await self._task
            except asyncio.CancelledError:
                pass
            self._task = None
        logger.info('Cron scheduler stopped')

    async def _scheduler_loop(self) -> None:
        """Main loop that periodically checks for due jobs."""
        # Wait a bit before first run to let server fully start
        await asyncio.sleep(10)

        while self._running:
            try:
                stats = await self.check_and_trigger_jobs()
                self._last_stats = stats

                if stats.jobs_triggered > 0:
                    logger.info(
                        f'Cron scheduler: triggered={stats.jobs_triggered}, failed={stats.jobs_failed}'
                    )

            except Exception as e:
                logger.error(f'Cron scheduler error: {e}', exc_info=True)

            await asyncio.sleep(self.check_interval)

    async def check_and_trigger_jobs(self) -> SchedulerStats:
        """
        Check for and trigger due cronjobs.

        Returns statistics about the check operation.
        """
        stats = SchedulerStats()
        driver = get_cron_driver()

        if driver == 'disabled':
            stats.errors.append('Cron scheduler disabled')
            return stats

        if driver == 'knative':
            if not is_knative_cron_available():
                stats.errors.append('Knative cron driver unavailable')
                return stats
            try:
                sync = await reconcile_all_cronjob_resources()
                stats.jobs_checked = sync.checked
                stats.jobs_triggered = sync.reconciled
                stats.jobs_failed = sync.failed
                stats.errors.extend(sync.errors)
                return stats
            except Exception as e:
                stats.errors.append(f'Knative reconcile failed: {e}')
                logger.error(
                    'Cron scheduler Knative reconcile failed: %s',
                    e,
                    exc_info=True,
                )
                return stats

        stats.errors.append('App cron scheduling has moved to the Rust API')
        return stats

    def get_stats(self) -> Optional[Dict[str, Any]]:
        """Get the last scheduler run statistics."""
        if self._last_stats:
            return self._last_stats.to_dict()
        return None

    def get_health(self) -> Dict[str, Any]:
        """Get scheduler health status."""
        return {
            'running': self._running,
            'enabled': SCHEDULER_ENABLED,
            'check_interval_seconds': self.check_interval,
            'last_run': self._last_stats.to_dict()
            if self._last_stats
            else None,
        }

# Global scheduler instance
_scheduler: Optional[CronScheduler] = None


def get_scheduler() -> Optional[CronScheduler]:
    """Get the global cron scheduler instance."""
    return _scheduler


async def start_cron_scheduler(
    check_interval: int = CHECK_INTERVAL_SECONDS,
) -> CronScheduler:
    """Start the global cron scheduler."""
    global _scheduler

    if _scheduler is not None:
        return _scheduler

    _scheduler = CronScheduler(check_interval=check_interval)
    await _scheduler.start()
    return _scheduler


async def stop_cron_scheduler() -> None:
    """Stop the global cron scheduler."""
    global _scheduler

    if _scheduler:
        await _scheduler.stop()
        _scheduler = None
