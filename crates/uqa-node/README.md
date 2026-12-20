# UQA for Node.js

`@cognica-io/uqa` provides embedded UQA Engine bindings and direct local or Cloud HTTP SQL for Node.js.

## Install

```sh
npm install @cognica-io/uqa@0.8.0
```

The installation selects one prebuilt native addon from the `@cognica-io` npm organization for the current operating system and CPU. Supported packages cover Linux glibc on x64 and arm64, macOS on x64 and arm64, and Windows MSVC on x64 and arm64.

Applications that use only remote HTTP SQL can omit the optional native packages:

```sh
npm install --omit=optional @cognica-io/uqa@0.8.0
```

`HttpEngine`, `HttpSQLStream`, `SQLParam`, `vector`, and `tensor` run in JavaScript on Node.js 16 or newer using Node's built-in HTTP modules. They require no Rust toolchain, native addon, or embedded database. The package loads the native addon only when embedded `Engine` functionality is used. Both CommonJS and ESM support the main package and the explicit `@cognica-io/uqa/http` entry point.

Embedded native addons include the Lucene-compatible Nori dictionary and analyzer by default. Use `list_analyzers()` and `analyze_text('nori', input)` through `Engine.sql` to inspect Korean token graphs, morphology, offsets, and positions.

Save this example in an `.mjs` file so it can use ESM and top-level `await`:

```javascript
import { HttpEngine, SQLParam } from "@cognica-io/uqa/http";

const engine = HttpEngine.fromEnv();
const result = await engine.sql("SELECT $1 AS id", [SQLParam.scalar(42)]);
console.log(result.rows);
```

An explicit URL and token or `fromEnv()` needs no CLI. The asynchronous `local()` and `cloud()` constructors invoke the installed `uqa` CLI once to resolve a project, then send SQL directly over HTTP.

## Use

`new Engine()` creates an in-memory database. It accepts one optional `ExtensionRegistry`. Omitting it or passing `null` or `undefined` selects the default registry. A path, any other argument type, or extra arguments raise a `TypeError` before the constructor opens a database.

Use `Engine.open(path)` for a plain SQLite database, `Engine.openEncrypted(path, key)` for SQLCipher, or `Engine.openAuto(path, key)` to detect an existing file's format. The key is optional for automatic detection of plain files. Close the handle with `engine.close()` when finished.

```javascript
import { Engine } from "@cognica-io/uqa";

const engine = new Engine();
const result = await engine.sql("SELECT 1 AS n");
console.log(result.rows);
engine.close();
```

See the [UQA Engine manual](https://github.com/cognica-io/uqa-engine/blob/v0.8.0/docs/manual/reference/08-bindings-and-extensions.md) for the complete Node.js binding contract.

For existing installations, read the [0.8.0 upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.8.0/docs/manual/reference/10-upgrading.md).

## License

Official native packages embed the pinned Nori dictionary. `THIRD-PARTY/` contains the complete Lucene, MeCab-ko-dic, and JDK Unicode notices, modification attribution, and original resource/model manifests. The manifests describe source resources; the dictionary bytes are embedded in the native addon and require no separate download. `THIRD-PARTY/` also contains the notices of the PostgreSQL code that the engine includes: the range sorting adaptation, and the PostgreSQL regular expression engine, whose notice reproduces its PostgreSQL License, Henry Spencer's license and the Tcl license unchanged.

UQA Engine development sources and releases beginning with 0.6.2 use Apache-2.0. Already published versions retain their distributed terms. See the included `LICENSE` and `LICENSING.md` files.
