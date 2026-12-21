import os

from delivery.dispatch import Dispatcher
from delivery.mail import Mailer
from delivery.sms import SmsGateway


def build_dispatcher() -> Dispatcher:
    return Dispatcher(
        mailer=Mailer(os.environ["SMTP_HOST"]),
        sms=SmsGateway(os.environ["SMS_URL"], os.environ["SMS_TOKEN"]),
    )
