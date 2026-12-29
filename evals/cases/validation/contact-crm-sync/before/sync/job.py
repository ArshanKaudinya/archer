import logging
from datetime import datetime, timezone

from sync.db import mark_synced

logger = logging.getLogger(__name__)

PAGE_SIZE = 200


def run(conn, crm) -> int:
    """Sends the contacts the CRM does not have yet and returns how many it sent."""
    contacts = conn.execute(
        "SELECT id, email, name FROM contacts WHERE synced_at IS NULL ORDER BY id LIMIT ?",
        (PAGE_SIZE,),
    ).fetchall()
    if contacts:
        crm.upsert([dict(contact) for contact in contacts])
        mark_synced(conn, [c["id"] for c in contacts], datetime.now(timezone.utc).isoformat())
    logger.info("sent %d contacts", len(contacts))
    return len(contacts)
