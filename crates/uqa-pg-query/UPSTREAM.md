# uqa-pg-query upstream pin

This crate is an imported snapshot of the UQA Engine PostgreSQL 18 parser chain.

- Wrapper: `https://github.com/jaepil/pg_query.rs` at `f088617c84f49f144361caa3ef2d51f42966b8d1`
- C library: `https://github.com/jaepil/libpg_query` at `d1a82b9746805d4b5420f029ee637930b06de2ca`

The parser retains explicit PL/pgSQL collation names as separate identifiers, including quoted names. The Rust wrapper decodes recursive PostgreSQL messages with an explicit stack shared by both SQL parsing entry points. [Native parser change](https://github.com/jaepil/libpg_query/pull/7) and [Rust wrapper change](https://github.com/jaepil/pg_query.rs/pull/12).

PL/pgSQL selects the handler context from the resolved return type OID in `pg_proc`. Ordinary functions can return a user-defined type named `trigger` or `event_trigger` in both validation and execution modes. [Native parser change](https://github.com/jaepil/libpg_query/pull/6) · [Rust wrapper change](https://github.com/jaepil/pg_query.rs/pull/11)

The compiled PL/pgSQL tree includes declared record type OIDs, implicit function and exception datum numbers, and trigger promise operations. These identify the declaration selected even when a nested variable has the same name. [Native parser change](https://github.com/jaepil/libpg_query/pull/5) and [Rust wrapper coverage](https://github.com/jaepil/pg_query.rs/pull/10).

The maintained PostgreSQL 18.4 pin corrects raw-tree, PL/pgSQL, list-comparator and generated Protobuf descriptor callback types without changing the parser version or schema. Allocator caches and top contexts have native thread-exit ownership through POSIX pthread keys or Windows FLS callbacks; explicit exit drains caches after context deletion and permits reinitialization. The owning changes are tracked in [libpg_query PR #4](https://github.com/jaepil/libpg_query/pull/4), [pg_query.rs PR #7](https://github.com/jaepil/pg_query.rs/pull/7), [pg_query.rs PR #8](https://github.com/jaepil/pg_query.rs/pull/8), and [pg_query.rs PR #9](https://github.com/jaepil/pg_query.rs/pull/9). Zero-field Protobuf messages unpack without NULL-pointer arithmetic. Public typed Protobuf initializers, the runtime version and Rust APIs remain unchanged. [pg_query.rs PR #8](https://github.com/jaepil/pg_query.rs/pull/8) gates optional parser utilities (`deparse`, `fingerprint`, `normalize`, `summary`, `split`, and `serde`, all enabled by `default`) behind Cargo features while leaving `parse`, `parse_plpgsql`, `scan`, and the AST/protobuf types available without those features, and adds `strip_locations` AST location stripping; [pg_query.rs PR #9](https://github.com/jaepil/pg_query.rs/pull/9) fixes multi-line generic traversal and clears all PostgreSQL 18 `ParseLoc` offset fields in `ClearLocations`.

The wrapper is MIT. `libpg_query` is BSD-3-Clause and includes PostgreSQL server source under the PostgreSQL license. See `LICENSE` and `LIBPG_QUERY-LICENSE`.

The package name is `uqa-pg-query` because crates.io already has `pg_query`. The library name remains `pg_query` so UQA Engine compiler code keeps `use pg_query::...`.

Do not edit imported sources to change parser behavior. Review and test parser updates in the two upstream repositories first, then run:

```sh
python3 scripts/sync-uqa-pg-query.py --source PATH_TO_CHECKED_OUT_WRAPPER
```

The sync script reads the wrapper and library revisions from [the PostgreSQL 18 compatibility manifest](../../tests/parity/pg18/manifest.json) and verifies both checkouts before importing them. It removes the obsolete Clippy compiler-plugin attributes from `build.rs` and normalizes imported Rust sources with the workspace-pinned rustfmt before writing `SHA256SUMS`; the checksums therefore describe this deterministic build adaptation and post-rustfmt snapshot rather than the upstream files byte for byte. Clippy runs through the workspace's toolchain command and is not a crate dependency. No parser behavior is changed by these adaptations. CI verifies both the checksums and workspace-wide rustfmt. A parser update must change the recorded revisions in this file, the script constants, and the checksum list in the same change.
