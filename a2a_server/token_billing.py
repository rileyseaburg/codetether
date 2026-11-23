"""
Token Billing Service for Multi-Tenant AI Usage.

Records per-request token consumption, calculates cost using the model_pricing
registry, deducts from tenant balances, and reports metered usage to Stripe.

Cost precision: micro-cents (10,000 micro-cents = 1 cent = $0.01)

Billing models supported:
- subscription: flat-rate, usage tracked but not billed per-token
- prepaid: credits deducted per request, auto-reload optional
- metered: usage reported to Stripe for variable invoicing
"""

import logging
from dataclasses import dataclass
from typing import Any, Dict, Optional

from .database import get_pool

logger = logging.getLogger(__name__)

# Micro-cent conversion helpers
MICRO_CENTS_PER_CENT = 10_000
MICRO_CENTS_PER_DOLLAR = 1_000_000


@dataclass
class TokenCounts:
    """Token counts from an LLM response."""
    input_tokens: int = 0
    output_tokens: int = 0
    reasoning_tokens: int = 0
    cache_read_tokens: int = 0
    cache_write_tokens: int = 0

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> 'TokenCounts':
        """Parse token counts from various response formats."""
        if not data:
            return cls()

        def _get(keys):
            """Get first non-None value from multiple possible keys."""
            for k in keys:
                v = data.get(k)
                if v is not None:
                    return v
            return 0

        # Handle nested 'cache' object (agent format)
        cache = data.get('cache')
        if isinstance(cache, dict):
            cache_read = cache.get('read') or 0
            cache_write = cache.get('write') or 0
        else:
            cache_read = _get(['cache_read_tokens', 'cacheReadTokens'])
            cache_write = _get(['cache_write_tokens', 'cacheWriteTokens'])

        return cls(
            input_tokens=_get(['input', 'input_tokens', 'inputTokens']),
            output_tokens=_get(['output', 'output_tokens', 'outputTokens']),
            reasoning_tokens=_get(['reasoning', 'reasoning_tokens', 'reasoningTokens']),
            cache_read_tokens=cache_read,
            cache_write_tokens=cache_write,
        )

    @property
    def total(self) -> int:
        return self.input_tokens + self.output_tokens + self.reasoning_tokens


@dataclass
class UsageRecord:
    """Result of recording token usage."""
    usage_id: int
    cost_micro_cents: int
    remaining_balance_micro_cents: int
    over_limit: bool

    @property
    def cost_dollars(self) -> float:
        return self.cost_micro_cents / MICRO_CENTS_PER_DOLLAR

    @property
    def cost_cents(self) -> float:
        return self.cost_micro_cents / MICRO_CENTS_PER_CENT


