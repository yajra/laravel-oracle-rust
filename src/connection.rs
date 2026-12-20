//! Native Oracle execution. A connection and its transaction stay on the same worker.
use crate::{
    Decode, Error, FromRow, OracleConfig, Query, Result, Row, Statement, Value, Values, col,
    config::session_sql,
    query::{Aggregate, Assignment},
};
use oracle::{
    Connector, InitParams, SqlValue,
    sql_type::{Blob, Clob, Nclob, OracleType, ToSql},
};
use std::{
    cell::{Cell, RefCell},
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
};

impl From<oracle::Error> for Error {
    fn from(e: oracle::Error) -> Self {
        Self::Database {
            code: e.oci_code().unwrap_or_default(),
            message: e.to_string(),
        }
    }
}

impl ToSql for Value {
    fn oratype(&self, _: &oracle::Connection) -> oracle::Result<OracleType> {
        Ok(match self {
            Self::Null => OracleType::Varchar2(1),
            Self::Integer(_) | Self::Float(_) | Self::Bool(_) => OracleType::Number(0, 0),
            Self::Bytes(_) | Self::Blob(_) => OracleType::BLOB,
            Self::Clob(_) => OracleType::CLOB,
            Self::Text(v) | Self::Json(v) if v.len() >= crate::value::CLOB_THRESHOLD => {
                OracleType::CLOB
            }
            Self::Text(v) | Self::Json(v) => OracleType::Varchar2(v.len().max(1) as u32),
        })
    }
    fn to_sql(&self, val: &mut SqlValue<'_>) -> oracle::Result<()> {
        match self {
            Self::Null => val.set_null(),
            Self::Integer(n) => n.to_sql(val),
            Self::Bool(b) => i32::from(*b).to_sql(val),
            Self::Float(n) => n.to_sql(val),
            Self::Bytes(v) => v.to_sql(val),
            Self::Blob(_) => Err(oracle::Error::new(
                oracle::ErrorKind::InvalidOperation,
                "bind BLOB streams through laravel_oracle::Connection",
            )),
            Self::Text(s) | Self::Clob(s) | Self::Json(s) => s.to_sql(val),
        }
    }
}

// Keep temporary locators alive until OCI has finished with every bind.
pub(crate) struct Params<'a> {
    values: &'a [Value],
    blobs: Vec<(usize, Blob)>,
}
impl Params<'_> {
    fn refs(&self) -> Vec<&dyn ToSql> {
        let mut params = self
            .values
            .iter()
            .map(|v| v as &dyn ToSql)
            .collect::<Vec<_>>();
        for (i, blob) in &self.blobs {
            params[*i] = blob;
        }
        params
    }
}

// Reading the whole locator handles empty BLOBs and avoids splitting UTF-16 surrogate pairs.
fn read_lob(mut lob: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    lob.read_to_end(&mut bytes)
        .map_err(|e| match e.downcast::<oracle::Error>() {
            Ok(e) => Error::from(e),
            Err(e) => Error::Decode(format!("reading LOB: {e}")),
        })?;
    Ok(bytes)
}

pub(crate) fn read_blob(lob: Option<Blob>, stream: bool) -> Result<Value> {
    if stream {
        lob.map(crate::BlobStream::new).transpose().map(Value::from)
    } else {
        lob.map(read_lob).transpose().map(Value::from)
    }
}

pub(crate) fn read_clob(lob: Option<impl Read>) -> Result<Value> {
    let Some(bytes) = lob.map(read_lob).transpose()? else {
        return Ok(Value::Null);
    };
    String::from_utf8(bytes)
        .map(Value::Text)
        .map_err(|e| Error::Decode(format!("invalid CLOB text: {e}")))
}

