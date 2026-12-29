from flask import Flask, jsonify

from library.fees import fee_cents, late_days
from library.loans import LoanBook


def create_app(book: LoanBook) -> Flask:
    app = Flask("library")

    @app.get("/members/<int:member_id>/loans")
    def member_loans(member_id):
        return jsonify(
            [
                {
                    "title": loan.title,
                    "due_on": loan.due_on.isoformat(),
                    "late_days": late_days(loan),
                    "fee_cents": fee_cents(loan),
                }
                for loan in book.of_member(member_id)
            ]
        )

    return app
