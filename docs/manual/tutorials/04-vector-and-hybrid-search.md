# Tutorial 4: Vector and Hybrid Search

This tutorial builds four-dimensional embeddings, compares the exact and approximate vector access paths, and combines vector evidence with full-text evidence.

## 1. Create a retrieval table

```sql
CREATE TABLE passages (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    topic TEXT NOT NULL,
    body TEXT NOT NULL,
    embedding VECTOR(4) NOT NULL
);

INSERT INTO passages (id, title, topic, body, embedding) VALUES
    (1, 'Async runtimes', 'systems', 'Rust futures and task scheduling', ARRAY[0.95, 0.10, 0.05, 0.00]),
    (2, 'Ownership', 'systems', 'Rust ownership and borrowing', ARRAY[0.90, 0.20, 0.00, 0.10]),
    (3, 'Query planning', 'database', 'Relational and retrieval query plans', ARRAY[0.80, 0.10, 0.25, 0.05]),
    (4, 'Sourdough', 'cooking', 'Starter feeding and fermentation', ARRAY[0.05, 0.95, 0.10, 0.00]),
    (5, 'Knife skills', 'cooking', 'Safe slicing and chopping', ARRAY[0.00, 0.90, 0.20, 0.05]),
    (6, 'Search ranking', 'database', 'BM25 and vector retrieval', ARRAY[0.70, 0.05, 0.55, 0.05]);
```

Every vector must contain exactly four finite values because the column is `VECTOR(4)`.

## 2. Establish an exact baseline

Before creating a vector index, `knn_match` uses brute-force cosine scoring:

```sql
SELECT id, title, topic, _score
FROM passages
WHERE knn_match(embedding, ARRAY[1.0, 0.0, 0.0, 0.0], 3)
ORDER BY _score DESC, id ASC;
```

Save exact results when evaluating an approximate index. Recall at $k$ is

$$
\mathrm{recall@k} = \frac{|A_k \cap E_k|}{k},
$$

where $A_k$ is the approximate top-K identity set and $E_k$ is the exact set.

## 3. Build HNSW

```sql
CREATE INDEX passages_embedding_hnsw
ON passages USING hnsw (embedding)
WITH (m = 8, ef_construction = 32, ef_search = 16, seed = 42);
```

Run the same query and compare identities with the exact baseline. This data set is too small to demonstrate a meaningful speedup, but it verifies syntax and physical selection.

Drop the index before testing another physical index on the same column:

```sql
DROP INDEX passages_embedding_hnsw;
```

## 4. Build IVF

```sql
CREATE INDEX passages_embedding_ivf
ON passages USING ivf (embedding)
WITH (lists = 2, probes = 2, train_threshold = 4);
```

`lists` partitions the vector space and `probes` controls how many partitions are searched. The low training threshold only makes this six-row exercise possible; select real parameters from production-shaped measurements.

## 5. Understand candidate pools

The KNN predicate creates its candidate support before residual relational filtering:

```sql
SELECT id, title, topic, _score
FROM passages
WHERE knn_match(embedding, ARRAY[1.0, 0.0, 0.0, 0.0], 6)
  AND topic = 'database'
ORDER BY _score DESC, id ASC
LIMIT 2;
```

The query asks KNN for six candidates so that the topic filter still has enough rows. A KNN pool of two could lose relevant database rows before the filter runs.

## 6. Add text retrieval

```sql
CREATE INDEX passages_body_gin
ON passages USING gin (body);
```

Verify the two signals separately before fusing them:

```sql
SELECT id, title, _score
FROM passages
WHERE bayesian_match(body, 'query retrieval')
ORDER BY _score DESC, id ASC;

SELECT id, title, _score
FROM passages
WHERE knn_match(embedding, ARRAY[0.75, 0.05, 0.65, 0.00], 6)
ORDER BY _score DESC, id ASC;
```

## 7. Fuse text and vector evidence automatically

```sql
SELECT id, title, _score
FROM passages
WHERE text_match(body, 'query retrieval')
  AND knn_match(embedding, ARRAY[0.75, 0.05, 0.65, 0.00], 6)
ORDER BY _score DESC, id ASC
LIMIT 3;
```

The planner recognizes the same-relation text and vector leaves as hybrid retrieval, converts them to prior-free evidence, and combines their union support with exact Bayesian log-odds fusion. The text and vector modalities are conditionally independent under this automatic contract, and the resolved corpus prior enters exactly once. A relational conjunct such as `topic = 'database'` would remain a strict filter after fusion.

Use an explicit function when the fusion contract or its options are part of the application specification:

```sql
SELECT id, title, _score
FROM passages
WHERE pool_positive_evidence(
    bayesian_match(body, 'query retrieval'),
    knn_match(embedding, ARRAY[0.75, 0.05, 0.65, 0.00], 6)
)
ORDER BY _score DESC, id ASC
LIMIT 3;
```

The explicit robust pool replaces the automatic exact contract for this query. It is a ranking heuristic with gating and confidence scaling, and any explicit fusion call always overrides automatic selection.

## 8. Call hybrid retrieval from Rust

```rust
use uqa_engine::{Engine, HybridSearchParams};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Engine::new();
    // Load the table, GIN index, rows, and vector index before this call.
    let hits = engine.hybrid_search(&HybridSearchParams {
        table: "passages",
        text_field: "body",
        text_query: "query retrieval",
        vector_field: "embedding",
        query_vector: vec![0.75, 0.05, 0.65, 0.00],
        knn_pool: 100,
        top_k: 10,
    })?;
    println!("{hits:?}");
    Ok(())
}
```

