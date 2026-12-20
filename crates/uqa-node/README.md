# UQA for Node.js

`@cognica-io/uqa` provides embedded UQA Engine bindings and direct local or Cloud HTTP SQL for Node.js.

## Install

```sh
npm install @cognica-io/uqa@0.8.0
```

npm selects a prebuilt addon for Linux x64 and ARM64, macOS ARM64, or Windows MSVC x64 and ARM64. The Linux addons in `0.8.0` require glibc 2.39 or newer.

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

## Next.js

Use the Node.js runtime for a server route that sends SQL over HTTP. Import `HttpEngine` from `@cognica-io/uqa/http` and keep the URL and token on the server. This entry point works with optional dependencies omitted and needs no `serverExternalPackages` setting.

For an embedded database, install the optional package for the deployment platform and add `serverExternalPackages: ["@cognica-io/uqa"]` to the Next.js configuration. Install `server-only` and put `import "server-only"` at the start of the module that imports `Engine`. Next.js then rejects any Client Component that imports that module. Keep database access in a server route or a Server Component.

## Use

Use `new Engine()` or `new Engine(extensions)`. The optional `extensions` argument accepts an `ExtensionRegistry`. Omitting it or passing `null` or `undefined` selects the default registry.

For a file, use `Engine.open(path)` for plain SQLite, `Engine.openEncrypted(path, key)` for SQLCipher or `Engine.openAuto(path, key)` to detect an existing file's format. The key is optional for automatic detection of plain files.

Each successful call returns an independent `Engine` handle. The constructor creates an in-memory database. Opening a database does not start a SQL transaction. Close the handle with `engine.close()` when finished.

In version 0.8.0, the constructor can silently ignore extra arguments. For example, `new Engine(undefined, "data.db")` creates an in-memory database and leaves the file untouched. Use `Engine.open("data.db")` to persist data. The updated constructor in this source tree rejects a path, a value of the wrong type or extra arguments with a `TypeError` before opening a database.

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
