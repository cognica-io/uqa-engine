# PostgreSQL TCP server

The development workspace includes the unpublished `uqa-pg-server` crate. It exposes UQA Engine sessions through PostgreSQL's Simple Query and Extended Query protocols on a TCP listener. It is separate from the [HTTP Engine API](09-http-engine.md).

## Start a listener

```sh
cargo run -p uqa-pg-server -- --database /tmp/uqa-pg-server.db --trust
psql 'host=127.0.0.1 port=5433 dbname=uqa user=uqa sslmode=disable'
```

`--database PATH` selects the persistent UQA database file and is required. The SQL database name presented to clients is `uqa`. `--listen ADDRESS` changes the default listener address, `127.0.0.1:5433`.

`--trust` explicitly selects trust authentication: the server does not verify a password. A requested role must exist, have `LOGIN`, and have `CONNECT` on database `uqa`; the new connection executes with that role's privileges. The default engine role is `uqa`. Starting without an authentication policy fails. SSL and GSS encryption requests receive a negative negotiation response.

## Query and session behavior

A connection owns an independent engine session, including its search path, configuration, transaction state, prepared SQL statements, and notification registrations. A Simple Query message can contain multiple SQL statements. Statements produce ordered row descriptions, text rows, PostgreSQL command tags, notices, and errors, followed by the session's actual transaction status. Notices and errors carry their SQLSTATE, detail and hint as separate fields; routine errors also retain their ordered CONTEXT in the protocol W field. Empty messages and zero-column queries retain their distinct protocol responses.

Complete-message parsing and implicit transaction segments follow the [Simple Query engine contract](02-rust-engine-api.md#simple-query-messages). Disconnecting rolls back an open transaction. A cancellation request must present that connection's process identifier and secret; it cancels active work without authorizing queries. `LISTEN` and `NOTIFY` messages are delivered on the owning connection. Startup parameters, including `-c name=value` settings in `options`, become the session's client settings, which `RESET` restores and `pg_settings` reports with the source `client`. The server reports every parameter PostgreSQL 18 reports in `ParameterStatus` messages that the engine defines (`application_name`, `client_encoding`, `DateStyle`, `default_transaction_read_only`, `in_hot_standby`, `integer_datetimes`, `IntervalStyle`, `is_superuser`, `search_path`, `server_encoding`, `server_version`, `session_authorization`, `standard_conforming_strings` and `TimeZone`) at startup and after each change. When a session timeout terminates the session, the server sends the termination at `FATAL` and closes the connection, whether the session was running a query or waiting for one.

Starting the listener opens the database for incoming connections. Each accepted client runs its own login handlers. The server applies command-line `options` before individual startup parameters. It sends initial parameter values and the cancellation key before running login handlers. Handler notices reach the client during startup. Successful login ends with `ReadyForQuery`. A rejecting handler sends its notices followed by a `FATAL` error and closes the connection.

Structured SQL diagnostics preserve separate primary-message, detail, and hint protocol fields. Rewrite-rule completion reports the original command count when it survives; otherwise only a same-kind unconditional INSTEAD action can supply that count.

Result descriptions include PostgreSQL type OIDs, lengths, and modifiers. Scalar domains use their base type in the wire descriptor; domain arrays retain the array type identity. Text output follows the result's declared type, including Boolean output, character padding, temporal precision, interval field restrictions, arrays, and catalog aliases such as `regtype`.

The listener negotiates protocol versions 3.0 and 3.2. It serves one SQL database using trust authentication, without TLS or password authentication. Row descriptions currently omit source-table and source-column identifiers.

## Prepared queries and extension types

Send one statement per `Parse`. Supply the database's type OIDs for known parameters, or omit them and supply enough SQL context to infer each type. For instance, a cast in `SELECT $1::public.label` identifies the input type. `Describe` on the statement reports the selected parameter OIDs and result columns. `Bind` creates a portal with its own choice of text or binary formats. A single format code applies to every field, an empty list selects text and a full list chooses each field separately. SQL NULL uses a length of −1.

The declared type selects the input and output routines. An extension can provide different text, storage and binary representations. Binary formats use the declared receive and send routines, including for values nested in arrays or named composites. A missing binary routine raises `42883`. Resolve user-defined type OIDs in the target database. They can differ between installations of the same package.

`Execute` fetches rows from the portal. A positive row limit controls delivery and can suspend the portal. The server retains the executed result while the portal is suspended. Closing a statement keeps its bound portals usable. `Sync` completes an implicit transaction and releases its portals. An explicit transaction can keep a suspended portal across `Sync`. After a protocol operation fails, send `Sync` to resume processing and inspect `ReadyForQuery` for the transaction status.

## COPY streams

Both protocols support `COPY ... FROM STDIN` and `COPY ... TO STDOUT` with text, CSV and binary streams. For example, a client can export `COPY (SELECT * FROM inventory ORDER BY id) TO STDOUT (FORMAT binary)` and import it with `COPY inventory FROM STDIN (FORMAT binary)` into a table with the same ordered types. Binary COPY uses the column types to interpret each field. It carries no table definition or extension package.

For input, wait for `CopyInResponse`, send `CopyData` frames and finish with `CopyDone`. A field may span frames. `CopyFail` aborts the input statement. For output, read `CopyOutResponse`, the `CopyData` frames and `CopyDone`, then check command completion. With Extended Query, issue `Sync` after the transfer. The [Rust COPY API](02-rust-engine-api.md) uses the same stream codecs and statement semantics.

## Embed a listener

```rust
use std::sync::Arc;
use uqa_engine::Engine;
use uqa_pg_server::{Server, ServerConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Arc::new(Engine::new());
    let mut server = Server::start(
        ServerConfig {
            listen: "127.0.0.1:5433".parse()?,
            trust_authentication: true,
            ..ServerConfig::default()
        },
        engine,
    )?;
    println!("{}", server.local_addr());
    server.shutdown()?;
    Ok(())
}
```

`ServerConfig::max_message_bytes` defaults to 16 MiB and limits frontend messages. `max_protocol_version` limits negotiated protocol versions. `Server::shutdown`, or dropping the server, closes its connections, cancels active work, and joins its workers.

The TCP transaction acceptance tests use independent socket sessions over native SQLite. They require a second writer to commit before the first transaction completes, check READ UNCOMMITTED/READ COMMITTED refresh and REPEATABLE READ/SERIALIZABLE fixed visibility, and verify commit, rollback, savepoint undo and disconnect rollback. Assertions include `CommandComplete`, `ReadyForQuery` transaction status, row column types and values, plus visibility from newly connected sessions. The shared PostgreSQL fixture supplies expected commit/rollback/savepoint outcomes.
