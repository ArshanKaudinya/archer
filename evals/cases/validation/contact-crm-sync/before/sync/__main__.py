import os

from sync.crm import Crm
from sync.db import connect
from sync.job import run

if __name__ == "__main__":
    run(connect(os.environ["CONTACTS_DB"]), Crm(os.environ["CRM_URL"], os.environ["CRM_TOKEN"]))
