import logging

from delivery.customers import Customer

logger = logging.getLogger(__name__)


class Dispatcher:
    def __init__(self, mailer, sms):
        self._mailer = mailer
        self._sms = sms

    def out_for_delivery(self, customer: Customer, parcel_id: str) -> None:
        try:
            self._mailer.send(
                customer.email,
                "Your parcel is on its way",
                f"Hello {customer.name}, parcel {parcel_id} arrives today.",
            )
        except Exception:
            logger.exception("could not email customer %s about parcel %s", customer.id, parcel_id)
        if customer.phone is None:
            return
        try:
            self._sms.send(customer.phone, f"Parcel {parcel_id} arrives today.")
        except Exception:
            logger.exception("could not text customer %s about parcel %s", customer.id, parcel_id)
