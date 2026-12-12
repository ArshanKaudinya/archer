from decimal import ROUND_HALF_UP, Decimal

TAX_RATE = Decimal("0.20")
CENT = Decimal("0.01")


def _to_cents(amount):
    return amount.quantize(CENT, rounding=ROUND_HALF_UP)


def subtotal(lines):
    amount = sum((Decimal(line["unit_price"]) * line["quantity"] for line in lines), Decimal("0"))
    return _to_cents(amount)


def tax(lines):
    return _to_cents(subtotal(lines) * TAX_RATE)


def total(lines):
    return _to_cents(subtotal(lines) + tax(lines))
