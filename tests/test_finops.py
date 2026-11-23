"""
Tests for FinOps Service and Budget Enforcement Middleware.

Tests cover:
- Budget enforcement (prepaid balance, monthly limits, policy-based blocking)
- Cost anomaly detection (cost spikes, volume spikes, per-model anomalies)
- Cost forecasting (projection, trend detection, confidence levels)
- Cost optimization recommendations (model downgrade, cache, outliers)
- Budget policy management (create, list, evaluate)
- Alert management (create, acknowledge, dedup, summary)
- Daily snapshots (build, idempotent)
- Budget enforcement middleware (route matching, 402 blocking)
- Cost breakdown and trend queries
"""

import json
import math
import unittest
from contextlib import asynccontextmanager
from datetime import date, datetime, timedelta, timezone
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

from a2a_server.finops import (
    CostAlert,
    CostAnomaly,
    FinOpsService,
    _stddev,
    get_finops_service,
)



# =========================================================================
# Helpers
# =========================================================================


@asynccontextmanager
async def _mock_pool():
    """Create a mock database pool with acquire context manager."""
    conn = AsyncMock()
    pool = AsyncMock()

    @asynccontextmanager
    async def _acquire():
        yield conn

    pool.acquire = _acquire
    yield pool, conn


# =========================================================================
# Unit Tests: stddev helper
# =========================================================================


class TestStddev(unittest.TestCase):
    def test_empty_list(self):
        assert _stddev([]) == 0.0

    def test_single_value(self):
        assert _stddev([5.0]) == 0.0

    def test_identical_values(self):
        assert _stddev([3.0, 3.0, 3.0]) == 0.0

    def test_known_values(self):
        # stddev of [2, 4, 4, 4, 5, 5, 7, 9] = 2.0
        values = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]
        result = _stddev(values)
        assert abs(result - 2.0) < 0.01

    def test_two_values(self):
        result = _stddev([0.0, 10.0])
        assert abs(result - 5.0) < 0.01


# =========================================================================
# Async Tests: Anomaly Detection
# =========================================================================


@pytest.mark.asyncio
async def test_detect_anomalies_not_enough_data():
    """Should return empty if fewer than 3 days of data."""
    async with _mock_pool() as (pool, conn):
        conn.fetchrow.return_value = {'anomaly_sensitivity': 2.0}
        conn.fetch.side_effect = [
            # daily_totals: only 2 days
            [
                {'snapshot_date': date.today() - timedelta(days=2), 'daily_cost': 1000, 'daily_requests': 5, 'daily_tokens': 500},
                {'snapshot_date': date.today() - timedelta(days=1), 'daily_cost': 1200, 'daily_requests': 6, 'daily_tokens': 600},
            ],
        ]
        with patch('a2a_server.finops.get_pool', return_value=pool):
            svc = FinOpsService()
            result = await svc.detect_anomalies('tenant-1')
            assert result == []


@pytest.mark.asyncio
async def test_detect_anomalies_no_pool():
    """Should return empty when DB pool unavailable."""
    with patch('a2a_server.finops.get_pool', return_value=None):
        svc = FinOpsService()
        result = await svc.detect_anomalies('tenant-1')
        assert result == []


# =========================================================================
# Unit Tests: Singleton
# =========================================================================


class TestSingleton(unittest.TestCase):
    def test_get_finops_service_returns_same_instance(self):
        svc1 = get_finops_service()
        svc2 = get_finops_service()
        assert svc1 is svc2
        assert isinstance(svc1, FinOpsService)


# =========================================================================
# Unit Tests: Data classes
# =========================================================================


class TestDataClasses(unittest.TestCase):
    def test_cost_alert_creation(self):
        alert = CostAlert(
            alert_type='anomaly',
            severity='critical',
            title='Cost spike',
            message='3x normal',
        )
        assert alert.alert_type == 'anomaly'
        assert alert.metadata == {}

    def test_cost_anomaly(self):
        anomaly = CostAnomaly(
            anomaly_type='cost_jump',
            severity='critical',
            model=None,
            provider=None,
            description='3x above average',
            expected_value=10.0,
            actual_value=30.0,
            deviation_factor=3.0,
        )
        assert anomaly.deviation_factor == 3.0

if __name__ == '__main__':
    unittest.main()
