# Contributing to UQA Engine

Thanks for considering a contribution. This document explains the gates every change has to clear, the conventions the codebase follows, and where new code lives.

## Contributor licensing

UQA Engine development sources and releases beginning with 0.6.2 are distributed under Apache-2.0. Earlier releases retain their distributed terms, as described in [LICENSING.md](LICENSING.md). Cognica must have sufficient rights to distribute every accepted contribution under the project license and any separately agreed terms.

External copyrightable contributions of code or documentation require a contributor agreement accepted by Cognica. The execution workflow and final agreement are not yet published, so such contributions will not be merged until that process is available. Issues, bug reports, design discussion, and non-copyrightable factual corrections remain welcome. See [CONTRIBUTOR_POLICY.md](CONTRIBUTOR_POLICY.md) for the complete policy and the public-core commitment.

The master plan in [`docs/plans/0001-uqa-engine-implementation-plan.md`](docs/plans/0001-uqa-engine-implementation-plan.md) is the source of truth for staged deliverables and explicit deferrals. Read the relevant section before starting work on a new crate or operator.

## AI assistance

AI-assisted contributions are permitted under [AI_POLICY.md](AI_POLICY.md). Disclosure of AI use is optional. Follow its PostgreSQL compatibility, UQA semantic preservation, feature-proof, and maintainer-judgment requirements.

## Local gates

Install the repository hook with `bash scripts/install-git-hooks.sh` once per clone. It sets the local `core.hooksPath` to `.githooks` and refuses to replace an existing custom hook configuration. The pre-commit hook checks the exact staged Cargo manifests, lockfile, targets, source paths, and dependency policy in an offline snapshot, so unstaged edits cannot mask an invalid commit. Runtime, build, platform-specific, and transitive workspace dependencies are checked. Provider-independent crates cannot declare forbidden database drivers, including through another workspace crate or a renamed Cargo dependency. Development-only fixture dependencies are excluded from the runtime graph. CI runs the same checker against the committed tree.

Every change has to clear all of:

```sh
bash scripts/check-public-repository-hygiene.sh
python3 scripts/check-integration-test-harnesses.py
python3 scripts/check-workspace-dependencies.py
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo doc --workspace --no-deps --locked     # rustdoc warnings are errors
cargo deny --workspace check         # cargo install cargo-deny --locked
cargo bench --workspace --no-run --locked     # benches must compile, run is opt-in
```

PR pushes run only the fast repository-hygiene and formatting gate. Once review changes are complete and the final commit is pushed, run `bash scripts/run-premerge-ci.sh`; it binds the exact remote pull-request HEAD to a temporary tag, always dispatches the change-aware pre-merge gate, dispatches JavaScript/WebAssembly or Python smoke tests only when their own surfaces changed, and removes the tag after GitHub accepts the runs. Rust-affecting changes run tests, clippy, MSRV, documentation, and dependency policy in parallel; pushes to `main` that change Cargo manifests, the lockfile, Rust toolchain or Cargo configuration, or the pre-merge workflow seed reusable main-scoped target caches, while temporary-tag pre-merge runs restore those caches without saving disposable tag-scoped copies. Release builds, analytical benchmarks, and all-platform package matrices remain available in `full-ci.yml` or the release workflow instead of blocking every merge. Nori allocation/output checks and Docker reference regeneration remain required; paired SQL/session and cancellation timing runs belong to explicit Full CI or their standalone benchmark workflows. Shared-runner timing observations do not establish performance acceptance. A red selected check is a hard block, and any later push requires one new run for the new HEAD.

`scripts/run-premerge-ci.sh` requires a clean tracked tree, a non-`main` checkout for an open pull request in the canonical repository, and a local HEAD matching the remote pull-request HEAD; use `--dry-run` to inspect selection without dispatching and `--force` to repeat a successful or in-progress run.

If a clippy lint surfaces something legitimately user-driven, prefer fixing the root cause over adding `#[allow(clippy::...)]`. The `#[allow]` form is acceptable only with a `// reason: ...` comment and only at the smallest scope that silences it.

## Conventions

### Naming

Use the spelling from the owning project or specification for technical names, product names and initialisms. Preserve it in prose and in each component of a project-defined identifier. Follow the language convention for all-lowercase and all-uppercase identifiers.

### Comments

