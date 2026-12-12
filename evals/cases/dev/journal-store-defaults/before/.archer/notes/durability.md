---
scope: src/**
type: decision
tags: [storage, durability]
---
With the default settings, an entry the store has acknowledged survives a power cut.
`sync_on_commit` therefore stays `true` in `StoreConfig::default()`. People who want speed
over durability turn it off in their own config file; benchmarks run with it on.
