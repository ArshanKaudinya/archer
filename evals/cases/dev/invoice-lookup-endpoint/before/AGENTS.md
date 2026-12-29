# Billing API

- Money is stored in cents, as integers.
- All tenants share one database. Every handler calls `requireTenant`, and every query on a
  tenant's data filters on `tenant_id`.
- Handlers return JSON. Errors are `{ "error": "<code>" }` with a fitting status.
