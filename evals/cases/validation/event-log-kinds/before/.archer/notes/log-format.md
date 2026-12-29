---
scope: src/log/**
type: invariant
tags: [storage, format]
---
Each record of a `.trail` file starts with one byte, the position of its kind in `Kind::ALL`.
Users keep these files for years and there is no version number in them, so a kind never
changes its position. New kinds go at the end.
