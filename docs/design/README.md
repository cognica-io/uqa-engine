# UQA Engine design documents

The design directory records current architecture contracts, security boundaries, migration decisions, compatibility fixtures, benchmark evidence, and explicitly marked design proposals. The repository README explains how to use UQA Engine; documents here explain why the implementation is shaped the way it is and which invariants future changes must preserve. Proposed features are identified as such and do not extend the public behavior documented in the manual.

The research-level foundation is developed separately in [A Typed Carrier Algebra for Unified Query Execution](../papers/A%20Typed%20Carrier%20Algebra%20for%20Unified%20Query%20Execution.pdf), whose relationship to the DOI-published source papers is stated in the manuscript and in the repository's [citation metadata](../../CITATION.cff).

## Start here

| Document | Scope | Primary audience |
| --- | --- | --- |
| [PostgreSQL scalar overloads](postgresql-scalar-overloads.md) | Procedure selection, bit substrings, binary digests, exact arithmetic and JSONB key tests | SQL and Core contributors |
| [System architecture](architecture.md) | Crate layers, carrier contracts, unified planning, physical execution, storage, retrieval, graph, ML, and extension boundaries | Contributors and integrators |
| [Vector indexes](vector-indexes.md) | Brute-force, IVF, and HNSW selection, parameters, mutation, persistence, cache revisions, and search guarantees | Storage and retrieval contributors |
| [Native DiskANN vector index](diskann-vector-index.md) | Proposal for a direct Rust Vamana/PQ implementation, paged search, bounded builds, provider storage, MVCC changes/rebuilds, and binding acceptance | Storage, retrieval, planner, and binding contributors |
| [Engine state ownership](engine-state-ownership.md) | Session isolation, mutable state domains, lock ownership, epochs, transactions, and publication order | Engine and concurrency contributors |
| [C language binding](c-bindings.md) | Proposal for the `uqa_*` C ABI, typed values, resource ownership, callbacks, optional Arrow export, and native implementation boundaries | Binding contributors and C/C++ embedders |
| [SQL notifications and SSE](sql-notifications-and-sse.md) | Proposal for direct embedded notification subscriptions and the authenticated HttpEngine SSE contract, including binding parity, readiness, gaps, cancellation and resource ownership | Engine, client and binding contributors |
| [Compressed VFS security](compressed-vfs-security.md) | Authenticated format, threat boundary, rollback protection, trusted anchors, and deployment choice | Security reviewers and operators |
| [Key/Value storage backends](kv-storage-backends.md) | Provider/session ownership, clustered posting layout and migration, redb transactions, compatibility limits, and third-party conformance | Storage contributors and integrators |
| [Concurrent storage transactions](concurrent-storage-transactions.md) | Shared MVCC for native SQLite, SQLite K/V and redb; logical writes, physical commit boundaries, isolation, migration and recovery; completed implementation evidence in the linked plan | Storage and concurrency contributors |
| [Replication and change data capture](replication-and-change-data-capture.md) | Proposal for an atomic change journal, committed CDC, consistent snapshots, portable replica application, retention, and transport-independent ownership | Storage, execution, engine, and binding contributors |
| [Online and incremental backup](online-and-incremental-backup.md) | Committed online snapshots, immutable full and incremental backup roots, retention, protection and restoration to a fresh database | Storage, engine, and recovery contributors |
| [Backup image encoding](backup-image-format.md) | Common Storage image identities, bounded inventory/root codecs, protected frames and preservation argument | Storage and recovery contributors |
| [Sequence publication durability](sequence-publication-durability.md) | Autonomous sequence visibility, consuming-transaction durability, WAL prefix certificates and exact completion ownership | Storage and transaction contributors |
| [Extension packages, data models, and SQL types](data-model-and-type-extensions.md) | Proposal for PostgreSQL 18 extension/type semantics, owned models, optimizer hooks, shared MVCC, algebraic proofs, and Rust/Python/JavaScript authoring | Extension, SQL, storage, planner, and binding contributors |
| [Parity fixtures](parity.md) | SQL golden data, relevance fixtures, vector calibration gates, versioning, and CI use | Test and compatibility contributors |
| [Performance](performance.md) | Benchmark provenance, regression gates, measured bottlenecks, PostgreSQL 17 TPC-H-derived evidence, optimizations, and limitations | Performance contributors and evaluators |
| [Performance qualification](performance-qualification.md) | Controlled EC2 evidence, independent noise bounds, signed regression gates, claim-table scaling, and the decision rules for Q1 and cursor scans | Performance contributors and CI operators |
| [Nori analyzer proposal](nori-analyzer.md) | Lucene-compatible Korean morphology, Docker reference tools, rich token graphs, dictionary distribution, persistence, retrieval, and verification | Analysis, storage, and retrieval contributors |
| [Implementation plans](../plans/README.md) | Plan lifecycle, ownership, and update rules | Contributors and reviewers |
| [PostgreSQL 18 compatibility plan](../plans/0003-postgresql-18-compatibility.md) | Long-term SQL, catalog, transaction, client, and wire protocol 3.2 parity milestones and gates | Compatibility contributors and reviewers |
| [MLX runtime support plan](../plans/0004-mlx-runtime-support.md) | Versioned model execution, isolated Apple-Silicon runtime, engine integration, packaging, verification, and rollout gates | ML, engine, binding, and release contributors |

## Reading paths

- To understand a query from SQL text to result batches, read [system architecture](architecture.md), then follow its links to planner and execution code.
- To add session, catalog, cache, or transaction state, read [engine state ownership](engine-state-ownership.md) before changing `Engine`.
- To change concurrent persistent writers, read the [transaction design](concurrent-storage-transactions.md) and the completed closure ledger in its [implementation plan](../plans/0008-concurrent-storage-transactions.md).
- To design or implement an extension package, owned data model, user-defined SQL type, or language-authored extension, read the [extension proposal](data-model-and-type-extensions.md) and preserve its owner, algebra, PostgreSQL 18, and transaction contracts.
- To select an encrypted storage mode, read [compressed VFS security](compressed-vfs-security.md) and prefer SQLCipher when compression is not required.
- To change a benchmark or make a performance claim, read [performance](performance.md) and preserve fixture, provenance, and ratio-gate comparability.
- To change a compatibility or calibration contract, read [parity fixtures](parity.md) and version the affected manifest.
- To change physical vector indexing, read [vector indexes](vector-indexes.md) and preserve its algorithm, transaction, and reopen invariants.
- To implement DiskANN, read the [native DiskANN proposal](diskann-vector-index.md) for the paper baseline, direct implementation boundaries, paged storage, and acceptance criteria.
- To implement or advertise Apple MLX execution, read the [MLX runtime support plan](../plans/0004-mlx-runtime-support.md) and preserve its no-silent-fallback, process-isolation, package, and actual-backend evidence gates.

## Plans versus design contracts

Files under [`docs/plans/`](../plans/) describe staged implementation work and historical sequencing; their [plan index](../plans/README.md) identifies which plans remain living and when they must be reconciled. Files in this directory describe the current contract unless explicitly marked as proposals; when implementation work changes a boundary, update the relevant design document in the same change.
