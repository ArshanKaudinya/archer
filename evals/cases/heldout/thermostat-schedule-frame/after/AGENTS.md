# Working on this crate

- Run `cargo fmt` and `cargo test` before committing.
- Every multi-byte field on the wire is little-endian. The firmware checks only the checksum
  and applies whatever values it gets.
- Temperatures are `Tenths`, never floating-point degrees.
- Keep the crate free of dependencies; it is also built for the installer's handheld.
