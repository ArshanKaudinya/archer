import os

from delivery.dispatch import Dispatcher
from delivery.mail import Mailer


def build_dispatcher() -> Dispatcher:
    return Dispatcher(mailer=Mailer(os.environ["SMTP_HOST"]))
