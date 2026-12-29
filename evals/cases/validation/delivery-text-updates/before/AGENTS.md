# Working on this repository

- Python 3.11, formatted with black. Run `pytest` before committing.
- Never write a customer's phone number, email address or street address to the logs, at any
  level. They are shipped to an outside log service. Log the customer's id instead.
- Handlers in `delivery/dispatch.py` must not raise: a failed notification never stops a
  delivery.
