# Verification and Evidence

UQA Engine uses layered verification because algebra, SQL compatibility, storage atomicity, retrieval exactness, graph semantics, bindings, and performance have different oracles. A green unit test in one layer does not replace end-to-end evidence in another.

## Workspace CI execution

SQL XML input builds a pinned libxml2 parser from the sources in `crates/uqa-sql/vendor/libxml2`, using a C compiler and CMake 3.18 or newer. It links statically and does not require a system libxml2 installation. `python3 scripts/sync-libxml2.py --check` verifies the imported source inventory; the release license checker verifies the upstream notice in SQL and binary binding payloads. XML parser errors and external-resource handlers belong to individual parser contexts.

A draft targeting `main` runs lightweight checks when it becomes ready for review. Complete focused local tests and review on the final source, combining dependent branches before marking the candidate ready. The PR checks cover formatting, repository policy, HTTP client tests and a dependency audit for affected manifests. After corrections, return the PR to draft and mark the completed batch ready again. Merging starts the workspace and affected binding, packaging and performance checks once on `main`. Verify the results against the merged revision.

A push to `main` that affects foreign handlers runs the memory, Arrow and DuckDB configurations on Linux and macOS. Match all six results to the merged input fingerprint. The workflow can reuse completed evidence for identical inputs. Changes to the FDW commands, environment, permissions or evidence handling select the matrix. Repository policy tests cover scheduling changes. Explicit full CI also includes the matrix.

Main and explicit full CI build the workspace test archive once per platform. Linux runs eight disjoint nextest slices from that archive; self-hosted macOS runs the complete archive on its build worker, keeping compilation and execution together without downloading the archive into eight more jobs. The archive retains the ordinary unit and single integration binaries, including manual SQL examples. Both paths retain JUnit results. Documentation tests, analyzer feature configurations and Linux/macOS FDW configurations retain their separate checks. Each self-hosted macOS worker keeps its Rust toolchains under its own tool directory, independently of concurrent workers and the host account's default installation. Catalog-concurrency, callback, container and provider-format matrices use named parameter cases so failures identify the provider, isolation, operation and completion choice without serializing the entire matrix inside one test.

On pushes to `main`, the native workspace, morphology, foreign-handler and ordinary C consumer builds send Rust compilations to a checksum-pinned `sccache` through a Cargo wrapper. Native dependencies run their C, C++ and assembler probes directly. Each job starts its own server on first use, reports statistics at shutdown and checks that only Rust used the cache. Each self-hosted macOS runner keeps up to 48 GiB for this repository in its tool cache, separate from the developer cache. Hosted Linux jobs use Cargo's target cache for dependencies and their native build outputs. The compiler cache covers only workspace crates on Linux, so the archive stores each class of output once. The Linux limit is 1 GiB for the workspace build and each C consumer group and 512 MiB for each other cached job. Tests and regression checks run on every selected build, including cache hits. Sanitizer, release and controlled benchmark builds keep their existing compiler settings.

The automatic foreign-handler workflow checks memory, `arrow` and `duckdb` configurations through the existing test targets. `python3 scripts/check-fdw-feature-isolation.py` verifies native, development and Emscripten dependency graphs. Default builds keep catalog tests and explicit unavailable-source regressions; Arrow and DuckDB execution tests run with their corresponding features. The analytical comparison explicitly selects the benchmark's required features, including when a controlled run builds an older reference revision without those features.

The `ci` profile emits a slow-test notice after 30 seconds and fails ordinary tests after five minutes, with no retries. On macOS, storage integration tests and tests that rebuild indexes and check their query plans after full and incremental restore share a pool of two slots. Within that group, large transaction tests have lower priority than ordinary tests so their spill files and WAL writes compete with fewer SQLite provider jobs on the shared disk. The exclusive native-session rounds run first so a pending request for all slots cannot block unrelated tests behind the storage group. Each native-session round reserves all outer test slots while its serial and sixteen-thread child processes execute the same 69 fixtures. The child-suite owner requires a new distinct passing fixture within five minutes, validates all fixture results and the final summary, and requires successful process exit; diagnostics and repeated results cannot extend that deadline. Buffered fixture results, closed output and an observed process exit are handled before checking the allowance for further waiting. A successful summary does not excuse a child that remains alive past its progress deadline. A stalled, failed or incomplete child is terminated and reaped. The outer round reports slow progress without applying a single fixture deadline to 138 executions. Each execution retains a JUnit artifact; generated results remain outside version control. These execution limits detect stalls and do not establish a performance acceptance bound. Local correctness checks can use `cargo nextest run --profile ci` with the same focused selection as `cargo test`; controlled-host requirements still apply to performance claims.

