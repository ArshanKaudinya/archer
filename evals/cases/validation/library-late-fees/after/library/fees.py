from datetime import date

from library.loans import Loan

DAILY_FEE_CENTS = 20
MAX_FEE_CENTS = 1000


def late_days(loan: Loan, today: date = date.today()) -> int:
    """Whole days `loan` was or is kept past its due date."""
    until = loan.returned_on or today
    return max((until - loan.due_on).days, 0)


def fee_cents(loan: Loan) -> int:
    return min(late_days(loan) * DAILY_FEE_CENTS, MAX_FEE_CENTS)
