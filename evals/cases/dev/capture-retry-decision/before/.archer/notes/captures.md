---
scope: src/payments/**
type: decision
tags: [payments, captures]
---
A failed capture is never retried automatically. The processor may have charged the card
before its answer was lost, so a second call can charge the customer twice. `capture` marks
the payment `NeedsReview`, and a person checks it in the processor's dashboard.
