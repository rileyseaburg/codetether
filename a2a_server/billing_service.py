"""
Stripe Billing Service for A2A Server.

Provides subscription billing, customer management, and usage tracking
via Stripe. API key is fetched from Vault or environment variable.

Configuration (environment variables):
    STRIPE_API_KEY: Stripe API key (optional if using Vault)

Vault Configuration:
    Path: kv/codetether/stripe
    Key: api_key
"""

import asyncio
import logging
import os
import time
from concurrent.futures import ThreadPoolExecutor
from typing import Any, Dict, Optional

import stripe

from .vault_client import get_vault_client

logger = logging.getLogger(__name__)

# Thread pool for running sync Stripe operations
_executor = ThreadPoolExecutor(max_workers=4)

# Plan definitions
PLANS: Dict[str, Dict[str, Any]] = {
    'free': {
        'name': 'Free',
        'price_id': None,
        'limits': {
            'workers': 1,
            'codebases': 3,
            'tasks_per_month': 100,
        },
    },
    'pro': {
        'name': 'Pro',
        'price_id': 'price_1SoawKE8yr4fu4JjkHQA2Y2c',  # $49/month
        'limits': {
            'workers': 5,
            'codebases': 20,
            'tasks_per_month': 5000,
        },
    },
    'enterprise': {
        'name': 'Enterprise',
        'price_id': 'price_1SoawKE8yr4fu4Jj7iDEjsk6',  # $199/month
        'limits': {
            'workers': -1,  # Unlimited
            'codebases': -1,  # Unlimited
            'tasks_per_month': -1,  # Unlimited
        },
    },
}


class BillingServiceError(Exception):
    """Base exception for billing service errors."""

    pass


class CustomerNotFoundError(BillingServiceError):
    """Raised when a customer is not found."""

    pass


class SubscriptionNotFoundError(BillingServiceError):
    """Raised when a subscription is not found."""

    pass


class PlanNotFoundError(BillingServiceError):
    """Raised when a plan is not found."""

    pass


