# Oracle for Laravel in Rust

`laravel-oracle-rust` is a native Rust port of [Laravel OCI8 13.17.1](https://github.com/yajra/laravel-oci8/tree/6312651883e6203bf572981cc9458bc350185db4). It provides Oracle connections, queries, schema changes, stored routines, model persistence, authentication and validation. Applications import the library as `laravel_oracle`.

Register the Oracle [service provider](https://github.com/laravel/rust-framework/blob/v0.4.0/docs/packages.md) and inject `Oracle`. Laravel for Rust 0.4 has a [fixed set of database drivers](https://github.com/laravel/rust-framework/blob/v0.4.0/crates/database/src/db.rs#L99-L108). Setting `DB_CONNECTION=oracle` cannot switch Laravel's built-in `laravel::db`, models, database-backed cache, queue or migration commands to Oracle. Those facilities continue to use their own supported driver.

## Run the example

Use Rust 1.99 or newer and install Oracle Client or Instant Client for your machine's architecture. Both examples query Oracle's `DUAL` table. A login with `CREATE SESSION` is sufficient on Oracle Free. Leave `DB_PREFIX` and `DB_SCHEMA_PREFIX` empty.

From the repository root, create your local settings file once. Skip the copy if you already have a `.env`.

```sh
cp -n .env.example .env
chmod 600 .env
```

Set `DB_USERNAME` and `DB_PASSWORD` in `.env`. The [example settings](.env.example) target `127.0.0.1:1521/FREEPDB1`. Adjust `DB_HOST`, `DB_PORT`, `DB_SERVICE_NAME` and `DB_SERVER_VERSION` for your database. For a SID, clear `DB_SERVICE_NAME` and use `DB_DATABASE`. You can also set `DB_TNS` directly. If the client is outside the library search path, set `OCI_LIB_DIR` to the directory containing the client libraries.

```sh
cargo run --locked --example laravel -- serve --host 127.0.0.1 --port 8099
```

In another terminal, run `curl http://127.0.0.1:8099/api/oracle` and expect `[{"dummy":"X"}]`. Laravel reads `.env` at startup. Restart the server after editing it. Exported variables take precedence over values in the file.

The standalone OCI example reads process variables only. With the same connection settings exported in your shell, run `cargo run --locked --no-default-features --features oci --example connect` and expect `[(42, "HELLO")]`.

## Use in another application

Match the provider to your application's Laravel version. Cargo can install both framework versions, but their `ServiceProvider` traits are incompatible.

| Laravel for Rust | Oracle package | Install |
| --- | --- | --- |
| 0.4.x | 0.2.x | `cargo add laravel-oracle-rust@0.2` |
| 0.3.x | 0.1.x | `cargo add laravel-oracle-rust@0.1` |

For Laravel 0.4, use these dependencies in `Cargo.toml`. Keep any existing `laravel-rust` features.

```toml
[dependencies]
laravel-rust = { version = "0.4", default-features = false }
laravel-oracle-rust = "0.2"
```

For sibling checkouts, replace the Oracle dependency with `laravel-oracle-rust = { path = "../laravel-oracle-rust" }`. For standalone OCI without a Laravel dependency, use `laravel-oracle-rust = { version = "0.2", default-features = false, features = ["oci"] }`.

The complete [HTTP example](examples/laravel.rs) can serve as `src/main.rs`. In an existing application, add the provider and route to its current configuration.

```rust
use laravel::{Application, container::Inject, http::Json};
use laravel_oracle::{Oracle, OracleServiceProvider, Row, col};
use std::process::ExitCode;

async fn oracle(db: Inject<Oracle>) -> laravel::Result<Json<Vec<Row>>> {
    let rows = db
        .run(|conn| conn.table("dual").filter(col("dummy").eq("X")).get::<Row>())
        .await?;
    Ok(Json(rows))
}

fn main() -> ExitCode {
    Application::configure()
        .with_providers(|providers| {
            providers.add(OracleServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.api(|routes| {
                routes.get("/oracle", oracle);
            });
        })
        .run()
}
```

`Oracle::run` opens a session on a Laravel blocking worker and returns an owned result. Put related queries and transactions inside the same closure. Use `move` to pass owned request data. An application with an existing [rust-oracle](https://docs.rs/oracle/0.6.3/oracle/) pool can wrap a checked-out session with `Connection::from_native` on its own blocking worker.

| Cargo features | Available API |
| --- | --- |
| Default (`laravel`) | Provider, injected service, Laravel paginator, session user provider and validation rules, plus OCI support |
| `default-features = false, features = ["oci"]` | Native connections, typed rows, models, PL/SQL, schema operations and transactions |
| `default-features = false` | Configuration and SQL generation, including bind lists, migration DDL and procedure statements |

## Configuration

The provider reads Laravel's environment, including its loaded `.env`. The standalone `OracleConfig::from_env()` reads process variables. `OracleConfig::from_lookup` accepts an application-owned lookup function.

| Settings | Behavior |
| --- | --- |
| `DB_TNS` | An explicit TNS alias, connect descriptor or Easy Connect string takes precedence. |
| `DB_HOST`, `DB_PORT` | Use a single host or comma-separated hosts with failover. Port defaults to 1521. |
| `DB_SERVICE_NAME`, `DB_DATABASE` | Use the service name when set. Otherwise the database is a SID. |
| `DB_USERNAME`, `DB_PASSWORD`, `DB_CHARSET` | The native driver uses AL32UTF8. Set `external_auth` on the typed configuration for external authentication. |
| `OCI_LIB_DIR` | The client library directory is used when OCI is first initialized in the process. |
| `DB_PREFIX`, `DB_SCHEMA_PREFIX`, `ORA_MAX_NAME_LEN` | Table prefix, schema qualification and generated object name limit. The limit defaults to 30 bytes. |
| `DB_SERVER_VERSION` | SQL compatibility defaults to `11g`. The other feature levels are `12c`, `12cR2`, `19c`, `21c` and `23ai`. Configure the server you target. |
| `DB_BLOB_AS_STREAM` | Defaults to false. Enable it to read non-null BLOBs as `BlobStream` values. |
| `DB_EDITION` | Defaults to `ora$base`. An empty value omits the edition. |
| `DB_CONNECT_TIMEOUT`, `DB_LOAD_BALANCE`, `DB_RETRY_COUNT`, `DB_RETRY_DELAY`, `DB_TRANSPORT_CONNECT_TIMEOUT`, `DB_EXPIRE_TIME` | Oracle Net descriptor options depend on the configured server version. |

To use Oracle alongside another Laravel database, provide a separate config through `.with_config(|config, _| { config.set(oracle_settings.clone()); })`. For one request, `db.dynamic(|cfg| cfg.schema = Some("SALES".into()))` returns an independent service. Session defaults can be customized using `session_vars`, `schema`, `session` and `edition`, in that order. Set `skip_session_vars` to bypass initialization. Use `set_schema` for the session's current schema and `set_schema_prefix` for SQL qualification.

## Queries and transactions

The same builder works on `OracleConfig::table` for compilation and `Connection::table` for execution. `to_sql()` returns an ordered `Statement { sql, bindings }`. Identifiers are quoted and uppercased. Values are bound in SQL order. For raw statements, use native `:1`, `:2` placeholders and supply values separately.

```rust
use laravel_oracle::{Connection, Result, Row, col, values};

fn add_job(db: &Connection, name: &str) -> Result<Vec<Row>> {
    db.transaction(|db| {
        let id = db.table("jobs").insert_get_id(values!["name" => name, "budget" => 25])?;
        db.table("jobs").filter(col("id").eq(id)).increment("budget", 5)?;
        db.table("jobs").select(["id", "name", "budget"])
            .filter(col("id").eq(id)).get()
    })
}
```

Successful standalone writes commit automatically. A transaction commits on `Ok` and rolls back on an error or panic. Nested transactions use savepoints. Oracle DDL commits implicitly. Run schema changes outside DML transactions. Connection errors expose `code()`, `is_unique_constraint()` and `is_lost_connection()`. The crate never replays a write automatically.

- Combine `col` predicates with `&`, `|` and `!`. The builder orders joins so an `ON` clause can reference an alias declared later. Binds follow the final SQL order. Cyclic dependencies keep their original order. The builder splits large IN lists, handles version-specific pagination and supports subqueries, joins, lateral joins, grouping, unions and row locks.
- Use `get::<Row>()`, `first::<T>()`, `find::<T>(id)`, `pluck::<T>("name")` or `cursor::<T>()`. Use `for_page(page, size)` for explicit pages. Inside a Laravel request, `paginate::<Row>(15)` uses the query string and returns Laravel's `Paginator`.
- Rows expose lowercase labels. Oracle NUMBERs are read as text to retain precision. Decode explicitly with `row.get::<i64>("id")?` or `row.get::<Option<String>>("name")?`. A missing column is an error. SQL NULL becomes `None`.
- Send a BLOB as `Vec<u8>`, a forced CLOB as `Value::Clob(text)` and SQL NULL as `Value::Null`. Large strings bind as CLOBs. Batch rows must use the same ordered keys.
- For large BLOBs, pass `BlobStream::new(reader)?` in `values!`. This copies from the reader’s current offset. When `DB_BLOB_AS_STREAM=true`, use `row.get::<Option<BlobStream>>("payload")?` for nullable BLOBs. Streams implement `Read` and `Seek`. Each uses an anonymous temporary file so it can outlive the cursor and cross Laravel worker threads. Allow temporary disk space for each open stream. The last clone releases the file.
- Use `options->tags[0]` for a JSON path. JSON predicates require 12c or later. Path updates use `JSON_TRANSFORM` and require a supporting server patch level. Set one path per underlying column per update. Use `Value::Json` for a serialized object or array.
- Simple table reads return native JSON (21c+) and VECTOR (23ai+) as text, including when fetching all columns or reloading a model. For joins or derived queries, use `.add_json("u.options as settings")` or `.add_vector("d.embedding as features")`. For raw SQL or PL/SQL cursors, project `json_serialize(options returning clob) as options` or `vector_serialize(embedding returning clob) as embedding`. Use `clear_metadata_cache()` after DDL issued on another session.
- Use `insert_many`, `upsert`, `insert_using` and `update_from` for bulk or joined writes. In a joined update, `update_from(&[("budget", col("rates.amount").into())])` copies a source column.

## Schema and routines

```rust
use laravel_oracle::{Connection, Result};

fn migrate(db: &Connection) -> Result<()> {
    db.schema().create("jobs", |t| {
        t.id();
        t.string("name", 80);
        t.integer("budget").nullable();
        t.unique(&["name"]);
    })
}
```

`id()` uses an identity column on 12c and later. The 11g path uses a sequence and trigger. Both support `t.id().starting_value(100).increment_by(10)`. The `timestamps()` helper creates nullable `timestamp(0)` columns. Use `Type::Timestamp(Some(6))` for microseconds. `schema().table` adds columns and keys. `columns`, `indexes` and `foreign_keys` return typed metadata. Inspect [the schema module](src/schema) for comments, virtual and invisible columns, Oracle Text indexes, sequence options and constraint handling.

### Spatial, vector and Oracle Text indexes

- `t.geography("location")` uses SRID 4326. Use `t.geometry("point", 0)` for Cartesian coordinates or pass a specific SRID. Create `t.spatial_index("location")` as the owner. A later index preserves existing bounds and SRID. Successful table and column drops clean up the owner's spatial metadata.
- On Oracle 23ai or newer, use `t.vector("embedding", Some(3))` for a fixed dimension or pass `None` for variable dimensions. Create an IVF index with `t.vector_index("embedding")`. Both spatial and vector indexes can be named with `.name("my_index")` and removed with `schema.drop_index("my_index")`.
- For cosine search, use `db.table("docs").select(["id"]).select_vector_distance("embedding", &v, "distance").where_vector_similar_to("embedding", &v, 0.9)`. Similarity filters order nearest first. For independent filtering and ordering, use `where_vector_distance_less_than` and `order_by_vector_distance`.
- Multi-column Oracle Text indexes use the same 30-byte preference names as PHP. Foreign key actions `OnDelete::Restrict` and `OnDelete::NoAction` both use Oracle's default behavior.

Schema-wide operations affect the entire login schema. `drop_all_tables` purges application tables and drops user sequences. `drop_all_views` and `drop_all_types` are separate. These operations require the login's own unprefixed schema. `without_foreign_key_constraints` attempts to restore the original enabled constraints even if the closure fails.

`OracleConfig::dump_schema`, `dump_tables` and `load_schema` use Oracle's original `exp` and `imp` tools. Install those separately and provide a host, service name, username and password. Export to a new file with an extension such as `.dmp`. Exports use `ROWS=N`. Load only trusted files into the same owner. Some Oracle Free installations report `ORA-65047` on owner exports. `dump_tables` can export specific tables in that environment. It does not include the rest of the owner's objects.

Build a `Procedure` with ordered `input`, `out`, `in_out`, `returns` and `cursor` parameters. `db.call(&procedure)` returns output fields. `db.call_with_cursor::<Row>(&procedure)` returns the outputs and one result set. The [live tests](tests/oracle.rs) include runnable examples. Treat raw SQL, virtual column expressions and custom SQL types as trusted application code.

## Models, authentication and validation

Implement `FromRow` and `laravel_oracle::Model` on an application record. Set `TABLE`, override `KEY` when the primary key differs from `id`, and optionally specify `SEQUENCE`. Use `create`, `find`, `update`, `delete` and `query`. Inserts and updates reload database defaults and roll back if the record cannot be decoded.

The [application test](tests/provider.rs) shows a complete user type implementing Laravel's `Authenticatable`, a session login, remember token, password update and validation rules. Add the user provider to the application builder after registering `OracleServiceProvider`.

```rust
.with_services(OracleUsers::<User>::register)
.with_auth(|auth, _| {
    auth.session::<OracleUsers<User>>();
})
```

Use `Rule::custom(oracle.unique("users", "email").ignore(id))` or `Rule::custom(oracle.exists("users", "email"))`. Presence checks temporarily enable case-insensitive comparisons and restore the caller's session settings. A database error remains distinct from a validation rejection.

## Verification

[CI](https://github.com/yajra/laravel-oracle-rust/actions/workflows/ci.yml) runs on pull requests and pushes to `main`. It verifies the packaged crate, tests the release planner and runs the live Oracle tests against disposable Oracle XE 21c and Oracle Free 26ai databases. Each job creates two test users and installs matching versions of Instant Client and the export tools. No database secrets are required.

```sh
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo test --locked --no-default-features
cargo test --locked --no-default-features --features oci
```

The crate’s tests run in Rust. [SQL fixtures](tests/reference.tsv) record connection descriptors, version-specific SQL, binds, schema DDL and PL/SQL calls from [Laravel OCI8 13.14.1](https://github.com/yajra/laravel-oci8/tree/f9fc97af7110faa20cee942ae3da9823b3a7ac15). [Live fixtures](tests/live.tsv) record ordered results, metadata, writes and rollback from the same version. The [original fixture generators](https://github.com/yajra/laravel-oracle-rust/tree/a5e131f8c1e6c165c044235f2f72944bca1e46d5/tests) are available in Git history. The test suite needs no PHP or Composer installation.

Each Rust test can cover several cases from the original suite. [Join ordering](tests/joins.rs), [query compilation](tests/query_grammar.rs) and [schema compilation](tests/schema_grammar.rs) run offline. The suite exercises the Rust provider and models directly. PHP-specific Eloquent, PDO mock and PHPStan tests have no direct Rust equivalent.

For [read-only checks](tests/oracle/read_only.rs) on XE 21c or Free 26ai, use a login with `CREATE SESSION`. Export the connection settings in your shell, including `DB_SERVER_VERSION`, and leave both prefixes empty. The tests use inline data and `DUAL`.

```sh
OCI8_TEST=1 cargo test --locked --test oracle read_only:: -- --ignored
```

Run the full live suite only in a **disposable** Oracle schema. Set `DB_SERVER_VERSION=21c` for XE 21c or `DB_SERVER_VERSION=23ai` for Free 26ai. Use empty table and schema prefixes and a user able to create tables, indexes, triggers, sequences, functions and procedures. The Oracle Text case requires Oracle Text and `CTXAPP`. The export case needs the original `exp` and `imp` executables. Both commands below use `DB_USERNAME` and `DB_PASSWORD`.

```sh
OCI8_TEST=1 cargo test --locked --test oracle -- --include-ignored --skip cross_schema::
OCI8_TEST=1 cargo test --locked --test provider -- --include-ignored
```

The [cross-schema tests](tests/oracle/cross_schema.rs) and [schema reset test](tests/schema_reset.rs) use two logins. Set `OCI8_RESET_USER` and `OCI8_RESET_PASSWORD` for a **second empty disposable schema** with additional view and type creation privileges. The cross-schema tests grant access to their own test objects. The reset test checks the login and refuses a nonempty schema before testing schema-wide removal.

```sh
OCI8_TEST=1 cargo test --locked --test oracle cross_schema:: -- --ignored
OCI8_TEST=1 cargo test --locked --test schema_reset -- --ignored
```

## Releases

The first crates.io release requires an API token and a clean commit on `main`. After that release, configure [Trusted Publishing](https://crates.io/docs/trusted-publishing) for `yajra/laravel-oracle-rust`, workflow `publish.yml` and environment `crates-io`.

For later releases, run [Publish crate](https://github.com/yajra/laravel-oracle-rust/actions/workflows/publish.yml) manually on `main`. It selects the next version from Conventional Commits since the last published source commit, runs CI on the selected revision and verifies the versioned package before publishing. Documentation and CI changes alone skip publication.