Default to writing no comments. Add one only when the _why_ is non-obvious: a hidden constraint, a subtle invariant, a workaround for a specific bug, behavior that would surprise a reader. If removing the comment wouldn't confuse a future reader, don't write it. Don't explain _what_ the code does — well-named identifiers already do that. Don't reference the current task, fix, or callers ("used by X", "added for the Y flow", "handles the case from issue #123") — those belong in the PR description and rot as the codebase evolves.

### File scope

One main type per file. Helper types, free functions, and `#[cfg(test)] mod tests` blocks are fine alongside the main type; two top-level pub structs that each warrant their own file should each get one.

### ASCII only

Source code, doc comments, and committed text use ASCII characters only. Use `->` not `->`, `==` not `==`, plain quotes not "smart" ones. Mermaid is the diagram tool of choice for design docs; do not use ASCII art.

### Markdown paragraphs

Keep each prose paragraph on one physical line. Use blank lines only between paragraphs and structural newlines for headings, lists, tables, block quotes, and fenced code; do not hard-wrap paragraph text.

### Workarounds

The codebase does not ship workarounds, stopgap patches, or backwards-compatibility shims. If you find yourself about to describe a change as short-lived, step back and fix the root cause instead. If the root cause is genuinely out of scope, file an issue and link to it from the PR.

## Tests