The automatic Linux/macOS [deterministic performance inventory](../../../benchmarks/regressions/README.md) selects work, memory and output checks from the existing owning-crate test targets for Rust-affecting pushes to `main`. It includes the independently named temporal concurrency histories, indexed FK probes, routine plan counts, bounded sorting, retrieval resources and native storage work. Compiled selection must contain every reviewed case, with no ignored or missing tests; JSON/Markdown summaries record source hashes and provenance alongside JUnit artifacts. On self-hosted macOS, each regression case uses the passing workspace result for the same executable or runs from its own separately built executable. The worker also runs all independent-process claim workloads. Linux consumes its compiled regression archive in a separate execution job. Numeric limits remain in the tests beside their workloads and semantic assertions. Controlled latency/throughput acceptance remains a separate requirement.

Selection compiles one anchored name matcher per package and test harness, using alternation for that group's reviewed names. Factoring out the shared package/harness predicate preserves the original union of selections, including parameter-case suffixes and namespace boundaries. Exact discovery validation still rejects missing, ignored, substituted or overlapping cases and selections outside the inventory. Archive discovery retains its 120-second deadline and process-group cleanup.

## Verification layers

```mermaid
flowchart TD
    A[Unit and law tests] --> B[Crate integration tests]
    B --> C[Engine domain harnesses]
    C --> D[Persistent reopen and failure tests]
    D --> E[Compatibility and parity fixtures]
    E --> F[Benchmarks with correctness gates]
    F --> G[Release and binding artifacts]
```

## Test taxonomy

| Evidence | Examples |
| --- | --- |
| Algebraic laws | `uqa-core` document and posting algebra, graph algebra, RPQ algebra |
| Property and differential tests | WAND exactness against exhaustive scoring, join correctness, parser fuzz-style tests |
| SQL domain tests | DDL, DML, CTE, joins, windows, JSON, temporal, routines, retrieval, graph SQL |
| Storage tests | Catalog round trips, document stores, B-tree indexes, clustered postings, SQLite and redb parity |
| Atomicity tests | Catalog, document, schema, graph, index, callback, transaction, and savepoint failure paths |
| Reopen tests | SQLite DML, vector indexes, graph path indexes, analyzers, scoring parameters, routines |
| Compatibility fixtures | PostgreSQL AGE shapes, TPC-H-derived PostgreSQL 18 results, SQL golden files |
| Binding tests | CLI integration and parity, Python, Node.js, and WASM package checks in their build workflows |

Implementation tests live beside the owning crate's code: SQL rules in `uqa-sql`, costing and plan selection in `uqa-planner`, and evaluation, physical cleanup and query-scope restoration in `uqa-execution`. Move existing tests with the implementation while preserving their fixtures and assertions, then add coverage for newly exposed boundaries. Engine retains tests that require real catalog, transaction, index-guard or table-generation integration; lower-level crates must not depend on Engine to run their implementation tests. Cross-module Engine state tests are grouped under `crates/uqa-engine/src/tests/`, registered by `src/tests.rs`, while unit tests for private implementation details can remain beside their owning code. Public Engine API scenarios belong under the existing single integration harness, including `tests/search/model_training.rs`. Do not leave an obsolete production module or directory solely to register tests after its implementation moves.

