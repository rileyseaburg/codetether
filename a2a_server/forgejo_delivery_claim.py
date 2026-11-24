"""Legacy delivery identities and schema retained for persisted inbox recovery."""

from __future__ import annotations

from typing import Any, Mapping, Optional


_TABLE = 'forgejo_webhook_deliveries'


def delivery_key(event: str, ctx: Mapping[str, Any]) -> Optional[str]:
    """Return a stable identity for one logical webhook event.

    Returns:
        A key unique to the triggering comment or opened issue, or None when the
        event carries no usable identity.
    """
    repo = str(ctx.get('repo') or '').strip()
    number = ctx.get('number')
    if not repo or not number:
        return None

    comment_id = ctx.get('comment_id') or 0
    try:
        comment_id = int(comment_id)
    except (TypeError, ValueError):
        comment_id = 0

    if comment_id:
        return f'{repo}#{number}:comment:{comment_id}'
    # An opened issue has no comment yet; its body mention is a single event.
    return f'{repo}#{number}:{event}:body'


async def ensure_table(conn: Any) -> None:
    """Create the delivery-claim table when it does not already exist."""
    await conn.execute(
        f"""
        CREATE TABLE IF NOT EXISTS {_TABLE} (
            delivery_key TEXT PRIMARY KEY,
            repo TEXT NOT NULL,
            issue_number INTEGER,
            event TEXT,
            claimed_at TIMESTAMPTZ NOT NULL DEFAULT now()
        )
        """
    )
