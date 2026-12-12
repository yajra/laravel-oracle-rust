# Use Oracle as the main Laravel connection

This local patch adds `database-oracle` to [Laravel for Rust 0.3.0](https://github.com/laravel/rust-framework/tree/v0.3.0). It routes Laravel's database manager, query builder, models, migrations and database-backed services through OCI. The application selects the patch. Other workspaces and the Cargo registry remain unchanged.

## Configure an application

Use Rust 1.99 or newer, Python 3, Git and an Oracle Client matching your application architecture. The driver uses identity columns and row limiting from Oracle 12c onward. The live test targets Oracle XE 21c and Oracle Free.

1. From your application's workspace root, run the installer from a sibling checkout of this repository.

   ```sh
   python3 ../laravel-oracle-rust/framework/install.py vendor/laravel-oracle
   ```

   It checks the SHA-256 sums of three published 0.3.0 crates, using Cargo's archive cache first and crates.io if needed. It applies the patch in a temporary directory and prints the paths for Cargo. It refuses to overwrite a modified installation. Run this step in CI before Cargo resolves the workspace, or keep the generated crates in your application.

2. Merge the dependencies into the application's `Cargo.toml`. Put the overrides in the **workspace root** manifest, even when the app is a member. Keep any other Laravel features your app uses. Use the provider from this checkout so it registers the OCI connection factory.

   ```toml
   [dependencies]
   laravel-rust = { version = "=0.3.0", default-features = false, features = ["database-oracle"] }
   laravel-oracle-rust = { path = "../laravel-oracle-rust" }

   [patch.crates-io]
   laravel-rust = { path = "vendor/laravel-oracle/laravel-rust" }
   laravel-rust-database = { path = "vendor/laravel-oracle/laravel-rust-database" }
   laravel-rust-queue = { path = "vendor/laravel-oracle/laravel-rust-queue" }
   ```

   Run `cargo check` once to update the application's lockfile. The framework crates must resolve to these local paths. Recheck the patch before upgrading Laravel.

3. Add the provider to your existing application builder, as in the [example](example/src/main.rs).

   ```rust
   .with_providers(|providers| {
       providers.add(laravel_oracle::OracleServiceProvider);
   })
   ```

4. Set the connection in the application's `.env`. Remove any previous `DATABASE_URL`, `DB_READ_HOSTS` and `DB_WRITE_URL` from both the file and the process environment. Use [the provider's Oracle settings](../.env.example) for the host and service, SID or `DB_TNS`. Leave `DB_PREFIX` and `DB_SCHEMA_PREFIX` empty.

   ```dotenv
   DB_CONNECTION=oracle
   DB_HOST=127.0.0.1
   DB_PORT=1521
   DB_SERVICE_NAME=FREEPDB1
   DB_SERVER_VERSION=23ai
   DB_USERNAME=app
   DB_PASSWORD=replace_me
   ```

5. Restart the app and workers. Inside a Laravel handler, the following query should return `Some("X")`.

   ```rust
   let value = laravel::db::table("dual").value::<String>("dummy").await?;
   ```

Laravel opens pooled sessions on demand. `DB_MAX_CONNECTIONS` limits the pool. Each physical session has an OCI worker thread. Use `laravel::db` for operations that must share a Laravel transaction. Calling the separate `Oracle::run` service opens an independent session.

## Migrations, cache, sessions and queues

Register migrations as in the [example app](example/src/main.rs). Include the [cache, queue and session migrations](example/database/migrations) for the services you use. Run your application's `migrate` command against a provisioned schema with table creation privileges and tablespace quota. Then enable the desired stores and restart the application.

```dotenv
CACHE_STORE=database
QUEUE_CONNECTION=database
SESSION_DRIVER=database
```

These services use the default connection unless configured separately. Keep the application's normal encryption key for web sessions. Existing tables and data on another driver require a separate migration.

Oracle DDL commits implicitly. A failed migration can leave objects behind. Review the schema before retrying. **`migrate:fresh` drops all views and tables in the login schema, including objects outside the application.** Use it only with a dedicated disposable schema.

## Verify this checkout

From the repository root, the installer defaults to `framework/vendor`. Configure `.env` as above to try the HTTP route. The first test command only checks configuration and SQL compilation.

```sh
python3 framework/install.py
export CARGO_TARGET_DIR="$PWD/target"
cargo test --manifest-path framework/example/Cargo.toml
cargo run --manifest-path framework/example/Cargo.toml -- serve --host 127.0.0.1 --port 8099
# In another terminal
curl http://127.0.0.1:8099/api/oracle
```

The response should be `["X"]`. For the [live integration test](example/src/tests.rs), export the connection settings in your shell for an **empty disposable schema**. The test runs four migrations, exercises models, transactions, cache, sessions and a queue worker, and leaves its tables in that schema.

```sh
OCI8_TEST=1 cargo test --manifest-path framework/example/Cargo.toml -- --ignored --test-threads=1
```

## Scope of the patch

- The patch targets conventional Oracle identifiers. Laravel quotes them in uppercase and exposes lowercase result names. Oracle treats empty strings as SQL NULL. Use nullable fields when appropriate.
- Use `db::query!` for interpolated bindings or Oracle placeholders such as `:1` in raw SQL. Use `insert_get_id` for generated integer keys. A locking `first()` uses a single-row fetch. Oracle rejects combining explicit row limits or offsets with `FOR UPDATE`.
- The framework's schema dumps, `refresh_database` schema cloning, full-text and vector queries, and general returning clauses are outside this patch. The optional Laravel `search` crate also requires its own change for the additional driver. Use the injected service for Oracle-specific features such as PL/SQL output parameters.
