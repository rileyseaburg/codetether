"""Explicit consent and containment controls for repository-changing automation."""

import os


def pr_is_paused(repo: str, number: int) -> bool:
    """Honor exact repository/PR holds without blocking unrelated repositories."""
    paused = {
        item.strip().casefold()
        for item in os.getenv('FORGEJO_AUTOMATION_PAUSED_PRS', '').split(',')
        if item.strip()
    }
    return f'{repo}#{number}'.casefold() in paused
