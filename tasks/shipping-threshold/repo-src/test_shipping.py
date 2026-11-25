"""Development tests for shipping.py.

These tests record the behaviour that shipped with the repository. The
5000 cent case asserts the current (buggy) result and must be updated with the
fix; grading uses the fixed checks in ``grading/run_checks.py`` instead.
"""

import unittest

import shipping


class ShippingFeeTests(unittest.TestCase):
    def test_below_threshold_pays_standard_fee(self):
        self.assertEqual(shipping.shipping_fee_cents(4999), 800)

    def test_exactly_at_threshold_pays_standard_fee(self):
        self.assertEqual(shipping.shipping_fee_cents(5000), 800)

    def test_above_threshold_ships_free(self):
        self.assertEqual(shipping.shipping_fee_cents(5001), 0)


if __name__ == "__main__":
    unittest.main()
