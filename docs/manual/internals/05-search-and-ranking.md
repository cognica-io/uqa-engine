# Search and Ranking Internals

Search execution separates analysis, storage order, scoring domains, ranking order, calibration, and fusion. Keeping those boundaries explicit prevents an optimization from changing the meaning of a score.

## Text path

```mermaid
flowchart LR
    A[Query text] --> B[Search analyzer]
    B --> C[Terms and positions]
    C --> D[Posting cursors]
    D --> E{Physical top-K}
    E --> F[Exhaustive]
    E --> G[WAND]
    E --> H[Block-Max WAND]
    F --> I[Raw BM25]
    G --> I
    H --> I
    I --> J[Optional Bayesian calibration]
    J --> K[PostingList and RankedView]
```

Index and search analyzer assignment is field-specific. Documents add analyzed text to a persistent or memory inverted index. Query analysis preserves duplicate terms as separate cursors because duplicate query terms can change scoring. Pipeline stage ownership, JSON tags, phase fallback, atomic rebuilds, catalog restoration, and synonym resources are documented in [Analyzer pipeline internals](04-analyzer-pipeline.md).

Query lookup uses canonical `TokenTermKey` values throughout term support, exhaustive scoring, WAND, persisted SQLite bounds, estimator samples, and multi-field retrieval. Analyzer output with unpaired UTF-16 units stays distinct from a replacement character; repeated keys still contribute repeatedly. Planner statistics and attention features consume exact UTF-16 terms without requiring the planner or fusion crates to own analyzer resources. `WANDQuery`, `CursorWANDQuery`, and `ScoreOperator` retain keys in their public term arrays; their existing `new` constructors accept string arrays, and `new_keys` accepts canonical keys. `BlockMaxIndex::entries` exposes canonical keys for persistence. All four WAND paths keep only live cursors in the pivot array, so the maximum document ID is a valid candidate rather than an exhaustion marker.

[`uqa-scoring::text`](../../../crates/uqa-scoring/src/text.rs) owns exhaustive cursor scoring, physical WAND/BMW selection, query-local statistics, scorer-versioned block validation and rebuilding, and search work counters. The scoring crate also owns deterministic result ordering and document-derived calibration-query sampling. Engine retains the selected table, index guard, and transaction boundary, adapts the planned strategy and errors, and re-exports `TextSearchAlgorithm` and `TextSearchProfile`. All-field analyzer traversal and frequency aggregation belong to `uqa-planner`; its Engine adapter supplies the retained field inventory, analyzer output, and exact frequencies.

Quoted phrases share one core `MemoryBudget` through complete query analysis, lossless key encoding, native graph preparation, candidate IDFs, memoized matching, field-result accumulation, and final posting construction. Each producer retains its allocation reservation until its value is consumed or dropped. `uqa-storage` owns `analyze_query_graph_budgeted`; `uqa-operators` owns `PhraseBudget` and `score_phrase_budgeted`; `uqa-scoring::TextCandidateScorer` keeps corpus scalars and validated scoring parameters inline and sums native contributions in emitted order without a temporary score vector. Its IDF, term-contribution and calibration implementations are shared with the public BM25 scorers. Execution supplies the current session allowance and cancellation token and maps failures to SQLSTATE `53200` or `57014`, including when analysis removes every query token. `StorageReadControl` carries the same allowance and cancellation token through provider cursor payloads, canonical lookup keys, field scalars, encoded reads, and occurrence decoding. Memory cursors borrow retained postings; persistent cursors retain one encoded score cluster and reuse one decoded block. The occurrence decoder borrows score/position directories, validates the entire target cluster, and allocates only the selected document’s occurrence list. SQLite reserves transient bound values and BLOB payloads before fetching, with size probes and payload reads in one snapshot. Key/Value callbacks borrow memory/redb payloads and use equivalent reserved SQLite reads. Typed provider failures retain their memory/cancellation identity through SQL error mapping.

## BM25 domains

Raw BM25 is a ranking score, not a probability. For term $t$:

$$
\mathrm{IDF}(t) = \ln\left(\frac{N - n_t + 0.5}{n_t + 0.5} + 1\right),
$$

and the term contribution uses frequency and length normalization with defaults $k_1 = 1.2$ and $b = 0.75$.

