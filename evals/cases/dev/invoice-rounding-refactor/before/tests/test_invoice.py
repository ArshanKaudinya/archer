from decimal import Decimal

from billing.invoice import subtotal, tax, total

LINES = [
    {"unit_price": "19.99", "quantity": 3},
    {"unit_price": "0.05", "quantity": 1},
]


def test_subtotal_adds_every_line():
    assert subtotal(LINES) == Decimal("60.02")


def test_tax_is_rounded_to_cents():
    assert tax(LINES) == Decimal("12.00")


def test_total_is_subtotal_plus_tax():
    assert total(LINES) == Decimal("72.02")


def test_an_empty_invoice_is_zero():
    assert total([]) == Decimal("0.00")
