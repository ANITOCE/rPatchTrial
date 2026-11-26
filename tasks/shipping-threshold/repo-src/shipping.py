"""Shipping fee calculation for the shipping-threshold task."""

FREE_SHIPPING_THRESHOLD_CENTS = 5000
STANDARD_FEE_CENTS = 800


def shipping_fee_cents(subtotal_cents: int) -> int:
    """Return the shipping fee in cents for a cart subtotal in cents."""
    if subtotal_cents > FREE_SHIPPING_THRESHOLD_CENTS:
        return 0
    return STANDARD_FEE_CENTS
