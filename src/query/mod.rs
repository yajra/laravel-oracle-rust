//! Queries hold data until compiled. Identifiers are quoted and values are bound in SQL order.
mod expression;
#[cfg(feature = "oci")]
mod metadata;
#[cfg(feature = "oci")]
pub(crate) use metadata::JsonColumns;
mod select;
mod write;

use crate::{Error, OracleConfig, Result, Value};
pub(crate) use expression::ident;
pub use expression::{
    Column, DatePart, Op, Order, Predicate, RegexMode, between_query, col, exists,
};
use select::Select;
pub use select::{Aggregate, Join, Lock};
pub use write::Assignment;

#[derive(Clone, PartialEq, Default)]
pub struct Statement {
    pub sql: String,
    pub bindings: Vec<Value>,
}

impl std::fmt::Debug for Statement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Statement")
            .field("sql", &self.sql)
            .field("bind_count", &self.bindings.len())
            .finish()
    }
}

struct Compiler<'a> {
    config: &'a OracleConfig,
    bindings: Vec<Value>,
    label: usize,
}

impl<'a> Compiler<'a> {
    fn new(config: &'a OracleConfig) -> Self {
        Self {
            config,
            bindings: vec![],
            label: 0,
        }
    }
    fn bind(&mut self, value: &Value) -> String {
        self.bindings.push(value.clone());
        format!(":{}", self.bindings.len())
    }
    fn bind_list(&mut self, values: &[Value]) -> String {
        values
            .iter()
            .map(|v| self.bind(v))
            .collect::<Vec<_>>()
            .join(", ")
    }
    fn finish(self, sql: String) -> Statement {
        Statement {
            sql,
            bindings: self.bindings,
        }
    }
}

impl AsRef<OracleConfig> for OracleConfig {
    fn as_ref(&self) -> &OracleConfig {
        self
    }
}
impl OracleConfig {
    /// Build SQL without connecting to the database.
    pub fn table(&self, name: &str) -> Query<'_> {
        Query::new(self, name)
    }

    pub(crate) fn qualified_name(&self, name: &str) -> Result<(Option<String>, String)> {
        let (owner, name) = if let Some((owner, name)) = name.split_once('.') {
            if owner.is_empty() || name.contains('.') {
                return Err(Error::Invalid("expected [schema.]table".into()));
            }
            (Some(owner.to_owned()), name)
        } else {
            (
                (!self.prefix_schema.is_empty()).then(|| self.prefix_schema.clone()),
                name,
            )
        };
        if name.is_empty() || name.contains('\0') {
            return Err(Error::Invalid("expected a table name".into()));
        }
        Ok((owner, format!("{}{name}", self.prefix)))
    }

    pub fn table_name(&self, name: &str) -> Result<String> {
        let (owner, table) = self.qualified_name(name)?;
        Ok(match owner {
            Some(owner) => format!("{}.{}", ident(&owner), ident(&table)),
            None => ident(&table),
        })
    }

    fn aliased_table(&self, name: &str) -> Result<String> {
        let (table, alias) = expression::alias(name);
        let (table, alias) = if alias.is_none() {
            table
                .split_once(char::is_whitespace)
                .map_or((table, None), |(name, alias)| (name, Some(alias.trim())))
        } else {
            (table, alias)
        };
        let mut sql = self.table_name(table)?;
        if let Some(alias) = alias {
            if alias.is_empty() {
                return Err(Error::Invalid("empty alias".into()));
            }
            sql.push(' ');
            sql.push_str(&ident(&format!("{}{alias}", self.prefix)));
        }
        Ok(sql)
    }
}

/// A reusable query bound either to a configuration (compilation) or an open connection.
pub struct Query<'a, D = OracleConfig> {
    pub(crate) db: &'a D,
    plan: Select,
}
impl<D> Clone for Query<'_, D> {
    fn clone(&self) -> Self {
        Self {
            db: self.db,
            plan: self.plan.clone(),
        }
    }
}
impl<'a, D: AsRef<OracleConfig>> Query<'a, D> {
    pub(crate) fn new(db: &'a D, table: &str) -> Self {
        Self {
            db,
            plan: Select::new(table),
        }
    }
    pub fn to_sql(&self) -> Result<Statement> {
        let mut c = Compiler::new(self.db.as_ref());
        let sql = c.select(&self.plan)?;
        Ok(c.finish(sql))
    }
}
