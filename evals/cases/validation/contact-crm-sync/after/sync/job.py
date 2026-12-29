import logging
from datetime import datetime, timezone

from sync.db import mark_synced, pending_page

logger = logging.getLogger(__name__)

PAGE_SIZE = 200


def run(conn, crm) -> int:
    """Sends every contact the CRM does not have yet and returns how many it sent."""
    sent = 0
    offset = 0
    while True:
        contacts = pending_page(conn, PAGE_SIZE, offset)
        if not contacts:
            break
        crm.upsert([dict(contact) for contact in contacts])
        mark_synced(conn, [c["id"] for c in contacts], datetime.now(timezone.utc).isoformat())
        sent += len(contacts)
        offset += PAGE_SIZE
        logger.info("sent %d contacts so far", sent)
    logger.info("finished: sent %d contacts", sent)
    return sent
