import smtplib
from email.message import EmailMessage


class Mailer:
    def __init__(self, host: str):
        self._host = host

    def send(self, to: str, subject: str, body: str) -> None:
        message = EmailMessage()
        message["From"] = "parcels@example.com"
        message["To"] = to
        message["Subject"] = subject
        message.set_content(body)
        with smtplib.SMTP(self._host, timeout=10) as server:
            server.send_message(message)
