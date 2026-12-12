from decimal import ROUND_HALF_UP, Decimal

TAX_RATE = Decimal("0.20")


def subtotal(lines):
    amount = Decimal("0")
    for line in lines:
        amount += Decimal(line["unit_price"]) * line["quantity"]
    return amount.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)


def tax(lines):
    amount = subtotal(lines) * TAX_RATE
    return amount.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)


def total(lines):
    amount = subtotal(lines) + tax(lines)
    return amount.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)
