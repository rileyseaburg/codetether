"""Legacy Stripe metered billing reporting; usage recording is native Rust."""

import logging
from typing import Optional

from .database import get_pool

logger = logging.getLogger(__name__)

# Micro-cent conversion helpers
MICRO_CENTS_PER_CENT = 10_000
MICRO_CENTS_PER_DOLLAR = 1_000_000


class TokenBillingService:
    """Remaining legacy Stripe metered-usage reporting."""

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