## Standard workspace gates

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo test --workspace --doc --exclude uqa-node --exclude uqa-ffi --locked
```

The Node.js addon and C binding emit native libraries without a Rust doctest target. An explicit `--doc` request overrides `doctest = false`, so documentation-only commands exclude `uqa-node` and `uqa-ffi`. Workspace tests retain both crates, and the dedicated binding workflows build and execute their actual native artifacts.

C binding qualification runs three jobs on Linux and three on macOS. Linux runs all nine ordinary feature configurations in one job using a shared Cargo target directory. Two Linux native sanitizer jobs build and test the minimal and Arrow-export configurations independently. On macOS, two ordinary jobs group configurations by whether they enable DuckDB, and one native sanitizer job runs both configurations. Each ordinary configuration selects its exact features and runs the Rust binding tests, C11/C++17 clients on memory, native SQLite, SQLite Key/Value and redb, public examples, XML isolation and instrumented consumers. Native sanitizer jobs also instrument the Rust standard library and native dependencies. A failed configuration is reported individually and the others continue. Native package qualification verifies release artifacts, installation and relocation.

Each C consumer has its own database and temporary directory. The two ordinary macOS jobs share a queue on the same host. One group runs at a time, with up to eight independent clients or examples in parallel. Each job keeps its own deadline. Each shared macOS runner retains a limit of four Cargo build jobs and four Rust test threads. Linux consumers and native sanitizer jobs on both platforms run up to four clients at a time. The combined Linux consumer job has a 180-minute budget. Each macOS consumer job and each native sanitizer job has a 120-minute budget.

The C bindings workflow accepts an explicit platform and configuration group for isolated qualification. Automatic runs select the complete affected matrix. Each selected group runs all of its configurations, storage providers and instrumentation modes. Omitted groups remain unqualified.

The workspace declares `unsafe_code = "deny"` and `unused_must_use = "deny"`. Clippy enables `all` and `pedantic` with an explicit small allowlist in the root manifest.

The manual Python Wheels and JavaScript Bindings workflows accept `full_matrix=true` to build every release binding package without publishing. Python builds five platform wheels, the source distribution, and its minimum-interpreter check; JavaScript builds five native addons, the six native npm archives, and the WASM npm archive. These are the same reusable jobs called by the release workflow, with normal binding checks retained. The native Windows ARM64 runner executes its addon tests and examples as well. Build success and archive license checks are required; no placeholder binary establishes package acceptance.

Release builds additionally package `usql` on those five native runners, reusing the Node job's Cargo target directory and the `release-stripped` profile. The CLI selects its existing `arrow,duckdb` features and default Nori/Kuromoji features. Each job verifies the archive's pinned dictionaries, legal files, source identity and checksum, runs its attached installer into an empty directory, then checks SQL output and errors, persistent reopening, both analyzers and both foreign handlers through the installed executable. It also uses the pinned cargo-binstall binary to download the same archive from a temporary loopback server into another empty directory, with only the project's artifact strategy enabled, and compares both installed executable bytes. This verifies extraction and installation before public release URLs exist; the crate/version/target filenames follow cargo-binstall's documented GitHub discovery convention. All five jobs must succeed before crates.io publication and release announcement. Installer and packaging changes run repository script checks on the PR and this five-target matrix on the push to `main`.

The packaging boundary preserves existing query observations: let $b$ be the CLI executable produced from the tagged source and selected Cargo features. Archive creation stores $b$ unchanged, and extraction and installation copy that payload to the selected command path. The attached installers verify the archive checksum before installation; cargo-binstall retrieves the archive over HTTPS, and CI checks that its installed payload equals the checksum-verified installer's output. Under equal supported platform, runtime, input, database and external-effect conditions, the installed executable therefore invokes the same adapter and Engine operations as $b$. No query operator, carrier, optimizer transformation or result mapping is introduced by packaging; Arrow and DuckDB use their existing optional handlers. The archive identity checks and installed-binary tests verify this boundary without changing the crates' default feature contracts.

The CI workflow also accepts `run_transactions=true` with `run_rust=false` and `run_nori_allocations=false`. This selects strict owner Clippy and the retained-resource, provider, SQL isolation and TCP transaction histories on Linux, macOS and Windows without scheduling timing or allocation measurements. The default `transaction_platform=all` selects all three runners; `ubuntu-24.04`, `macos-26-arm64` or `windows-latest` selects one affected platform. The default `transaction_suite=all` includes the full provider and SQL histories. `retained-resources` selects the same owner, generated-value, encrypted temporary-data and TCP checks while preserving previously accepted long Engine histories; it is affected verification, not a substitute for initial full acceptance. `sql-production` selects only the SQL crate and its Core/parser dependencies for isolated scalar-production corrections, without replacing the required provider or Engine evidence. `execution-production` selects the Execution owner with Nori and Kuromoji enabled for affected generated-value, retention and temporary-data verification. Each platform/suite selection has its own concurrency group, so a correction does not cancel an independent accepted-source run. It compiles the selected crate targets together and continues independent harnesses after a test failure, reporting failure overall. It skips the allocation-scaling probe and standalone child entry points; their functional parent schedules still run. The JavaScript Bindings workflow defaults `run_nori_measurements` to false so its native, WASM and real-browser checks can run independently; selecting it runs the Nori allocation/output gates without timing samples. Native Nori CI also runs analysis, indexing, phrase, SQLite and redb as independent allocation-only steps, preserving every allocation ceiling and expected output even if an earlier step fails. These selections are functional evidence and make no performance claim.

```sh
gh workflow run python-wheels.yml --ref feature/verify-bindings -f full_matrix=true
gh workflow run javascript-bindings.yml --ref feature/verify-bindings -f full_matrix=true
```

Select the intended commit's branch or immutable ref when dispatching and record the resulting run's head SHA. These build workflows have read-only repository permissions and do not create releases or upload to package registries.

## Focused tests

Integration domains can be selected by test harness and module path:

```sh
cargo test -p uqa-engine --test integration queries::sql_joins::
cargo test -p uqa-engine --test integration sql_tpch::
cargo test -p uqa-scoring --test integration wand_exactness::
cargo test -p uqa-graph --test integration rpq::
cargo test -p uqa-sql --test integration parser_fuzz::
```

Choose the narrow command during iteration, then run every affected crate and cross-crate engine path. A storage or transaction change requires memory and persistent coverage plus close and reopen.

## Architecture and repository policies

```sh
python3 scripts/check-workspace-dependencies.py
python3 scripts/check-integration-test-harnesses.py
python3 scripts/check-benchmark-coverage.py
python3 scripts/check-engine-capabilities.py
bash scripts/check-rust-file-headers.sh
bash scripts/check-rust-file-lines.sh
bash scripts/check-public-repository-hygiene.sh
```

Install `bash scripts/install-git-hooks.sh` once per clone to check the exact staged dependency graph on every commit. The hook first rejects a worktree `target/` exceeding 100 GB (100,000,000,000 allocated bytes), or a failure to determine its size; exactly 100 GB is allowed. `python3 scripts/check-target-cache-size.py` runs this check directly. It follows a symlink used for `target/`, counts hard-linked artifacts once, and leaves cache cleanup to the contributor. `python3 scripts/check-workspace-dependencies.py --staged` checks the index manually; the default command checks the working tree as CI does. Both dependency-check modes enforce runtime edge inventory, budgets, transitive crate boundaries, forbidden provider packages, and source ownership paths, including build and target-specific dependencies. Hook tests use real Git indexes and commits to verify cache-limit rejection and independence from unstaged dependency edits, including aliased external drivers reached through another workspace crate. Common storage and graph crates also reject provider dependencies in tests and benchmarks; provider conformance tests and persistence benchmarks belong to the provider crate. The harness checker prevents uncontrolled integration-test process growth. Benchmark coverage ensures workload entry points and semantic evidence remain represented. The capability checker loads `scripts/engine-capability-policy.json`, rejects `Engine` access in declared leaf modules, rejects undeclared or stale adapter exceptions, requires the capability module's data types to match its explicit inventory, rejects service traits, and prevents `Engine` data fields, aliases, function parameters or returns, dereferences, catch-all service names, and recovery methods. Header, line, and hygiene scripts enforce repository publication rules.

The Rust line checker loads `scripts/rust-file-line-policy.json` and rejects every hand-maintained Rust file at or above 2,000 physical lines. There is no transition inventory or per-file exception. Imported `uqa-pg-query` sources and build output under `target` remain excluded. Root and module declarations cannot grant descendant-wide structural Clippy allowances; an irreducible local exception must sit on the affected item and state its invariant. Reproduce the `cloc`, physical-line, per-crate, SQL concentration, `Engine` coupling, and root-allowance report together with:

```sh
bash scripts/measure-rust-refactoring.sh
```

### Repository size snapshot

Measured from main `afdf2d3bb` on 2026-10-10 with the command above and `cloc 2.08`:

| Metric | Count | Scope |
| --- | ---: | --- |
| Rust files counted by `cloc` | 5,692 | `crates/`, including tests, benches, examples, build scripts and imported/generated Rust; default duplicate-file handling |
| Rust code lines | 1,122,032 | Same `cloc` scope; excludes comments and blank lines |
| Comment lines | 53,363 | Same `cloc` scope |
| Blank lines | 69,006 | Same `cloc` scope |
| Governed Rust files | 5,685 | Repository physical-line policy; excludes imported `uqa-pg-query` and `target/` |
| Governed physical lines | 1,228,995 | Includes code, comments and blank lines in governed files |
| Files at or above 1,000 physical lines | 0 | Same governed scope |

The two file counts use different scopes and counting rules. Both line-count scopes include tests. The physical-line report also gives these ownership totals:

| Crate | Rust files | Physical lines |
| --- | ---: | ---: |
| `uqa-engine` | 1,035 | 264,814 |
| `uqa-sql` | 1,139 | 254,073 |
| `uqa-execution` | 1,219 | 246,935 |
| `uqa-storage` | 767 | 150,520 |
| `uqa-core` | 157 | 30,400 |

The largest governed file is `uqa-execution/src/statement/plan_executor.rs` at 999 physical lines. The old `uqa-engine/src/sql` subtree is absent; its historical size does not describe current ownership. The report finds no structural lint allowance in the inspected crate/module roots. These are source measurements at the recorded revision, not build, test or performance results; rerun the report for a later revision.

The [completed refactoring plan](../../plans/0005-rust-workspace-refactoring.md#37-phase-6-boundary-measurement) preserves the 2026-09-01 code-size and execution evidence, including its then-current test and differential-probe totals. Those historical results are not current-main acceptance counts.

Use the consolidated `uqa-engine` integration target as the fixed compile/link runner. An empty target directory measures a clean offline build and link; rerunning the same command in that directory records the warm no-op baseline without creating another test executable:

```sh
runner_target=$(mktemp -d /private/tmp/uqa-rust-fixed-runner.XXXXXX)
env CARGO_TARGET_DIR="$runner_target" /usr/bin/time -p cargo test -p uqa-engine --test integration --no-run --locked --offline
```

The 2026-08-31 structural baseline on Rust and Cargo 1.90.0 for `aarch64-apple-darwin` measured 142.76 seconds clean and 0.30 seconds warm. These historical timings do not establish a current build-time bound. Later comparisons require a controlled host and an independently established noise bound in addition to the same runner, locked dependencies, offline mode and clean-versus-warm distinction.

The capability, read-path, and mutation-protocol boundaries have focused executable evidence inside the existing library targets and the crate's single integration target:

```sh
cargo test -p uqa-engine --lib capabilities::tests::
cargo test -p uqa-sql --lib binding::
cargo test -p uqa-engine --lib capabilities::table_reads::
cargo test -p uqa-execution --lib mutation::prepared::
cargo test -p uqa-execution --lib mutation::insert::codec::tests::
cargo test -p uqa-execution --lib mutation::merge::codec::tests::
cargo test -p uqa-execution --lib mutation::merge::views::codec::tests::
cargo test -p uqa-engine --lib transactions::tests::
cargo test -p uqa-engine --lib transactions::command_scope::tests::
cargo test -p uqa-execution --lib row_locks::tests::
cargo test -p uqa-execution --lib row_locks::cross_process::file::tests::
cargo test -p uqa-sql --lib ir::traversal::tests::
cargo test -p uqa-engine --test integration catalog::capability_boundaries::
cargo test -p uqa-engine --test integration storage::transaction_lifecycle::
cargo test -p uqa-engine --test integration queries::sql_row_locks::
cargo test -p uqa-engine --test integration queries::sql_row_locks_recheck::
```

The library filters exercise immutable catalog snapshots, relation-name resolution, a deterministic complete-query binder fixture without `Engine`, physical construction from a bound plan and explicit runtime capabilities, complete physical-scalar traversal, exactly-one transaction-frame selection, transaction-scope and lock-guard cleanup, wait cancellation, deadlock detection, change epochs and update chains, overlay cleanup, and strict round trips and malformed-input rejection for prepared mutation spill rows. The integration filters execute virtual catalog reads against session state, persistent schema lifecycle, memory and persistent transactions, savepoints, failed transaction state, sibling writer waits, independent-process locks and deadlocks, and every DML command family through the same protocol, so none of this evidence is compile-only.

Lower-crate ownership changes run each affected crate's one complete unit-and-integration surface, including registered benchmark targets, before downstream engine verification:

```sh
cargo test -p uqa-core --all-targets
cargo test -p uqa-sql --all-targets
cargo test -p uqa-execution --all-targets
cargo test -p uqa-scoring --all-targets
cargo test -p uqa-storage --all-targets
```

These surfaces cover decimal parsing, formatting, arithmetic, conversion, comparison, expression dispatch and casting, routine matching, scalar evaluation, in-memory and forced-spill DISTINCT and hash joins, WAND exactness, every SQLite catalog-version migration, failure rollback, and close-and-reopen restoration. Public facade paths remain exercised by downstream workspace compilation and the engine integration target.

## Exactness oracles

WAND and Block-Max WAND output is compared with exhaustive BM25 over the same postings and parameters. Approximate vector indexes are compared with brute-force cosine top-K. Join algorithms are compared with a simpler semantic path or property-generated expected result. Graph codec round trips compare complete payload, not only support identities.

An optimization may reduce work only after its result is compared with the exact oracle across ties, duplicates, NULLs, errors, and parameter boundaries.

## Compatibility evidence

The [official PostgreSQL regression harness](../../../tests/parity/pg18/upstream/README.md) imports the checksum-pinned PostgreSQL 18.4 core and isolation corpus without editing its SQL, psql commands, concurrent session specifications, or expected-output variants. Its inventory covers 231 default core tests, 119 default isolation tests, and four additional upstream tests. The full reference run executes all 354 through PostgreSQL's own drivers in disposable local clusters, preserves their output and diffs, and records missing tests and infrastructure failures explicitly. The complete reference is part of CI on `main`; a passing reference validates the corpus and environment, while UQA results require execution through a real UQA SQL server and separate evidence for every test.

```sh
python3 tests/parity/pg18/upstream/harness.py build
python3 tests/parity/pg18/upstream/harness.py run --output target/pg18-upstream/reference
```

The TPC-H-derived fixture runs all 22 queries and compares exact columns, row order, NULLs, text bytes, and type-aware canonical numeric values with checked-in PostgreSQL 18.4 output:

```sh
cargo test -p uqa-engine --test integration sql_tpch::
```

The live compatibility runner validates the manifest and executes every side-effect-free probe against PostgreSQL 18.4 and the release `usql` binary. The fixture inventory at main `afdf2d3bb` (2026-10-10) contains 831 probes in `probes.sql`; result rows must match after the documented normalization, and rejected statements must have the same SQLSTATE:

```sh
cargo build --release -p uqa-cli
python3 tests/parity/pg18/run_diff.py --validate-manifest
python3 tests/parity/pg18/run_diff.py
```

Stateful compatibility suites keep one PostgreSQL schema while reopening the UQA database between cases. The same source snapshot contains the following expected-case inventory. These are fixture counts, not a new execution result; focused `*_oracle` fixtures and the 354-test upstream corpus are separate evidence.

| Suite | Expected cases |
| --- | ---: |
| Routines | 200 |
| Roles and routine security | 182 |
| Constraints | 162 |
| Type and temporal behavior | 49 |
| Triggers | 609 |
| Rewrite rules | 194 |
| Transactions | 275 |
| Inherited CHECK constraints | 148 |
| Indexes | 182 |
| View definitions | 86 |

The automatic-view cases include nested computed and nonautomatic rule-backed views, scalar, `EXISTS`, and `IN` subqueries in view projections and predicates, correlated and unqualified references, local-alias collisions, statement snapshots, `OLD` and `NEW` row images, check options, `MERGE`, rewrite-rule images, lazy rule input projection, `WITH CHECK OPTION` over non-updatable sources, `ONLY` partition-view insert routing, replication-independent catalog flags, no-relation star errors, and unqualified system-column rewrite cardinality.

The trigger-backed view `MERGE` cases cover direct and nested targets, INSERT, UPDATE, DELETE, and DO NOTHING actions, action-path selection and errors, statement event order, current, OLD, and NEW row images, NULL suppression, repeated candidates, replication-mode suppression, user-rule rejection, final check options, hidden target rows, failure atomicity, and statement-start snapshots.

```sh
python3 tests/parity/pg18/run_routines_stateful.py
python3 tests/parity/pg18/run_routines_stateful.py --suite roles
python3 tests/parity/pg18/run_routines_stateful.py --suite constraints
python3 tests/parity/pg18/run_routines_stateful.py --suite type-temporal
python3 tests/parity/pg18/run_routines_stateful.py --suite triggers
python3 tests/parity/pg18/run_routines_stateful.py --suite rules
python3 tests/parity/pg18/run_routines_stateful.py --suite transactions
python3 tests/parity/pg18/run_routines_stateful.py --suite check-inheritance
python3 tests/parity/pg18/run_routines_stateful.py --suite indexes
python3 tests/parity/pg18/run_routines_stateful.py --suite view-definitions
```

Run the live TPC-H and driver gates when query output or PostgreSQL-facing I/O changes:

```sh
python3 scripts/run-tpch-pg18.py --iterations 3
bash tests/parity/pg18/clients/run.sh
```

Graph compatibility tests exercise AGE-shaped `cypher` calls and `agtype` behavior. SQL golden fixtures cover deterministic engine output. The [parity design](../../design/parity.md) records fixture provenance and update rules.

## Benchmarks

Benchmarks are performance evidence only when they declare data, warmup, sample count, measured boundary, build profile, executable provenance, correctness gates, and limitations.

Useful focused commands include:

```sh
cargo bench -p uqa-engine --bench text_top_k --locked -- --warm-up-time 2 --measurement-time 5 --sample-size 30 --noplot
bash scripts/run-vector-search-benchmark.sh
bash scripts/run-beir-benchmark.sh
python3 scripts/run-analytical-regression.py <base-commit>
python3 scripts/run-tpch-release-comparison.py --usql <installed-usql>
```

Benchmark results are same-machine regression evidence unless independently reproduced. Cross-engine ratios are advisory and require matching semantics and measured boundaries. See the [performance design](../../design/performance.md).

Release tags also run the [release benchmark inventory](../../../benchmarks/release/README.md): 70 existing SQL, storage and retrieval cases across in-memory execution, native SQLite, SQLite Key/Value and redb. One optimized executable links the existing workload modules once; suites run sequentially in separate processes, and compact JSON/Markdown reports are attached to each GitHub release with source, build, runner and workflow-attempt provenance. Persistent fixtures verify rollback, session visibility and reopen before timing. Crates.io publication waits for the Python, Node.js, browser WASM and benchmark jobs to succeed, then requires every public crate to build from its package archive and pass license checks before the first upload. GitHub release creation waits for package builds and crates.io publication, and CI dispatches Python/npm publication only for a complete distribution inventory. Raw samples and logs stay in expiring CI artifacts, and generated reports are not committed. Shared-runner timing is informational and does not supply a controlled-host performance acceptance bound.

Publication waits for each exact Rust crate version to become visible in the crates.io sparse index before proceeding to dependents. Only confirmed, same-version UQA dependency propagation failures receive bounded retries; archive compilation and unrelated publication failures remain errors. If a tagged release fails after every original package build succeeds, the automatic recovery workflow checks the current version, immutable tag commit, successful build jobs and unexpired artifact provenance. It rebuilds all Rust archives from that original source with the reviewed publication tools, skips already published versions, and finishes the missing uploads. Python, Node.js, WASM and benchmark assets come from the original successful jobs; existing release bytes are retained. When every wheel product check passed but artifact transport alone failed, recovery rebuilds only the missing wheel from the unchanged release commit and runs the minimum-Python check before allowing publication. Existing artifacts are retained, and recovered archives must match their original-source provenance and recorded byte digests. If a later recovery step fails after the repaired wheels and minimum-Python check pass, subsequent recovery reuses those unexpired artifacts after repeating the source and digest checks. Single-artifact downloads preserve the same named-directory inventory as downloads of multiple artifacts. Nori validation remains a required part of the wheel test; uploading its auxiliary diagnostic report is best effort and follows preservation of the verified wheel. A successful publication marker prevents later release-tool changes from repeating completed recovery.

If the Python source archive omits a benchmark input, recovery rebuilds that archive from the original release commit. The reviewed Maturin manifest can add only the missing files referenced by the tagged benchmarks. The rebuilt archive must pass the original license, benchmark source and Cargo workspace checks. Publication verifies its SHA-256 against the build result.

The Python publisher also reconciles the current public release when its workflow or source-location policy changes on main. It verifies the original GitHub archive hashes and licenses, then requires the selected PyPI inventory to match exactly before recording completion; existing files with different hashes remain errors. PyPI permanently reserves deleted filenames. Each confirmed source filename rejection is recorded with its CI evidence in [the publication policy](../../../.github/pypi-source-policy.json); that exact source archive remains on GitHub, every wheel for that release remains required on PyPI, and the release notes link to the source. Unlisted source versions continue publishing to PyPI. This path reuses the original packages and does not rebuild native products.

## Failure testing

Inject failure before persistence, during provider write, during callback execution, during spill iteration, during commit, and during reopen migration where the subsystem permits it. Assert the original durable and visible state remains intact and that the error reaches the caller.

A failure test must verify absence of partial rows, indexes, graph objects, models, registry entries, or epoch publication. Merely checking that an error was returned is insufficient.

For development record-format changes, run `python3 scripts/verify-record-format-upgrade.py --old-ref <previous-format-commit>`. The verifier builds actual previous and current provider binaries using each source revision's locked dependencies. It verifies native SQLite and SQLite Key/Value in all four file modes, plus redb after its previous file owner closes. SQLite also keeps an old connection and logical snapshot alive across the upgrade. Every case checks prior-writer rejection and exact preservation of fixture records, database identity, committed sequence and committed/pending receipts. Probe databases and compact state files are temporary; build output stays under ignored `target/record-format-probe`.

For released-file compatibility, run `python3 scripts/verify-sqlite-legacy-writer.py` and `python3 scripts/verify-redb-legacy-writer.py`. They compile the actual crates.io 0.3.6 providers and current ordinary-dependency consumers, record the released package checksums, create legacy files, migrate and mutate them, reject the old writers and reopen twice. SQLite covers native, Key/Value and standalone graph files in plain, SQLCipher, compressed and encrypted-compressed modes; redb checks its incompatible legacy table guard. Migration interruption and explicit backup restoration remain owning provider tests, as mapped in the [concurrent storage acceptance plan](../../plans/0008-concurrent-storage-transactions.md#existing-file-and-backup-acceptance).

## Documentation verification

Manual changes should check:

- Every relative link resolves.
- Every new document is ASCII-only.
- Paragraphs are stored on one physical line, excluding structural Markdown, tables, code, Mermaid, and LaTeX blocks.
- Mermaid fences are balanced and diagrams use valid identifiers.
- SQL and API examples match current tests or compile in a focused fixture.
- Compatibility pages list unsupported shapes discovered while documenting the implementation.

## Change-specific minimums

| Change | Required evidence |
| --- | --- |
| Carrier or optimizer law | Unit law test, counterexample cases, engine integration, exact oracle |
| SQL syntax | Compiler success and rejection tests, engine result test, compatibility update |
| Storage format | Migration, failure atomicity, reopen, provider parity, old-format fixture |
| Transactional state | Implicit, explicit, savepoint, rollback, sibling session, external commit |
| Retrieval scoring | Exact fixture, calibration or relevance evidence, physical profile |
| Approximate vector index | Exact recall, mutation, reopen, parameter boundaries |
| Graph behavior | Parser or algebra test, execution result, SQL adapter, persistence if durable |
| Binding surface | Native engine test, conversion and error test, declaration or stub update |
| Performance claim | Reproducible benchmark with semantic gate and provenance |

## Review rule

Correctness claims belong to tests and explicit invariants. Performance claims belong to reproducible evidence. Neither should be inferred from code shape or a single successful example.
