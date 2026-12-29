# Notebooks API

- Run `npm test` before you say a change is done.
- Query the database only through `src/db.ts`, with values passed as parameters.
- Every change to `db/schema.sql` needs a numbered file in `db/migrations/` that makes the same
  change. Deployed databases are only ever updated by migrations.
- A query that reads or changes a notebook also filters on its owner.
