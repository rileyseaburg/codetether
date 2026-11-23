"""User checkout creation, billing portal sessions, and task limits.

Stripe webhook processing and conversion delivery are owned by rust-api.
"""

import logging
from typing import Any, Dict, Optional

from .database import get_pool

logger = logging.getLogger(__name__)


# ========================================
# Database Operations
# ========================================


async def check_user_task_limits(user_id: str) -> Dict[str, Any]:
    """
    Check if user can create a new task.

    Returns:
        {
            'allowed': bool,
            'reason': str,
            'tasks_used': int,
            'tasks_limit': int,
            'running_count': int,
            'concurrency_limit': int
        }
    """
    pool = await get_pool()
    if not pool:
        return {
            'allowed': False,
            'reason': 'Database unavailable',
            'tasks_used': 0,
            'tasks_limit': 0,
            'running_count': 0,
            'concurrency_limit': 0,
        }

    async with pool.acquire() as conn:
        row = await conn.fetchrow(
            'SELECT * FROM check_user_task_limits($1)', user_id
        )

        if row:
            return {
                'allowed': row['allowed'],
                'reason': row['reason'],
                'tasks_used': row['tasks_used'],
                'tasks_limit': row['tasks_limit'],
                'running_count': row['running_count'],
                'concurrency_limit': row['concurrency_limit'],
            }

        return {
            'allowed': False,
            'reason': 'User not found',
            'tasks_used': 0,
            'tasks_limit': 0,
            'running_count': 0,
            'concurrency_limit': 0,
        }


async def increment_user_task_usage(user_id: str) -> bool:
    """
    Increment user's task usage counter.

    Called after successfully enqueuing a task.

    Returns:
        True if within limits, False if limit exceeded
    """
    pool = await get_pool()
    if not pool:
        return False

    async with pool.acquire() as conn:
        result = await conn.fetchrow(
            """
            UPDATE users
            SET tasks_used_this_month = tasks_used_this_month + 1,
                updated_at = NOW()
            WHERE id = $1
            RETURNING tasks_used_this_month, tasks_limit
            """,
            user_id,
        )

        if result:
            return result['tasks_used_this_month'] <= result['tasks_limit']
        return False


# ========================================
# Convenience functions for checkout creation
# ========================================


async def create_user_checkout_session(
    user_id: str,
    tier_id: str,
    success_url: str,
    cancel_url: str,
) -> Optional[str]:
    """
    Create a Stripe Checkout session for a user to upgrade their tier.

    Args:
        user_id: User ID to upgrade
        tier_id: Target tier (pro, agency)
        success_url: URL to redirect on success
        cancel_url: URL to redirect on cancel

    Returns:
        Checkout session URL, or None on error
    """
    from .user_auth import get_user_by_id

    user = await get_user_by_id(user_id)
    if not user:
        logger.error(f'User {user_id} not found')
        return None

    pool = await get_pool()
    if not pool:
        return None

    # Get price_id for tier
    async with pool.acquire() as conn:
        price_row = await conn.fetchrow(
            """
            SELECT price_id FROM stripe_price_map
            WHERE tier_id = $1 AND is_active = TRUE
            LIMIT 1
            """,
            tier_id,
        )

    if not price_row:
        logger.error(f'No active price found for tier {tier_id}')
        return None

    price_id = price_row['price_id']

    try:
        import stripe
        from .billing_service import get_billing_service

        billing = await get_billing_service()
        await billing._ensure_initialized()

        # Create or get customer
        customer_id = user.get('stripe_customer_id')
        if not customer_id:
            customer = stripe.Customer.create(
                email=user['email'],
                name=f'{user.get("first_name", "")} {user.get("last_name", "")}'.strip()
                or None,
                metadata={'user_id': user_id},
            )
            customer_id = customer.id

            # Save customer_id to user
            async with pool.acquire() as conn:
                await conn.execute(
                    'UPDATE users SET stripe_customer_id = $1, updated_at = NOW() WHERE id = $2',
                    customer_id,
                    user_id,
                )

        # Create checkout session
        session = stripe.checkout.Session.create(
            customer=customer_id,
            client_reference_id=user_id,
            mode='subscription',
            line_items=[{'price': price_id, 'quantity': 1}],
            success_url=success_url,
            cancel_url=cancel_url,
            subscription_data={
                'metadata': {'user_id': user_id},
            },
        )

        logger.info(
            f'Created checkout session for user {user_id} to upgrade to {tier_id}'
        )
        return session.url

    except Exception as e:
        logger.error(f'Failed to create checkout session: {e}')
        return None


async def create_user_billing_portal_session(
    user_id: str,
    return_url: str,
) -> Optional[str]:
    """
    Create a Stripe Billing Portal session for user to manage subscription.

    Returns:
        Portal session URL, or None on error
    """
    from .user_auth import get_user_by_id

    user = await get_user_by_id(user_id)
    if not user:
        logger.error(f'User {user_id} not found')
        return None

    customer_id = user.get('stripe_customer_id')
    if not customer_id:
        logger.error(f'User {user_id} has no Stripe customer ID')
        return None

    try:
        import stripe
        from .billing_service import get_billing_service

        billing = await get_billing_service()
        await billing._ensure_initialized()

        session = stripe.billing_portal.Session.create(
            customer=customer_id,
            return_url=return_url,
        )

        return session.url

    except Exception as e:
        logger.error(f'Failed to create billing portal session: {e}')
        return None