impl Connection {
    pub(crate) fn decode_row(&self, row: oracle::Row) -> Result<Row> {
        let mut fields = Vec::with_capacity(row.column_info().len());
        for (index, info) in row.column_info().iter().enumerate() {
            let value = match info.oracle_type() {
                OracleType::CLOB => read_clob(row.get::<_, Option<Clob>>(index)?)?,
                OracleType::NCLOB => read_clob(row.get::<_, Option<Nclob>>(index)?)?,
                OracleType::BLOB => read_blob(row.get(index)?, self.config.blob_as_stream)?,
                OracleType::Raw(_) | OracleType::LongRaw => {
                    Value::from(row.get::<_, Option<Vec<u8>>>(index)?)
                }
                kind @ (OracleType::Date
                | OracleType::Timestamp(_)
                | OracleType::TimestampTZ(_)
                | OracleType::TimestampLTZ(_)) => {
                    self.formats
                        .borrow()
                        .decode(&self.raw, kind, row.get(index)?)?
                }
                OracleType::Boolean => Value::from(row.get::<_, Option<bool>>(index)?),
                _ => Value::from(row.get::<_, Option<String>>(index)?),
            };
            fields.push((info.name().to_owned(), value));
        }
        Ok(Row::new(fields))
    }
}

/// A single session. Use `transaction` to group writes and `table` to build queries.
pub struct Connection {
    pub(crate) raw: oracle::Connection,
    config: OracleConfig,
    depth: Cell<u32>,
    formats: RefCell<crate::temporal::Formats>,
    refresh_statements: Cell<bool>,
    pub(crate) column_cache: RefCell<crate::query::ColumnCache>,
}

impl AsRef<OracleConfig> for Connection {
    fn as_ref(&self) -> &OracleConfig {
        &self.config
    }
}

impl OracleConfig {
    pub fn connect(&self) -> Result<Connection> {
        let descriptor = self.descriptor()?;
        if !self.charset.is_empty() && !self.charset.eq_ignore_ascii_case("AL32UTF8") {
            return Err(Error::Config("the native Rust driver uses AL32UTF8".into()));
        }
        if !self.external_auth && (self.username.trim().is_empty() || self.password.is_empty()) {
            return Err(Error::Config(
                "set DB_USERNAME and DB_PASSWORD for password authentication".into(),
            ));
        }
        let client_dir = self
            .client_lib_dir
            .clone()
            .or_else(|| std::env::var_os("OCI_LIB_DIR").map(Into::into));
        if let Some(dir) = client_dir.filter(|dir| !dir.as_os_str().is_empty()) {
            InitParams::new().oracle_client_lib_dir(dir)?.init()?;
        }
        let (user, password) = if self.external_auth {
            ("", "")
        } else {
            (self.username.as_str(), self.password.as_str())
        };
        let mut connector = Connector::new(user, password, descriptor);
        connector.external_auth(self.external_auth);
        let raw = connector.connect()?;
        Connection::from_native(raw, self.clone())
    }
}

