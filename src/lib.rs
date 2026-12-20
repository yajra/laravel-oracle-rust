//! Oracle SQL, schema and connection support for Laravel for Rust.
//!
//! With default features, register `OracleServiceProvider` and inject `Oracle` into
//! a handler. The service runs blocking OCI work on a Laravel worker. See the
//! [HTTP example](https://github.com/yajra/laravel-oracle-rust/blob/main/examples/laravel.rs).
//! The `oci` feature also works independently of Laravel through `OracleConfig::connect`.
//!
//! With no features, compile SQL and inspect binds without an Oracle client.
//!
//! ```
//! use laravel_oracle::{OracleConfig, Value, col};
//!
//! let config = OracleConfig::default();
//! let query = config.table("users").select(["id"]).filter(col("email").eq("user@example.org"));
//! let statement = query.to_sql()?;
//! assert_eq!(statement.sql, r#"select "ID" from "USERS" where "EMAIL" = :1"#);
//! assert_eq!(statement.bindings, [Value::from("user@example.org")]);
//! # Ok::<(), laravel_oracle::Error>(())
//! ```

#[cfg(feature = "oci")]
mod blob;
#[cfg(feature = "oci")]
pub use blob::BlobStream;
mod config;
mod error;
mod plsql;
pub mod query;
pub mod schema;
mod value;

pub use config::{OracleConfig, Version};
pub use error::{Error, Result};
pub use plsql::{Output, Procedure};
pub use query::{Query, Statement, col};
pub use value::{Decode, FromRow, Row, Value, Values};

#[cfg(feature = "oci")]
mod connection;
#[cfg(feature = "oci")]
mod model;
#[cfg(feature = "oci")]
mod temporal;
#[cfg(feature = "oci")]
pub use connection::Connection;
#[cfg(feature = "oci")]
pub use model::Model;
#[cfg(feature = "oci")]
pub use oracle;

#[cfg(feature = "laravel")]
mod auth;
#[cfg(feature = "laravel")]
mod provider;
#[cfg(feature = "laravel")]
mod validation;
#[cfg(feature = "laravel")]
pub use auth::OracleUsers;
#[cfg(feature = "laravel")]
pub use provider::{Oracle, OracleServiceProvider};
#[cfg(feature = "laravel")]
pub use validation::PresenceRule;
