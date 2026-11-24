"""Legacy Forgejo branch-scoped workspace identifiers."""
import hashlib


def workspace_id(git_url: str, git_branch: str) -> str:
    """Derive the deterministic branch-scoped workspace ID."""
    return hashlib.sha256(
        f'{git_url}::{git_branch or "main"}'.encode()
    ).hexdigest()[:16]