Frequency and normalization length are independent inputs. Scoring preserves the stored length when overlapping occurrences make frequency larger. Index-backed materialized WAND obtains frequency from the index accessor; score-cursor WAND, exhaustive text scoring, persisted SQLite block maxima, and corpus calibration use the explicit score metadata. Unique-position projections cannot replace occurrence frequency. Standalone materialized WAND without an index retains its documented positional-frequency approximation.

`uqa-scoring` uses distinct types for raw BM25, evidence logits, prior logits, and posterior probabilities. Conversions are named and validated so a posterior cannot be accidentally added as prior-free evidence.

## Query-level Bayesian calibration

Bayesian BM25 sums raw term contributions and calibrates once:

$$
P(R = 1 \mid s) = \sigma(\alpha(s - \beta)).
$$

The complete query score is the calibration input. Independently transforming each term and adding the results would define a different model.

The default lexical model reads complete matching scores in a single statement snapshot before top-K selection. Execution retains a replayable score stream under the retrieval memory allowance. Scoring computes matching-score dispersion and solves the prevalence constraint using safeguarded Newton updates. The unscored table rows enter as one observation at zero weighted by their count. For the query count model, exact fusion uses the lexical evidence logit at zero for a known nonmatch and carries signed evidence through fusion before converting the result to a probability.

Let $p_d(c)=\sigma(\alpha s_d-c)$ and $M(c)=\sum_d p_d(c)$ over the $N$ visible rows. For $N>0$, $M'(c)=-\sum_d p_d(c)(1-p_d(c))<0$, and the limits of $M$ are $N$ and zero. Hence every $0<R<N$ gives one finite intercept $c=\alpha\beta$. Substituting the minimum and maximum scores into $\alpha s-\operatorname{logit}(R/N)$ brackets it. Replaying the complete support preserves this equation under SQL filters and limits. A positive change of score units scales the matching-score dispersion by the same factor, preserving $\alpha s$ and all probabilities. Since $\alpha>0$, a raw BM25 upper bound remains an upper bound after calibration.

With source prevalence $\pi_i$, the lexical log likelihood ratio is $e_i=\alpha_i s_i-c_i-\operatorname{logit}(\pi_i)$. For conditionally independent signals the joint likelihood ratio is their product, so exact fusion adds $\sum_i e_i$ to the target prior log-odds once. A complete lexical input supplies $e_i(0)$ for a document returned only by another input. Retrieval still emits the union of the input posting lists.

SQL projections, aggregates and writes that consume only match membership can omit a terminal lexical score transform. Set operations preserve membership through their children. Score projections, score ordering, aggregate filters that read a score, thresholds and explicit count arguments retain their scoring and validation. This permits membership queries on a one-row table, where a finite posterior requires an explicit count below one.

Explicit field parameter loads are cached within an execution epoch after validation. Table or catalog writes, publication, refresh, external committed-version observation, and rollback invalidate or synchronize that cache according to the state contract.

## Exact text top-K

For one field-bound score-ordered text leaf, the planner creates `TextTopKPlan`. Execution bulk-loads scorer-versioned term bounds. Block-Max WAND is selected only when every non-empty posting has bounds whose fingerprint matches active BM25 parameters and field statistics. Otherwise execution uses exact WAND or exhaustive scoring.

WAND and Block-Max WAND skip only when an upper bound proves that a candidate cannot enter the current top-K. Therefore they are exact top-K algorithms under valid bounds. A write atomically invalidates persisted block bounds, and a validity change causes safe fallback.

Materialized posting lists and storage cursors use the same WAND and Block-Max WAND pivot loop. Each term computes its inverse document frequency once. Both input forms report the sum of term document frequencies as the candidate upper bound. Call `WANDQuery::exact_candidate_count` to count distinct documents across materialized lists. [Scoring implementation](../../../crates/uqa-scoring/src/wand)

Boolean and fusion parents do not receive child text top-K pushdown because truncating one child can change the parent support and ranking.

## Posting cursor behavior

Persistent score cursors use the clustered format described in [Storage](03-storage.md). Exhaustive multi-term ranking advances sorted cursors together and reuses score buffers rather than constructing one map entry per document. WAND and BMW bulk-read bounds instead of issuing one backend request per term or document.