The project uses `proptest` to exercise algebraic invariants from the master plan across generated inputs. New algorithmic code must include property tests for the relevant invariants as well as focused regression cases. Finite test runs do not prove a law for all inputs; product feature additions also require the written algebraic proof described in [AI_POLICY.md](AI_POLICY.md#prove-feature-additions).

| Concern | Where it lives |
| --- | --- |
| Per-function unit tests | `crates/<crate>/src/<file>.rs` under `#[cfg(test)] mod tests` |
| Property tests | `crates/<crate>/tests/<area>.rs` (module of the crate's consolidated harness) |
| Cross-crate integration | `crates/uqa-engine/tests/<area>.rs` |
| Robustness fuzz (proptest-driven, runs in `cargo test`) | `crates/<crate>/tests/<area>_fuzz.rs` |
| libfuzzer fuzz (nightly cron) | `fuzz/fuzz_targets/<name>.rs` |
| SQL golden replays | `tests/parity/sql_golden_fixture.json` + `crates/uqa-engine/tests/sql_golden*.rs` |
| BEIR-style relevance gates | `tests/parity/beir_fixture.json` + `crates/uqa-engine/tests/beir_fixture.rs` |

A property test that catches a real bug should land in the same PR as the fix. Reference the bug in the commit message.

Integration test source files are modules, not independent Cargo targets. Add a new source to `tests/integration.rs`; engine tests belong in the matching `tests/engine_*.rs` resource domain. Keep TPC-H separate because it loads the complete fixture. The integration harness coverage check rejects unregistered or duplicate top-level test sources. A module can still be selected directly, for example:

```sh
cargo test -p uqa-sql --test integration parser_fuzz::
cargo test -p uqa-engine --test integration queries::sql_joins::
```

Do not add a new Cargo test target merely to isolate a module during development. Use the module filter above; a separate target requires a real process-level fixture or lifecycle boundary that cannot share its harness without changing semantics.

### Performance changes

Performance work must preserve an exact correctness gate and measure an optimized package-scoped executable. For the PostgreSQL 18 TPC-H-derived fixture, run:

```sh
cargo test -p uqa-engine --test integration sql_tpch::
cargo build --release -p uqa-engine --example tpch_runner --locked
target/release/examples/tpch_runner --iterations 201
```

For vector-index performance or quality changes, run the consolidated persistent-SQL exact-ground-truth suite. Its default `standard` profile uses 100,000 128-dimensional rows; use `smoke` only for implementation checks and `large` for the explicit one-million-row scale run:

```sh
bash scripts/run-vector-search-benchmark.sh
```

For hybrid relevance, run the consolidated persistent-SQL BEIR suite. Install the pinned dependency from `benchmarks/beir/requirements.txt` once; the runner then verifies and caches the SciFact archive and pinned MiniLM model, regenerates embeddings only when their identity changes, and gates all 300 test queries:

```sh
bash scripts/run-beir-benchmark.sh
```

The vector reporter requires a persistent SQLite identity, database reopen before every phase, `Engine::sql` queries, and SQL index lifecycle statements; it then gates recall, top-1 accuracy, result completeness, and shared cosine-score accuracy before accepting Criterion latency, throughput, and one-shot SQL construction measurements. The BEIR reporter independently requires pinned real data and embeddings, persistent SQLite, SQL load and index DDL, reopen, SQL-only text/vector/hybrid queries, absolute NDCG/MAP/Recall floors, and hybrid improvement over the best single signal. Update the matching manifest, methodology README, and [`docs/design/performance.md`](docs/design/performance.md) whenever either workload identity, parameters, metric definitions, estimator, or measured boundary changes.

Record the statistic, iteration count, hardware class, toolchain, fixture identity, and whether compared runs were interleaved. Do not present a debug build, a `--quick` estimate, a sum of medians, or a non-interleaved cross-engine ratio as a regression gate. Update [`benchmarks/tpch/README.md`](benchmarks/tpch/README.md) and [`docs/design/performance.md`](docs/design/performance.md) when a measured execution boundary changes.

`prop_assert_eq!`'s format string does not support captured-variable syntax (`{var:?}`) — pass values as positional arguments. `Strategy::new_tree(...).current()` from inside a `proptest!` block bypasses proptest's case generator and shrinker; use `prop_flat_map` to tie multiple strategies together at the strategy level.

## Adding a new crate

The workspace lives under `crates/`. New crates follow the existing shape:

1. `crates/<name>/Cargo.toml` with `version.workspace = true`, `edition.workspace = true`, `license.workspace = true`, `readme = "README.md"`, `exclude.workspace = true`, and `[lints] workspace = true`. Binding crates that belong on PyPI or npm also set `publish = false`. Do not declare `license-file` alongside the SPDX `license` field, and do not inherit `readme` from the workspace because that path resolves against the workspace root.
2. `crates/<name>/src/lib.rs`.
3. Add `crates/<name>` to the `members` list in the root `Cargo.toml`.
4. Add a workspace-internal `[workspace.dependencies]` entry of the form `uqa-foo = { version = "0.7.0", path = "crates/uqa-foo" }` so other crates can depend on it via `workspace = true` without a wildcard pin (cargo deny will reject wildcards).
5. Run `python3 scripts/sync-crate-legal-files.py` so a publishable crate carries `LICENSE`, `LICENSING.md`, and `LICENSE-NOTICE.md`. The imported `uqa-pg-query` and `uqa-pg-regex` crates keep their upstream licenses: MIT and libpg_query for the parser, and the PostgreSQL, Henry Spencer, and Tcl licenses for the regular expression engine.
6. Document the new crate and its dependency boundary in `docs/design/architecture.md`; keep the repository `README.md` focused on user-facing capabilities and entry points.

## Commit messages

Commits are small and topic-focused. The first line is imperative ("Add ...", "Fix ...", "Refactor ..."), under 70 characters, and followed by a blank line. The body explains the _why_ and any relevant context that would not be obvious from the diff. Reference the master-plan section number when the change implements a named algebraic invariant or staged deliverable.

If a single PR introduces several logically distinct changes (for example, an implementation change plus a separate test harness), split it into multiple commits along the natural seams. The session-bundling commits in the initial 0.1.0 push are an example of how to structure that split: implementation, parity infrastructure, docs, benches, integration tests, property tests + fuzz.

## Pull requests

Before opening a pull request, confirm that the contribution is one of the [types that do not require an agreement](CONTRIBUTOR_POLICY.md#contributions-that-do-not-require-an-agreement) or is covered by a contributor agreement accepted by Cognica.

- Finish validation, merge, and cleanup of the current pull request before opening the next one. Do not stack pull requests.
- Branch off `main` for every change.
- Keep the PR scope focused; reviews are easier when each PR has one reason to exist.
- The PR description should mention which gates were run locally and call out anything that needs reviewer attention (intentional divergences from upstream, performance trade-offs, deferred follow-ups).
- Squash-merge is the default; if the PR has a non-trivial multi-commit history that aids review, prefer rebase-merge.

## Filing bugs

Bug reports should include a minimal reproduction. Where a property test or fuzz target catches the bug, attach the proptest regression file (`tests/<area>.proptest-regressions`) so reviewers can replay the exact failing seed.