class BillingService:
    """
    Stripe billing service for subscription management.

    Supports both async operations (using thread pool executor for sync Stripe SDK)
    and provides customer, subscription, and usage management.
    """

    def __init__(self, api_key: Optional[str] = None):
        """
        Initialize the billing service.

        Args:
            api_key: Optional Stripe API key. If not provided, will be
                    fetched from STRIPE_API_KEY env var or Vault.
        """
        self._api_key = api_key
        self._initialized = False
        self._init_lock = asyncio.Lock()

    async def _ensure_initialized(self) -> None:
        """Ensure the Stripe API key is loaded and configured."""
        if self._initialized:
            return

        async with self._init_lock:
            if self._initialized:
                return

            api_key = self._api_key

            # Try environment variable first
            if not api_key:
                api_key = os.environ.get('STRIPE_API_KEY')
                if api_key:
                    logger.info(
                        'Using Stripe API key from environment variable'
                    )

            # Fall back to Vault
            if not api_key:
                try:
                    vault_client = get_vault_client()
                    secret = await vault_client.read_secret(
                        'kv/codetether/stripe'
                    )
                    if secret and 'api_key' in secret:
                        api_key = secret['api_key']
                        logger.info('Using Stripe API key from Vault')
                    else:
                        logger.warning(
                            'Stripe API key not found in Vault at kv/codetether/stripe'
                        )
                except Exception as e:
                    logger.error(
                        f'Failed to fetch Stripe API key from Vault: {e}'
                    )

            if not api_key:
                raise BillingServiceError(
                    'Stripe API key not configured. Set STRIPE_API_KEY env var '
                    'or store in Vault at kv/codetether/stripe'
                )

            stripe.api_key = api_key
            self._api_key = api_key
            self._initialized = True
            logger.info('Stripe billing service initialized')

    async def _run_sync(self, func, *args, **kwargs) -> Any:
        """Run a synchronous function in the thread pool executor."""
        await self._ensure_initialized()
        loop = asyncio.get_event_loop()
        return await loop.run_in_executor(
            _executor, lambda: func(*args, **kwargs)
        )

    # =========================================================================
    # Plan Configuration
    # =========================================================================

    def get_plan(self, plan_name: str) -> Dict[str, Any]:
        """
        Get plan configuration by name.

        Args:
            plan_name: Plan name (free, pro, enterprise)

        Returns:
            Plan configuration dictionary
        """
        plan = PLANS.get(plan_name.lower())
        if not plan:
            raise PlanNotFoundError(f'Plan {plan_name} not found')
        return plan.copy()

    def get_plan_limits(self, plan_name: str) -> Dict[str, int]:
        """
        Get plan limits by name.

        Args:
            plan_name: Plan name (free, pro, enterprise)

        Returns:
            Plan limits dictionary
        """
        plan = self.get_plan(plan_name)
        return plan['limits'].copy()

    def list_plans(self) -> Dict[str, Dict[str, Any]]:
        """
        List all available plans.

        Returns:
            Dictionary of all plans
        """
        return {name: plan.copy() for name, plan in PLANS.items()}

    # =========================================================================
    # Usage Tracking
    # =========================================================================

    async def report_usage(
        self,
        subscription_item_id: str,
        quantity: int,
        timestamp: Optional[int] = None,
    ) -> Dict[str, Any]:
        """
        Report metered usage for a subscription item.

        Args:
            subscription_item_id: Stripe subscription item ID
            quantity: Usage quantity to report
            timestamp: Unix timestamp for the usage (default: current time)

        Returns:
            Usage record data dictionary
        """
        try:
            usage_params = {
                'quantity': quantity,
                'action': 'increment',
            }
            if timestamp:
                usage_params['timestamp'] = timestamp
            else:
                usage_params['timestamp'] = int(time.time())

            usage_record = await self._run_sync(
                stripe.SubscriptionItem.create_usage_record,
                subscription_item_id,
                **usage_params,
            )
            logger.info(
                f'Reported usage for subscription item {subscription_item_id}: '
                f'{quantity} units'
            )
            return {
                'id': usage_record.id,
                'quantity': usage_record.quantity,
                'timestamp': usage_record.timestamp,
                'subscription_item': usage_record.subscription_item,
            }
        except stripe.InvalidRequestError as e:
            raise BillingServiceError(f'Failed to report usage: {e}')
        except stripe.StripeError as e:
            logger.error(
                f'Failed to report usage for {subscription_item_id}: {e}'
            )
            raise BillingServiceError(f'Failed to report usage: {e}')

    async def get_usage(
        self,
        subscription_item_id: str,
        start_date: int,
        end_date: int,
    ) -> Dict[str, Any]:
        """
        Get usage records for a subscription item.

        Args:
            subscription_item_id: Stripe subscription item ID
            start_date: Unix timestamp for start of period
            end_date: Unix timestamp for end of period

        Returns:
            Usage summary dictionary
        """
        try:
            # Use usage record summaries for the period
            summaries = await self._run_sync(
                stripe.SubscriptionItem.list_usage_record_summaries,
                subscription_item_id,
            )

            total_usage = 0
            records = []
            for summary in summaries.data:
                # Filter by date range
                if start_date <= summary.period.start <= end_date:
                    total_usage += summary.total_usage
                    records.append(
                        {
                            'id': summary.id,
                            'total_usage': summary.total_usage,
                            'period_start': summary.period.start,
                            'period_end': summary.period.end,
                        }
                    )

            return {
                'subscription_item_id': subscription_item_id,
                'start_date': start_date,
                'end_date': end_date,
                'total_usage': total_usage,
                'records': records,
            }
        except stripe.InvalidRequestError as e:
            raise BillingServiceError(f'Failed to get usage: {e}')
        except stripe.StripeError as e:
            logger.error(f'Failed to get usage for {subscription_item_id}: {e}')
            raise BillingServiceError(f'Failed to get usage: {e}')


# Singleton instance
_billing_service: Optional[BillingService] = None


def get_billing_service() -> BillingService:
    """Get the singleton billing service instance."""
    global _billing_service
    if _billing_service is None:
        _billing_service = BillingService()
    return _billing_service