`Engine::search_profiled` reports algorithm, scored candidates, total candidate bound, cursor advances, skip rate, and elapsed time. Profile counters diagnose physical work but do not measure relevance quality.

## Vector path

| Physical path | Internal contract |
| --- | --- |
| Brute force | Score every stored vector with exact cosine similarity |
| IVF | Train centroids, assign vectors to lists, probe selected lists, then score candidates |
| HNSW | Navigate a layered proximity graph with construction and search breadth controls |

Vector dimension and finiteness are validated before execution. Tensor storage associates multiple same-dimensional vectors with one row; retrieval keeps the maximum element similarity as the row score.

`OperatorTree::VectorSimilarity` performs threshold retrieval with `cosine >= threshold` and returns raw cosine scores. Thresholds must be finite and in `[-1, 1]`. Intersecting two such operands adds their scores, so the planner retains both operands even when their fields and query vectors are identical. Replacing them with one maximum-threshold leaf would discard a score contribution; approximately equal query vectors can also have different document support at a threshold boundary. Optimization preserves these results and validation errors. The deprecated `TreeOptimizerConfig::enable_merge_vector_thresholds` field is retained for source compatibility and has no effect, including when set to `true`. SQL `knn_match(field, vector, k)` uses the separate `KNN` operator.

Cost-based intersection ordering applies only when every operand produces membership with default payloads. Intersections containing vector scores or other decorated postings retain operand order and grouping, preserving rounded score accumulation, colliding payload fields and empty-result short circuits. Changing an index's estimated cost cannot reorder those contributions; the [preservation argument](../../design/architecture.md#ordered-decorated-intersections) describes the applicable carrier and assumptions.

DiskANN costs use the selected field's generation, stored configuration, PQ/page layout and declared provider read limits, with separate estimates for exact threshold/numeric routes and approximate KNN. Statistics are keyed by both field and exact query bits. Inputs unsuitable for physical costing keep a provisional generic estimate so execution retains its original validation order and SQL diagnostics. Storage owns metadata projection and numeric classification, Planner owns the work model, and Engine supplies retained table/index guards and invoking controls. Current vector and outstanding-change counts remain explicitly unknown when unavailable; the estimator then uses the table population and stored tensor density without inventing measured counts. Costs are uncalibrated work units and logical page requests, with no elapsed-time or physical-SSD claim. See [physical planning](../../design/diskann-physical-planning.md) for assumptions, formulas and preservation.

[Static EXPLAIN](../../design/diskann-explain.md) separates query-independent index facts from the route and cost of an admissible concrete query. Planner follows relation/CTE scopes and the existing predicate-placement rules; SQL owns checked vector arguments and shared CTE scheduling. Execution captures the diagnostic output before its existing optional ANALYZE call and renders afterward, without executing another query. Dynamic argument functions remain unevaluated, known invalid inputs do not open physical metadata, and unknown current/change populations remain null. Portal descriptor binding keeps the existing logical-only renderer.

IVF and HNSW have separate catalog identities, persistence, construction, and mutation logic. They are not aliases of a generic approximate index. See the [vector index design](../../design/vector-indexes.md).

## Vector calibration