impl Connection {
    /// Wrap an existing rust-oracle connection, including one acquired from an application pool.
    pub fn from_native(mut raw: oracle::Connection, config: OracleConfig) -> Result<Self> {
        raw.set_autocommit(false);
        if let Some(sql) = config.session_sql()? {
            raw.execute(&sql, &[])?;
        }
        Ok(Self {
            raw,
            formats: RefCell::new(crate::temporal::Formats::new(&config)),
            config,
            depth: Cell::new(0),
            refresh_statements: Cell::new(false),
            column_cache: RefCell::default(),
        })
    }
    pub fn native(&self) -> &oracle::Connection {
        &self.raw
    }
    pub fn config(&self) -> &OracleConfig {
        &self.config
    }
    pub fn table(&self, name: &str) -> Query<'_, Self> {
        Query::new(self, name)
    }

    pub fn set_session_vars(&self, vars: &[(&str, &str)]) -> Result<()> {
        let vars = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>();
        if let Some(sql) = session_sql(&vars)? {
            self.raw.execute(&sql, &[])?;
            self.formats.borrow_mut().update(vars.iter());
            self.clear_metadata_cache();
        }
        Ok(())
    }
    pub fn set_date_format(&self, format: &str) -> Result<()> {
        self.set_session_vars(&[
            ("NLS_DATE_FORMAT", format),
            ("NLS_TIMESTAMP_FORMAT", format),
        ])
    }
    pub fn set_schema(&mut self, schema: &str) -> Result<()> {
        self.set_session_vars(&[("CURRENT_SCHEMA", schema)])?;
        self.config.schema = Some(schema.into());
        Ok(())
    }
    /// Change qualification for subsequent queries without changing the database session.
    pub fn set_schema_prefix(&mut self, prefix: &str) {
        self.config.prefix_schema = prefix.into();
        self.clear_metadata_cache();
    }
    pub fn schema_name(&self) -> &str {
        if !self.config.prefix_schema.is_empty() {
            &self.config.prefix_schema
        } else {
            self.config
                .schema
                .as_deref()
                .unwrap_or(&self.config.username)
        }
    }
    pub fn server_version(&self) -> Result<String> {
        self.raw
            .query_row_as("select banner from v$version where rownum = 1", &[])
            .map_err(Into::into)
    }
    pub fn thread_count(&self) -> Result<Option<u64>> {
        match self.raw.query_row_as("select count(*) from v$session", &[]) {
            Ok(n) => Ok(Some(n)),
            Err(e) if e.oci_code() == Some(942) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn use_case_insensitive_session(&self) -> Result<()> {
        self.set_session_vars(&[("NLS_COMP", "LINGUISTIC"), ("NLS_SORT", "BINARY_CI")])
    }
    pub fn use_case_sensitive_session(&self) -> Result<()> {
        self.set_session_vars(&[("NLS_COMP", "BINARY"), ("NLS_SORT", "BINARY")])
    }

    fn params<'a>(&self, values: &'a [Value]) -> Result<Params<'a>> {
        let mut blobs = Vec::new();
        for (i, value) in values.iter().enumerate() {
            if let Value::Blob(stream) = value {
                blobs.push((i, stream.bind(&self.raw)?));
            }
        }
        Ok(Params { values, blobs })
    }

    fn query_rows(
        &self,
        sql: &str,
        values: &[Value],
    ) -> Result<oracle::ResultSet<'static, oracle::Row>> {
        // OCI 21 can reuse the old SELECT * column list after ALTER TABLE.
        // Flush once after a group of changes, preserving the session's cache limit.
        if self.refresh_statements.get() {
            let size = self.raw.stmt_cache_size()?;
            if size > 0 {
                self.raw.set_stmt_cache_size(0)?;
                self.raw.set_stmt_cache_size(size)?;
            }
            self.refresh_statements.set(false);
        }
        // Implicit CLOB-to-text fetches can corrupt supplementary characters on OCI 21.
        Ok(self
            .raw
            .statement(sql)
            .lob_locator()
            .build()?
            .into_result_set(&self.params(values)?.refs())?)
    }

    /// Native Oracle placeholders are positional (:1, :2, ...).
    pub fn select<T: FromRow>(&self, sql: &str, values: &[Value]) -> Result<Vec<T>> {
        self.query_rows(sql, values)?
            .map(|row| T::from_row(self.decode_row(row?)?))
            .collect()
    }

    /// Process results as they arrive, without collecting the entire result set.
    pub fn each<T: FromRow>(
        &self,
        sql: &str,
        values: &[Value],
        mut f: impl FnMut(T) -> Result<()>,
    ) -> Result<()> {
        for row in self.query_rows(sql, values)? {
            f(T::from_row(self.decode_row(row?)?)?)?;
        }
        Ok(())
    }

    /// Refresh native column metadata and OCI result columns after DDL on another session or through `native()`.
    pub fn clear_metadata_cache(&self) {
        self.column_cache.borrow_mut().clear();
        self.refresh_statements.set(true);
    }

    pub fn execute(&self, sql: &str, values: &[Value]) -> Result<u64> {
        if let Some(verb) = sql.split_whitespace().next()
            && matches!(
                verb.to_ascii_lowercase().as_str(),
                "create" | "alter" | "drop" | "rename" | "begin" | "declare"
            )
        {
            self.clear_metadata_cache();
        }
        self.write(|| {
            let mut stmt = self.raw.statement(sql).lob_locator().build()?;
            stmt.execute(&self.params(values)?.refs())?;
            Ok(stmt.row_count()?)
        })
    }
    fn execute_statement(&self, sql: Statement) -> Result<u64> {
        self.execute(&sql.sql, &sql.bindings)
    }

    pub(crate) fn write<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.depth.get() == 0 {
            self.transaction(|_| f())
        } else {
            f()
        }
    }

    pub fn transaction_level(&self) -> u32 {
        self.depth.get()
    }

    /// Outside a transaction, each successful write commits. Nested calls use Oracle savepoints.
    pub fn transaction<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let depth = self.depth.get();
        let savepoint = format!("laravel_oracle_{depth}");
        if depth > 0 {
            self.raw.execute(&format!("savepoint {savepoint}"), &[])?;
        }
        self.depth.set(depth + 1);
        let result = catch_unwind(AssertUnwindSafe(|| f(self)));
        self.depth.set(depth);
        let rollback = || {
            if depth == 0 {
                self.raw.rollback()
            } else {
                self.raw
                    .execute(&format!("rollback to savepoint {savepoint}"), &[])
                    .map(|_| ())
            }
        };
        match result {
            Ok(Ok(value)) => {
                if depth == 0
                    && let Err(error) = self.raw.commit()
                {
                    // Deferred constraints can fail at commit. Keep the original OCI error.
                    let _ = self.raw.rollback();
                    return Err(error.into());
                }
                Ok(value)
            }
            Ok(Err(error)) => {
                let result = rollback();
                if !self.config.is_lost_connection(&error) {
                    result?;
                }
                Err(error)
            }
            Err(panic) => {
                let _ = rollback();
                resume_unwind(panic)
            }
        }
    }

    fn returning(&self, sql: Statement) -> Result<i64> {
        self.write(|| {
            let params = self.params(&sql.bindings)?;
            let mut binds = params.refs();
            let out = OracleType::Number(19, 0);
            binds.push(&out);
            let mut stmt = self.raw.statement(&sql.sql).lob_locator().build()?;
            stmt.execute(&binds)?;
            let ids: Vec<i64> = stmt.returned_values(binds.len())?;
            ids.into_iter()
                .next()
                .ok_or_else(|| Error::Decode("insert did not return a key".into()))
        })
    }
}

