//! Oracle SQL, schema and connection support for Laravel for Rust.
mod config;
mod error;
mod value;

pub use config::{OracleConfig, Version};
pub use error::{Error, Result};
pub use value::{Decode, FromRow, Row, Value, Values};
pub mod query;
pub use query::{Query, Statement, col};
#[cfg(feature = "oci")]
mod connection;
#[cfg(feature = "oci")]
pub use connection::Connection;
#[cfg(feature = "oci")]
pub use oracle;
#[cfg(feature = "laravel")]
mod provider;
#[cfg(feature = "laravel")]
pub use provider::{Oracle, OracleServiceProvider};
mod plsql;
pub mod schema;
pub use plsql::{Output, Procedure};
#[cfg(feature = "oci")]
mod model;
#[cfg(feature = "oci")]
pub use model::Model;
#[cfg(feature = "laravel")]
mod auth;
#[cfg(feature = "laravel")]
mod validation;
#[cfg(feature = "laravel")]
pub use auth::OracleUsers;
#[cfg(feature = "laravel")]
pub use validation::PresenceRule;
#[cfg(feature = "oci")]
mod temporal;