Model-based vector calibration records schema and model versions plus corpus, index, embedding model, dimensions, and candidate-K provenance. Execution validates provenance before applying a fixed transform. For DiskANN, Storage exposes the selected manifest and canonical field fingerprint, including committed and private marker inputs; Execution compares those actual versions with the model target. Engine retains one physical/canonical snapshot for both validation and KNN, and Scoring applies the fixed transform to its raw cosine postings. See the [identity contract and proof](../../design/diskann-calibration-identity.md) and [Rust API](../reference/02-rust-engine-api.md#fixed-model-diskann-calibration).

The compatibility pool transform is explicitly query-local and unsupervised. It must not be reported as an identified probability model.

## Fusion

Before access-path selection, the relational optimizer detects direct same-relation conjunctions containing both supported text and vector retrieval leaves. It rewrites those leaves into one `fuse_bayesian_evidence` expression, changes raw `text_match` to its Bayesian-calibrated form only inside that boundary, retains non-retrieval conjuncts as filters, and skips the rewrite when the user supplied any explicit fusion function. At execution, text calibration emits prior-free evidence plus its corpus prior, query-pool vector calibration emits prior-free evidence at a neutral prior, and the exact fusion node applies the resolved prior once. The query-local model uses the same read snapshot as its input scores.

Exact Bayesian evidence adds one prior and signed likelihood-ratio evidence:

$$
L = \mathrm{logit}(\pi) + \sum_i \ell_i, \qquad P = \sigma(L).
$$

Robust positive-evidence pooling applies gating, confidence scaling and optional adaptive weights as a ranking heuristic. Adaptive weighting validates all probabilities while accumulating each signal’s mean gated logit, then measures variance around that mean. The final pass applies the weights in signal order. This preserves the original floating-point score bits and needs at most three passes per input.

The exact SQL names are `fuse_bayesian_evidence` and its alias `fuse_log_odds`; the exact typed API is `hybrid_search`. The heuristic names are `pool_positive_evidence` and `robust_hybrid_search`.

Independent fusion inputs can execute concurrently on the shared parallel executor. Their outputs merge only at the typed fusion node, and any child error aborts the parent rather than disappearing as an empty signal.

## Learned and attention fusion

Learned fusion and attention operators consume explicit feature vectors or signal carriers and registered model specifications. Model version, input ordering, normalization, and training provenance are part of the semantic contract. A cached model is invalidated when its durable identity changes.

Engine catalog generations share immutable stored-model owners. Publishing another model copies catalog membership when required by a retained root, while unchanged model weights remain shared. Replacement and removal affect only the live generation, and rollback restores the prior mapping. Public `load_model` results remain independently owned, and `save_model` still copies the supplied value. See the [catalog ownership argument](../../design/backup-image-format.md#ivf-mutation-admission-and-retained-model-catalogs).

ML owns exact evaluated `DeepModel` backup images. `write_model_image` retains the layer order, dimensions, labels, gating and original floating-point bits; `read_model_image` returns a private admitted model after complete framing and ordinary validation. Both stored specs and runtime layers use the same borrowed validator, avoiding weight copies during validation. The returned model keeps its decoded layer/vector/string allowance until its last owner closes. Model identity/provenance and joint Engine capture remain catalog responsibilities. See the [model image format and preservation argument](../../design/backup-image-format.md#evaluated-stored-model-images).

## Calibration verification

Held out labels support reliability bins, expected calibration error, Brier score, log loss, deterministic bootstrap intervals, threshold transfer, and candidate-K drift checks. Training-set fit and unlabeled percentile transforms are not sufficient calibration evidence.

Approximate vector quality uses exact brute-force identities as the ground truth for recall. Hybrid relevance uses labeled metrics independently from vector recall and probability calibration.

## Source entry points

| Area | Path |
| --- | --- |
| Analysis | [`crates/uqa-analysis/src/lib.rs`](../../../crates/uqa-analysis/src/lib.rs) |
| Analyzer catalog | [`crates/uqa-engine/src/analyzers.rs`](../../../crates/uqa-engine/src/analyzers.rs) |
| Scoring | [`crates/uqa-scoring/src/lib.rs`](../../../crates/uqa-scoring/src/lib.rs) |
| WAND and Block-Max WAND | [`crates/uqa-scoring/src/wand`](../../../crates/uqa-scoring/src/wand) |
| Fusion | [`crates/uqa-fusion/src/lib.rs`](../../../crates/uqa-fusion/src/lib.rs) |
| Operator algebra | [`crates/uqa-operators/src/lib.rs`](../../../crates/uqa-operators/src/lib.rs) |
| Engine search | [`crates/uqa-engine/src/search`](../../../crates/uqa-engine/src/search) |
| Retrieval lowering | [`crates/uqa-engine/src/operator_tree_bridge`](../../../crates/uqa-engine/src/operator_tree_bridge) |

Japanese graph retrieval uses the existing scoring and phrase owners. Golden occurrence frequencies and overlap-discounted lengths agree with the BM25 formula through exhaustive, materialized WAND/block-max and cursor WAND/block-max execution. SQLite rebuilds real persisted bounds and executes block-max search after backup restoration; the test checks the selected algorithm as well as complete scores. Phrase tests retain independent search revisions and verify N-best alternatives, stop holes, reversed order and completion romanizations against their existing pinned reference spellings. SQL lifecycle and binding verification remain separate integration work.
