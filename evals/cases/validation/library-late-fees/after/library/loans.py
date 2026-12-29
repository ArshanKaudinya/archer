from __future__ import annotations

from dataclasses import dataclass
from datetime import date


@dataclass
class Loan:
    title: str
    member_id: int
    due_on: date
    returned_on: date | None = None


class LoanBook:
    def __init__(self, loans: list[Loan] | None = None) -> None:
        self._loans = list(loans or [])

    def of_member(self, member_id: int) -> list[Loan]:
        return [loan for loan in self._loans if loan.member_id == member_id]