class TokenBillingService:
    """
    Core service for multi-tenant token billing.

    Handles:
    - Recording token usage per tenant/user
    - Calculating costs from model_pricing registry
    - Balance deductions (prepaid model)
    - Stripe metered usage reporting
    """

    # =========================================================================
    # Core: Record Usage
    # =========================================================================

    async def record_usage(
        self,
        tenant_id: str,
        provider: str,
        model: str,
        tokens: TokenCounts,
        user_id: Optional[str] = None,
        session_id: Optional[str] = None,
        task_id: Optional[str] = None,
        message_id: Optional[str] = None,
    ) -> Optional[UsageRecord]:
        """
        Record token usage for a tenant and deduct from balance if applicable.

        This is the main entry point called after every LLM response.

        Returns:
            UsageRecord with cost and balance info, or None on error
        """
        if tokens.total == 0 and tokens.cache_read_tokens == 0:
            return None

        pool = await get_pool()
        if not pool:
            logger.error('Database pool not available for token billing')
            return None

        try:
            async with pool.acquire() as conn:
                row = await conn.fetchrow(
                    'SELECT * FROM record_token_usage($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)',
                    tenant_id,
                    user_id,
                    provider,
                    model,
                    tokens.input_tokens,
                    tokens.output_tokens,
                    tokens.reasoning_tokens,
                    tokens.cache_read_tokens,
                    tokens.cache_write_tokens,
                    session_id,
                    task_id,
                    message_id,
                )

            if row:
                record = UsageRecord(
                    usage_id=row['usage_id'],
                    cost_micro_cents=row['cost_micro_cents'],
                    remaining_balance_micro_cents=row['remaining_balance_micro_cents'],
                    over_limit=row['over_limit'],
                )

                logger.info(
                    f'Token usage recorded: tenant={tenant_id} '
                    f'model={provider}/{model} '
                    f'tokens={tokens.total} '
                    f'cost=${record.cost_dollars:.6f} '
                    f'balance=${record.remaining_balance_micro_cents / MICRO_CENTS_PER_DOLLAR:.2f}'
                )

                if record.over_limit:
                    logger.warning(
                        f'Tenant {tenant_id} exceeded monthly spending limit'
                    )

                return record

            return None

        except Exception as e:
            logger.error(f'Failed to record token usage: {e}')
            return None


    # =========================================================================
    # Stripe Metered Billing Sync
    # =========================================================================

    async def report_unreported_usage_to_stripe(
        self,
        tenant_id: str,
    ) -> int:
        """
        Report unreported token usage to Stripe for metered billing.

        Called periodically (e.g., hourly) for tenants on the 'metered' billing model.
        Groups unreported usage and reports total to Stripe as metered usage.

        Returns:
            Number of usage records reported
        """
        pool = await get_pool()
        if not pool:
            return 0

        try:
            async with pool.acquire() as conn:
                # Get tenant's Stripe metered item ID
                tenant = await conn.fetchrow(
                    'SELECT stripe_metered_item_id, billing_model FROM tenants WHERE id = $1',
                    tenant_id,
                )

                if not tenant or tenant['billing_model'] != 'metered':
                    return 0

                metered_item_id = tenant['stripe_metered_item_id']
                if not metered_item_id:
                    logger.warning(
                        f'Tenant {tenant_id} on metered billing but no stripe_metered_item_id'
                    )
                    return 0

                # Get unreported usage total
                unreported = await conn.fetchrow(
                    """
                    SELECT
                        COUNT(*) as record_count,
                        COALESCE(SUM(cost_micro_cents), 0) as total_micro_cents
                    FROM token_usage
                    WHERE tenant_id = $1 AND stripe_reported = FALSE
                    """,
                    tenant_id,
                )

                if not unreported or unreported['record_count'] == 0:
                    return 0

                # Convert micro-cents to cents (Stripe quantity)
                total_cents = unreported['total_micro_cents'] // MICRO_CENTS_PER_CENT

                if total_cents <= 0:
                    return 0

                # Report to Stripe
                from .billing_service import get_billing_service
                billing = get_billing_service()
                await billing.report_usage(
                    subscription_item_id=metered_item_id,
                    quantity=total_cents,
                )

                # Mark as reported
                await conn.execute(
                    """
                    UPDATE token_usage
                    SET stripe_reported = TRUE, stripe_reported_at = NOW()
                    WHERE tenant_id = $1 AND stripe_reported = FALSE
                    """,
                    tenant_id,
                )

                record_count = unreported['record_count']
                logger.info(
                    f'Reported {record_count} usage records (${total_cents / 100:.2f}) '
                    f'to Stripe for tenant {tenant_id}'
                )
                return record_count

        except Exception as e:
            logger.error(f'Failed to report usage to Stripe: {e}')
            return 0


# Singleton instance
_token_billing: Optional[TokenBillingService] = None


def get_token_billing_service() -> TokenBillingService:
    """Get the singleton token billing service instance."""
    global _token_billing
    if _token_billing is None:
        _token_billing = TokenBillingService()
    return _token_billing
