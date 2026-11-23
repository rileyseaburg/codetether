"""Legacy webhook workspace metadata helpers pending native caller cutover."""

import logging
import os
from typing import Any, Dict

logger = logging.getLogger(__name__)
GIT_CLONE_BASE = os.environ.get('GIT_CLONE_BASE', '/var/lib/codetether/repos')


async def store_git_credential_record(
    codebase_id: str, record: Dict[str, Any]
) -> bool:
    """Store arbitrary git credential metadata in Vault."""
    try:
        from .vault_client import get_vault_client

        client = get_vault_client()
        stored = await client.write_secret(
            f'codetether/git/{codebase_id}', record
        )
        if stored:
            logger.info(f'Stored Git credential record for codebase {codebase_id}')
        else:
            logger.error(f'Vault rejected Git credential record for {codebase_id}')
        return stored
    except Exception as e:
        logger.error(f'Failed to store Git credential record: {e}')
        return False


def default_clone_dir(codebase_id: str) -> str:
    """Return the default clone location for a workspace."""
    base = os.environ.get('KNATIVE_WORKSPACE_BASE_PATH') or GIT_CLONE_BASE
    return os.path.join(base, codebase_id)
