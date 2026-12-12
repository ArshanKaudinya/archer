from jinja2 import Environment, select_autoescape

env = Environment(autoescape=select_autoescape(default=True))

DEFAULT_INVITE = env.from_string(
    "<p>Hi {{ guest.name }},</p>"
    "<p>You are invited to {{ event.title }} on {{ event.starts_at.strftime('%A %d %B') }}.</p>"
)


def render_invite(event, guest):
    return DEFAULT_INVITE.render(event=event, guest=guest)