impl Query<'_, Connection> {
    /// Iterate over database rows without collecting them. Dropping the iterator closes the cursor.
    pub fn cursor<T: FromRow>(&self) -> Result<impl Iterator<Item = Result<T>> + '_> {
        let stmt = self.retrieval_sql()?;
        let hidden = self.pagination_field();
        Ok(self
            .db
            .query_rows(&stmt.sql, &stmt.bindings)?
            .map(move |row| {
                let mut row = self.db.decode_row(row?)?;
                if let Some(name) = hidden {
                    row.strip_pagination(name);
                }
                T::from_row(row)
            }))
    }
    pub fn get<T: FromRow>(&self) -> Result<Vec<T>> {
        self.cursor()?.collect()
    }
    pub fn first<T: FromRow>(&self) -> Result<Option<T>> {
        self.take_first().cursor()?.next().transpose()
    }
    pub fn find<T: FromRow>(&self, id: impl Into<Value>) -> Result<Option<T>> {
        self.clone().filter(col("id").eq(id)).first()
    }
    pub fn exists(&self) -> Result<bool> {
        let sql = self.exists_sql()?;
        let matched: i32 = self
            .db
            .raw
            .query_row_as(&sql.sql, &self.db.params(&sql.bindings)?.refs())?;
        Ok(matched == 1)
    }
    pub fn pluck<T: FromRow>(&self, column: &str) -> Result<Vec<T>> {
        self.clone().select([column]).get()
    }
    pub fn value<T: FromRow>(&self, column: &str) -> Result<Option<T>> {
        self.clone().select([column]).first()
    }
    pub fn count(&self) -> Result<u64> {
        let sql = self.count_sql()?;
        Ok(self
            .db
            .raw
            .query_row_as(&sql.sql, &self.db.params(&sql.bindings)?.refs())?)
    }
    pub fn aggregate<T: Decode>(&self, function: Aggregate, column: &str) -> Result<T> {
        let sql = self.aggregate_sql(function, column)?;
        let row = self
            .db
            .raw
            .query_row(&sql.sql, &self.db.params(&sql.bindings)?.refs())?;
        self.db.decode_row(row)?.at(0)
    }
    pub fn min<T: Decode>(&self, column: &str) -> Result<Option<T>> {
        self.aggregate(Aggregate::Min, column)
    }
    pub fn max<T: Decode>(&self, column: &str) -> Result<Option<T>> {
        self.aggregate(Aggregate::Max, column)
    }
    pub fn avg<T: Decode>(&self, column: &str) -> Result<Option<T>> {
        self.aggregate(Aggregate::Avg, column)
    }
    pub fn sum<T: Decode>(&self, column: &str) -> Result<T> {
        let value = self.aggregate::<Option<T>>(Aggregate::Sum, column)?;
        match value {
            Some(n) => Ok(n),
            None => T::decode(&Value::Integer(0)),
        }
    }
    pub fn count_column(&self, column: &str) -> Result<u64> {
        self.aggregate(Aggregate::Count, column)
    }

    #[cfg(feature = "laravel")]
    pub fn paginate<T: FromRow>(&self, per_page: u64) -> Result<laravel::pagination::Paginator<T>> {
        let page = laravel::pagination::current_page();
        let per_page = per_page.max(1);
        let paged = self.clone().for_page(page, per_page)?;
        let total = self.count()?;
        let items = if total == 0 { vec![] } else { paged.get()? };
        Ok(laravel::pagination::Paginator::new(
            items, total, per_page, page,
        ))
    }

    pub fn insert(&self, values: Values) -> Result<u64> {
        self.insert_many(&[values])
    }
    pub fn insert_many(&self, rows: &[Values]) -> Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        self.db.execute_statement(self.insert_sql(rows)?)
    }
    pub fn insert_get_id(&self, row: Values) -> Result<i64> {
        self.insert_returning(row, "id")
    }
    pub fn insert_returning(&self, row: Values, key: &str) -> Result<i64> {
        self.db.returning(self.insert_get_id_sql(&row, key)?)
    }
    pub fn insert_using(&self, names: &[&str], source: Self) -> Result<u64> {
        self.db
            .execute_statement(self.insert_using_sql(names, source)?)
    }
    pub fn insert_or_ignore(&self, rows: &[Values]) -> Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        self.db.execute_statement(self.insert_or_ignore_sql(rows)?)
    }
    pub fn upsert(&self, rows: &[Values], keys: &[&str], update: &[&str]) -> Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        self.db
            .execute_statement(self.upsert_sql(rows, keys, update)?)
    }
    pub fn update(&self, values: Values) -> Result<u64> {
        self.db.execute_statement(self.update_sql(&values)?)
    }
    pub fn update_from(&self, values: &[(&str, Assignment)]) -> Result<u64> {
        self.db.execute_statement(self.update_from_sql(values)?)
    }
    pub fn increment_each(&self, amounts: &[(&str, i64)], extra: Values) -> Result<u64> {
        self.db
            .execute_statement(self.increment_each_sql(amounts, &extra)?)
    }
    pub fn decrement_each(&self, amounts: &[(&str, i64)], extra: Values) -> Result<u64> {
        self.db
            .execute_statement(self.decrement_each_sql(amounts, &extra)?)
    }
    pub fn decrement(&self, column: &str, amount: i64) -> Result<u64> {
        self.decrement_each(&[(column, amount)], vec![])
    }
    pub fn increment(&self, column: &str, amount: i64) -> Result<u64> {
        self.db
            .execute_statement(self.increment_sql(column, amount)?)
    }
    pub fn delete(&self) -> Result<u64> {
        self.db.execute_statement(self.delete_sql()?)
    }
    pub fn truncate(&self, cascade: bool) -> Result<()> {
        self.db.execute_statement(self.truncate_sql(cascade)?)?;
        Ok(())
    }
}
