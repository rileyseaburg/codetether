"""
FinOps Service for Multi-Tenant AI Cost Management.

Provides:
- Cost anomaly detection (statistical + threshold-based)
- Anomaly alert generation

All monetary values are in micro-cents (10,000 micro-cents = 1 cent)
unless otherwise noted.
"""

import logging
import math
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
from typing import Any, Dict, List, Optional

from .database import get_pool
from .token_billing import (
    MICRO_CENTS_PER_DOLLAR,
)

logger = logging.getLogger(__name__)


# =========================================================================
# Data Models
# =========================================================================


@dataclass
class CostAlert:
    """A cost alert triggered by a threshold breach or anomaly."""
    alert_type: str
    severity: str
    title: str
    message: str
    threshold_value: Optional[float] = None
    actual_value: Optional[float] = None
    metadata: Dict[str, Any] = field(default_factory=dict)


@dataclass
class CostAnomaly:
    """A detected cost anomaly."""
    anomaly_type: str  # 'rate_spike', 'volume_spike', 'new_model', 'cost_jump'
    severity: str
    model: Optional[str]
    provider: Optional[str]
    description: str
    expected_value: float
    actual_value: float
    deviation_factor: float  # How many std deviations


class FinOpsService:
    """
    Core FinOps engine for multi-tenant AI cost management.

    Responsibilities:
    - Cost anomaly detection
    - Alert generation
    """

    # =========================================================================
    # Cost Anomaly Detection
    # =========================================================================

    async def detect_anomalies(
        self,
        tenant_id: str,
        lookback_days: int = 14,
        sensitivity: Optional[float] = None,
    ) -> List[CostAnomaly]:
        """
        Detect cost anomalies by comparing recent usage against historical baseline.

        Uses standard deviation-based detection:
        - Compares today's cost rate against the mean of the lookback period
        - Flags when actual exceeds mean + (sensitivity * stddev)

        Args:
            tenant_id: Tenant to analyze
            lookback_days: Number of days for baseline calculation
            sensitivity: Standard deviations threshold (default from tenant config)

        Returns:
            List of detected anomalies
        """
        pool = await get_pool()
        if not pool:
            return []

        try:
            async with pool.acquire() as conn:
                # Get tenant sensitivity config
                if sensitivity is None:
                    row = await conn.fetchrow(
                        'SELECT anomaly_sensitivity FROM tenants WHERE id = $1',
                        tenant_id,
                    )
                    sensitivity = float(row['anomaly_sensitivity']) if row and row['anomaly_sensitivity'] else 2.0

                today = date.today()
                lookback_start = today - timedelta(days=lookback_days)

                # Get daily totals from snapshots
                daily_totals = await conn.fetch(
                    """
                    SELECT snapshot_date,
                           SUM(total_cost_micro_cents) as daily_cost,
                           SUM(request_count) as daily_requests,
                           SUM(total_input_tokens + total_output_tokens) as daily_tokens
                    FROM daily_cost_snapshots
                    WHERE tenant_id = $1
                      AND snapshot_date >= $2 AND snapshot_date < $3
                    GROUP BY snapshot_date
                    ORDER BY snapshot_date
                    """,
                    tenant_id, lookback_start, today,
                )

                if len(daily_totals) < 3:
                    return []  # Not enough data for meaningful analysis

                # Calculate baseline statistics
                costs = [float(row['daily_cost']) for row in daily_totals]
                requests = [float(row['daily_requests']) for row in daily_totals]

                cost_mean = sum(costs) / len(costs)
                cost_std = _stddev(costs)

                req_mean = sum(requests) / len(requests)
                req_std = _stddev(requests)

                # Get today's running total
                today_usage = await conn.fetchrow(
                    """
                    SELECT COALESCE(SUM(cost_micro_cents), 0) as cost,
                           COUNT(*) as requests,
                           COALESCE(SUM(input_tokens + output_tokens), 0) as tokens
                    FROM token_usage
                    WHERE tenant_id = $1
                      AND created_at >= $2::DATE::TIMESTAMPTZ
                    """,
                    tenant_id, today,
                )

                anomalies: List[CostAnomaly] = []

                if not today_usage:
                    return anomalies

                today_cost = float(today_usage['cost'])
                today_requests = float(today_usage['requests'])

                # Cost spike detection
                if cost_std > 0 and today_cost > cost_mean + sensitivity * cost_std:
                    deviation = (today_cost - cost_mean) / cost_std
                    anomalies.append(CostAnomaly(
                        anomaly_type='cost_jump',
                        severity='critical' if deviation > 3 else 'warning',
                        model=None,
                        provider=None,
                        description=f'Daily cost is {deviation:.1f}x standard deviations above average. '
                                    f'${today_cost / MICRO_CENTS_PER_DOLLAR:.2f} vs avg ${cost_mean / MICRO_CENTS_PER_DOLLAR:.2f}.',
                        expected_value=cost_mean / MICRO_CENTS_PER_DOLLAR,
                        actual_value=today_cost / MICRO_CENTS_PER_DOLLAR,
                        deviation_factor=deviation,
                    ))

                # Request volume spike
                if req_std > 0 and today_requests > req_mean + sensitivity * req_std:
                    deviation = (today_requests - req_mean) / req_std
                    anomalies.append(CostAnomaly(
                        anomaly_type='volume_spike',
                        severity='warning',
                        model=None,
                        provider=None,
                        description=f'Request volume is {deviation:.1f}x std devs above average. '
                                    f'{int(today_requests)} requests vs avg {req_mean:.0f}.',
                        expected_value=req_mean,
                        actual_value=today_requests,
                        deviation_factor=deviation,
                    ))

                # Per-model anomaly detection
                model_today = await conn.fetch(
                    """
                    SELECT provider, model,
                           SUM(cost_micro_cents) as cost,
                           COUNT(*) as requests
                    FROM token_usage
                    WHERE tenant_id = $1
                      AND created_at >= $2::DATE::TIMESTAMPTZ
                    GROUP BY provider, model
                    """,
                    tenant_id, today,
                )

                for row in model_today:
                    model_baseline = await conn.fetch(
                        """
                        SELECT AVG(total_cost_micro_cents) as avg_cost,
                               AVG(request_count) as avg_requests
                        FROM daily_cost_snapshots
                        WHERE tenant_id = $1 AND provider = $2 AND model = $3
                          AND snapshot_date >= $4 AND snapshot_date < $5
                        """,
                        tenant_id, row['provider'], row['model'], lookback_start, today,
                    )

                    if model_baseline and model_baseline[0]['avg_cost']:
                        avg = float(model_baseline[0]['avg_cost'])
                        actual = float(row['cost'])
                        if avg > 0 and actual > avg * (1 + sensitivity):
                            ratio = actual / avg
                            anomalies.append(CostAnomaly(
                                anomaly_type='rate_spike',
                                severity='warning',
                                model=row['model'],
                                provider=row['provider'],
                                description=f'{row["provider"]}/{row["model"]} cost is {ratio:.1f}x the daily average.',
                                expected_value=avg / MICRO_CENTS_PER_DOLLAR,
                                actual_value=actual / MICRO_CENTS_PER_DOLLAR,
                                deviation_factor=ratio,
                            ))

                # Persist critical anomalies as alerts
                for anomaly in anomalies:
                    if anomaly.severity == 'critical':
                        await self._create_alert(
                            conn, tenant_id,
                            alert_type='anomaly',
                            severity=anomaly.severity,
                            title=f'Cost anomaly: {anomaly.anomaly_type}',
                            message=anomaly.description,
                            actual_value=anomaly.actual_value,
                            expected_value=anomaly.expected_value,
                            metadata={'model': anomaly.model, 'provider': anomaly.provider},
                        )

                return anomalies

        except Exception as e:
            logger.error(f'Anomaly detection error: {e}')
            return []

    # =========================================================================
    # Internal Helpers
    # =========================================================================

    async def _create_alert(
        self,
        conn,
        tenant_id: str,
        alert_type: str,
        severity: str,
        title: str,
        message: str,
        threshold_value: Optional[float] = None,
        actual_value: Optional[float] = None,
        expected_value: Optional[float] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ):
        """Create a cost alert (deduped within 1 hour)."""
        try:
            # Dedup: don't create duplicate alerts within 1 hour
            existing = await conn.fetchval(
                """
                SELECT id FROM cost_alerts
                WHERE tenant_id = $1 AND alert_type = $2 AND title = $3
                  AND created_at > NOW() - INTERVAL '1 hour'
                """,
                tenant_id, alert_type, title,
            )
            if existing:
                return

            meta = metadata or {}
            if expected_value is not None:
                meta['expected_value'] = expected_value

            await conn.execute(
                """
                INSERT INTO cost_alerts
                    (tenant_id, alert_type, severity, title, message,
                     threshold_value, actual_value, metadata)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                """,
                tenant_id, alert_type, severity, title, message,
                threshold_value, actual_value,
                __import__('json').dumps(meta),
            )
        except Exception as e:
            logger.error(f'Create alert error: {e}')


def _stddev(values: List[float]) -> float:
    """Calculate population standard deviation."""
    if len(values) < 2:
        return 0.0
    mean = sum(values) / len(values)
    variance = sum((x - mean) ** 2 for x in values) / len(values)
    return math.sqrt(variance)


# Singleton
_finops: Optional[FinOpsService] = None


def get_finops_service() -> FinOpsService:
    """Get the singleton FinOps service instance."""
    global _finops
    if _finops is None:
        _finops = FinOpsService()
    return _finops
