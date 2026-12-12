---
scope: ledger/**
type: invariant
tags: [money, ledger]
---
`accounts.balance_cents` is a cached sum of the account's rows in `entries`. Every insert
into `entries` changes `balance_cents` by the same amount, in the same transaction.
Statements and overdraft checks read the cached balance and never sum the entries.
