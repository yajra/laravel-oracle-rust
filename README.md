# Oracle for Laravel for Rust

An Oracle connection, query builder and schema builder for Laravel for Rust 0.3.
The implementation is based on [Laravel OCI8 13.14.1](https://github.com/yajra/laravel-oci8/tree/f9fc97af7110faa20cee942ae3da9823b3a7ac15).

## Install locally

```toml
[dependencies]
laravel-rust = "0.3"
laravel-oracle-rust = { path = "../laravel-oracle-rust" }
```

Set `DB_HOST`, `DB_SERVICE_NAME`, `DB_USERNAME` and `DB_PASSWORD` in the application environment.
Set `DB_SERVER_VERSION` for the target Oracle version. The compatibility default is `11g`.
Install Oracle Instant Client for runtime use, setting `OCI_LIB_DIR` if it is outside the loader path.

Register the provider in the application's existing configuration.

```rust,ignore
use laravel_oracle::OracleServiceProvider;

laravel::Application::configure()
    .with_providers(|providers| {
        providers.add(OracleServiceProvider);
    })
```

Inject the Oracle service into a handler.

```rust,ignore
use laravel::{container::Inject, http::Json};
use laravel_oracle::{Oracle, Row, col};

pub async fn index(db: Inject<Oracle>) -> laravel::Result<Json<Vec<Row>>> {
    let rows = db.run(|conn| conn.table("dual").filter(col("dummy").eq("X")).get::<Row>()).await?;
    Ok(Json(rows))
}
```

Laravel 0.3 has a closed database driver enum. The package exposes a separate Oracle service.
Existing `laravel::db` connections and model queries continue using their configured driver.
