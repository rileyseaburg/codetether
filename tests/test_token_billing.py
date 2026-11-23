"""Legacy billing unit conversion checks."""
import pytest
from a2a_server.token_billing import MICRO_CENTS_PER_CENT, MICRO_CENTS_PER_DOLLAR


class TestCostMath:
    """Verify the micro-cent math is correct."""

    def test_micro_cent_constants(self):
        assert MICRO_CENTS_PER_CENT == 10_000
        assert MICRO_CENTS_PER_DOLLAR == 1_000_000

    def test_cost_example_claude_opus(self):
        """
        1000 input tokens at $5/1M = $0.005
        500 output tokens at $25/1M = $0.0125
        Total = $0.0175 = 1.75 cents = 17,500 micro-cents

        In the DB function: tokens * cost_per_m = micro-cents
        So: 1000 * 5.0 + 500 * 25.0 = 5000 + 12500 = 17,500 micro-cents
        """
        input_mc = 1000 * 5.0
        output_mc = 500 * 25.0
        total_mc = input_mc + output_mc
        assert total_mc == 17_500
        assert total_mc / MICRO_CENTS_PER_DOLLAR == 0.0175

    def test_cost_example_with_cache(self):
        """
        Claude Opus with cache:
        1000 input at $5/1M, 500 output at $25/1M,
        2000 cache-read at $0.50/1M, 100 cache-write at $6.25/1M
        """
        total_mc = (1000 * 5.0) + (500 * 25.0) + (2000 * 0.5) + (100 * 6.25)
        assert total_mc == 5000 + 12500 + 1000 + 625
        assert total_mc == 19125
        assert total_mc / MICRO_CENTS_PER_DOLLAR == pytest.approx(0.019125)

    def test_markup_calculation(self):
        """20% markup on $0.0175 base."""
        base = 17500  # micro-cents
        markup_pct = 20.0
        markup = int(base * markup_pct / 100)
        assert markup == 3500
        total = base + markup
        assert total == 21000
        assert total / MICRO_CENTS_PER_DOLLAR == 0.021
