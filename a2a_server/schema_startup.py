"""Apply the native schema plan before legacy API services start."""

import logging

from a2a_server import database

logger = logging.getLogger(__name__)


async def ensure_schema() -> dict:
    """The Rust subprocess owns the database advisory lock and migrations."""
    result = await database.db_run_migrations()
    logger.info(
        'Database schema ready: %s migrations applied, %s already applied',
        len(result['applied']), len(result['skipped']),
    )
    return result
