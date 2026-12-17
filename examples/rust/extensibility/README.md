# extensibility

```sh
cargo run -p example-extensibility
```

This scenario registers scalar, table, and aggregate Rust callbacks and executes the same data and assertions as the Python, Node.js, and Browser WASM variants.

- `normalize_label` maps one SQL value to one SQL value.
- `repeat_rows` returns named columns and zero or more rows.
- `sum_squares` creates independent state for each SQL aggregate group, observes every input row, and finishes once per group.

The callbacks use `SQLFunctionOptions::read_only(SQLFunctionVolatility::Immutable)`. `SQLFunctionOptions::default()` is deliberately conservative: volatile and permitted to mutate engine state. A declaration that permits engine mutation cannot also claim stable or immutable volatility, and registration rejects that contradictory combination.

The [telemetry package](src/series.rs) registers a time-series model before the database opens. The example installs the extension, creates an instance, appends two samples and reads a half-open interval. Its [descriptor](src/series/layout.rs) defines the operation signatures and available paths. The [reader](src/series/reads.rs) uses bounded pages and primary-key lookups. The [writer](src/series/writes.rs) updates the sample, time index, value index and counter together. See the [SQL example](../../../docs/manual/internals/08-extension-points.md#rust-time-series-example) for calls and migration.

The [window planner](src/series/optimizer.rs) uses published statistics and optional distribution estimates to compare a full scan, a time index and a value index. The [inventory package](src/dictionary.rs) implements a separate integer dictionary. Its [optimizer](src/dictionary/planning.rs) can replace a walk with a point probe. Both packages use the public registration and invocation interfaces in [model support](src/model_support.rs). See [planning model scans](../../../docs/manual/internals/08-extension-points.md#planning-model-scans) for callback inputs and the meaning of EXPLAIN fields.

```sh
cargo test --locked -p example-extensibility -- series::tests
```

The [rational package](src/rational.rs) uses the [installation script](postgresql/extension/rational--1.0.sql) of the PostgreSQL 18.4 reference type. Register the package before opening the database, then run `CREATE EXTENSION rational` to install it. Run `cargo test --locked -p example-extensibility` to compare direct codec calls and stored SQL values with the same reference, reject invalid frames and check dependencies on the installed type. Apply [order.sql](postgresql/order.sql) after installing the type to define the five comparison operators and a default B-tree class. The comparator uses exact numeric products so an index orders fractions by value. The [operator examples](src/rational/tests/operators.rs) also define a second equality operator in a separate schema. They show how the search path affects a new query and how a view keeps its original operator. The [host type codec contract](../../../docs/manual/internals/08-extension-points.md#host-type-codecs) describes the required symbols and limits.

The same package exports `rational.samples`. The [executable](src/series.rs) creates a second database, installs the [ordering operators](postgresql/order.sql), upgrades a model and reads an exact sample through a half-open value interval. Its [SQL walkthrough](../../../docs/manual/internals/08-extension-points.md#exact-measurements-in-a-time-series) explains how to start with exact values or migrate existing measurements. The [index codec](src/rational/order.rs) orders fractions without rounding. The [differential tests](src/series/tests/exact.rs) compare the value index with SQL ordering and check independent integer products, migration, errors and backup restoration.

Host callbacks belong to the engine callback registry and are not stored in a database file. Register them again after creating a new engine process; sessions created from the same engine share the registry.