The API applies the same exact single-prior log-odds contract as automatic SQL. It always validates the vector field, dimension, index state, and finite query values, even when the vector candidate pool is empty. Applications that deliberately want gated robust ranking call `robust_hybrid_search` with `RobustHybridSearchParams` instead.

### Resume a coding session from a saved database

A keyword search for “deployment” can miss a session titled “restart release runner”. Use two ranked lists when the application needs to combine evidence itself. This example adapts the [session recall pattern in CAIRN](https://github.com/cognica-io/uqa-engine/issues/41) to three short notes and illustrative embeddings.

Run this setup in a new file-backed database. Keep the published revision immutable while searching. The application assigns each chunk a stable ID within the revision and uses the same embedding model for indexing and querying.

```sql execute
CREATE TABLE corpus (revision BIGINT NOT NULL, dimensions INTEGER NOT NULL);
INSERT INTO corpus VALUES (8, 3);

CREATE TABLE chunks (
    id INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    embedding VECTOR(3) NOT NULL
);
CREATE INDEX chunk_terms ON chunks USING gin (body);
INSERT INTO chunks VALUES
    (1, 'deployment deployment by tag', ARRAY[0.0, 1.0, 0.0]),
    (2, 'restart release runner', ARRAY[1.0, 0.0, 0.0]),
    (3, 'fix deployment after build', ARRAY[0.8, 0.2, 0.0]);
```

Reopen the database with `uqa-engine` and validate its revision and embedding dimension before searching. The query binds the text and the vector separately. Each branch selects its own candidates. `UNION ALL` keeps both scores for a chunk found by both methods.

```rust
use std::error::Error;
use std::path::Path;
use uqa_core::Value;
use uqa_engine::{Engine, SQLParam, SQLResult};

fn recall(
    path: &Path,
    revision: i64,
    query: &str,
    vector: &[f32],
) -> Result<SQLResult, Box<dyn Error>> {
    let db = Engine::open(path)?;
    let manifest = db.sql("SELECT revision, dimensions FROM corpus", &[])?;
    let [info] = manifest.rows.as_slice() else {
        return Err("expected one materialized corpus".into());
    };
    if info["revision"] != Value::Int(revision)
        || info["dimensions"] != Value::Int(i64::try_from(vector.len())?)
    {
        return Err("revision or dimensions differ".into());
    }
    Ok(db.sql(
        "(SELECT id, 'lexical' AS signal, _score AS score FROM chunks
          WHERE text_match(body, $1) ORDER BY _score DESC, id LIMIT 2)
         UNION ALL
         (SELECT id, 'vector' AS signal, _score AS score FROM chunks
          WHERE knn_match(embedding, $2, 2) ORDER BY _score DESC, id)
         ORDER BY signal, score DESC, id",
        &[
            SQLParam::scalar(Value::Str(query.to_owned())),
            SQLParam::vector(vector.to_vec()),
        ],
    )?)
}
```

Call `recall(path, 8, "deployment", &[1.0, 0.0, 0.0])` with the path to the saved file. The BM25 list contains IDs 1 and 3. The vector list contains IDs 2 and 3. Read `row["signal"]`, `row["id"]` and `row["score"]` from each row of the result. Rank scores within each signal and use the pair of revision and ID to join hits back to the original notes. To return one ranking computed by the engine, use the hybrid query in section 7.

## 9. Join retrieval supports without leaving SQL

`vector_similarity_join` treats two relation-local retrieval expressions as pair-producing operands. It retains each pair as `(left_doc_id, right_doc_id)`, computes cosine similarity from the vector field named by each operand, and exposes the similarity as `_score`. This tutorial repeats `passages` to request a self-join; use a different third argument to compare another table.

```sql
SELECT pairs.left_doc_id,
       pairs.right_doc_id,
       pairs._score,
       left_passage.title AS left_title
FROM vector_similarity_join(
    passages,
    knn_match(embedding, ARRAY[1.0, 0.0, 0.0, 0.0], 6),
    passages,
    knn_match(embedding, ARRAY[0.75, 0.05, 0.65, 0.00], 6),
    0.80
) AS pairs
JOIN passages AS left_passage
  ON left_passage.id = pairs.left_doc_id
ORDER BY pairs._score DESC,
         pairs.left_doc_id,
         pairs.right_doc_id;
```

The table-function source is lowered to `VectorSimilarityJoin`, costed through the same operator estimator used by execution, and then treated as an aliased relation by DPccp. The ordinary table remains a relational atom, while its local retrieval predicates can independently use `OperatorTree`; the two planning domains are nested in one `UnifiedPlan` rather than selected as mutually exclusive query modes.

Use `text_similarity_join`, `graph_join`, `hybrid_join`, or `cross_paradigm_join` when the pair predicate is respectively token overlap, graph connectivity, structured equality plus vector similarity, or graph-property to document-field equality. See [Retrieval SQL](../sql/06-retrieval.md#operator-joins-as-sql-sources) for exact signatures and output columns.

## 10. Evaluate before tuning

Measure exact recall, latency distributions, index build time, storage size, and relevance metrics on held out queries. Tune HNSW `ef_search` or IVF `probes` only against those measurements, and re-evaluate after data distribution changes.
