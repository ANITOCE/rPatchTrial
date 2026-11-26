"""Development tests for shipping.py.

These tests record the business rule: a subtotal at or above the threshold
ships free. The 5000 cent case fails on the current implementation and passes
once the fee boundary is fixed.
"""

import unittest

import shipping


class ShippingFeeTests(unittest.TestCase):
    def test_below_threshold_pays_standard_fee(self):
        self.assertEqual(shipping.shipping_fee_cents(4999), 800)

    def test_exactly_at_threshold_5000_ships_free(self):
        self.assertEqual(shipping.shipping_fee_cents(5000), 0)

    def test_above_threshold_ships_free(self):
        self.assertEqual(shipping.shipping_fee_cents(5001), 0)


if __name__ == "__main__":
    unittest.main()
