//! Positional PL/SQL calls with named bind variables, including OUT and IN OUT.
use crate::{Error, Result, Value, config::simple_name};

#[derive(Debug, Clone, Copy)]
pub enum Output {
    Number,
    Text(u32),
    Clob,
    Blob,
}

#[derive(Clone)]
struct Param {
    name: String,
    value: Value,
    output: Option<Output>,
}

/// Construct a stored procedure call. Argument order is significant, just as in OCI8.
#[derive(Clone)]
pub struct Procedure {
    name: String,
    args: Vec<Param>,
    result: Option<Output>,
    cursor: Option<String>,
}

impl Procedure {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            args: Vec::new(),
            result: None,
            cursor: None,
        }
    }
    pub fn input(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.args.push(Param {
            name: name.into(),
            value: value.into(),
            output: None,
        });
        self
    }
    pub fn out(self, name: &str, kind: Output) -> Self {
        self.in_out(name, Value::Null, kind)
    }
    pub fn in_out(mut self, name: &str, value: impl Into<Value>, kind: Output) -> Self {
        self.args.push(Param {
            name: name.into(),
            value: value.into(),
            output: Some(kind),
        });
        self
    }
    pub fn cursor(mut self, name: &str) -> Self {
        self.cursor = Some(name.strip_prefix(':').unwrap_or(name).into());
        self
    }
    /// Turn this call into a PL/SQL function returning :result.
    pub fn returns(mut self, kind: Output) -> Self {
        self.result = Some(kind);
        self
    }

    /// Inspect input values and OUT declarations in positional order.
    pub fn parameters(&self) -> impl Iterator<Item = (&str, &Value, Option<Output>)> {
        self.args
            .iter()
            .map(|p| (p.name.as_str(), &p.value, p.output))
    }

    pub fn to_sql(&self) -> Result<String> {
        let parts = self.name.split('.').collect::<Vec<_>>();
        if parts.len() > 3 {
            return Err(Error::Invalid("expected [owner.][package.]routine".into()));
        }
        for part in parts {
            simple_name(part)?;
        }
        let mut seen = std::collections::BTreeSet::new();
        if self.result.is_some() {
            seen.insert("RESULT".to_string());
        }
        let mut names = vec![];
        for name in self.args.iter().map(|s| &s.name).chain(self.cursor.iter()) {
            simple_name(name)?;
            if !seen.insert(name.to_ascii_uppercase()) {
                return Err(Error::Invalid("duplicate bind name".into()));
            }
            names.push(format!(":{name}"));
        }
        let prefix = if self.result.is_some() {
            ":result := "
        } else {
            ""
        };
        let joiner = if self.result.is_some() { ", " } else { "," };
        Ok(format!(
            "begin {prefix}{}({}); end;",
            self.name,
            names.join(joiner)
        ))
    }
}

#[cfg(feature = "oci")]
mod live {
    use super::*;
    use crate::{
        Connection, Decode, FromRow, Row, Values,
        connection::{read_blob, read_clob},
    };
    use oracle::{
        SqlValue,
        sql_type::{Clob, OracleType, RefCursor, ToSql},
    };

    impl Output {
        fn oracle_type(self) -> OracleType {
            match self {
                Self::Number => OracleType::Number(0, 0),
                Self::Text(n) => OracleType::Varchar2(n),
                Self::Clob => OracleType::CLOB,
                Self::Blob => OracleType::BLOB,
            }
        }
        fn read(self, stmt: &oracle::Statement, name: &str, stream: bool) -> Result<Value> {
            match self {
                Self::Clob => read_clob(stmt.bind_value::<_, Option<Clob>>(name)?),
                Self::Blob => read_blob(stmt.bind_value(name)?, stream),
                _ => Ok(Value::from(stmt.bind_value::<_, Option<String>>(name)?)),
            }
        }
    }

    impl ToSql for Param {
        fn oratype(&self, db: &oracle::Connection) -> oracle::Result<OracleType> {
            if let Some(kind) = self.output {
                Ok(kind.oracle_type())
            } else {
                self.value.oratype(db)
            }
        }
        fn to_sql(&self, value: &mut SqlValue<'_>) -> oracle::Result<()> {
            self.value.to_sql(value)
        }
    }

    impl Connection {
        pub fn call(&self, procedure: &Procedure) -> Result<Row> {
            if procedure.cursor.is_some() {
                return Err(Error::Invalid(
                    "use call_with_cursor for a cursor result".into(),
                ));
            }
            self.call_inner::<Row>(procedure).map(|(output, _)| output)
        }

        pub fn call_with_cursor<T: FromRow>(&self, procedure: &Procedure) -> Result<(Row, Vec<T>)> {
            if procedure.cursor.is_none() {
                return Err(Error::Invalid("missing cursor parameter".into()));
            }
            self.call_inner(procedure)
        }

        fn call_inner<T: FromRow>(&self, procedure: &Procedure) -> Result<(Row, Vec<T>)> {
            let sql = procedure.to_sql()?;
            self.write(|| {
                let mut stmt = self.raw.statement(&sql).lob_locator().build()?;
                let result = procedure.result.map(Output::oracle_type);
                let cursor = OracleType::RefCursor;
                let mut binds: Vec<&dyn ToSql> = Vec::new();
                if let Some(output) = &result {
                    binds.push(output);
                }
                let mut blobs = Vec::new();
                for (i, param) in procedure.args.iter().enumerate() {
                    if let Value::Blob(stream) = &param.value {
                        blobs.push((i, stream.bind(self.native())?));
                    }
                }
                let start = binds.len();
                binds.extend(procedure.args.iter().map(|v| v as &dyn ToSql));
                for (i, blob) in &blobs {
                    binds[start + i] = blob;
                }
                if procedure.cursor.is_some() {
                    binds.push(&cursor);
                }
                stmt.execute(&binds)?;
                let mut fields = Vec::new();
                if let Some(kind) = procedure.result {
                    fields.push((
                        "result".into(),
                        kind.read(&stmt, "result", self.config().blob_as_stream)?,
                    ));
                }
                for param in &procedure.args {
                    if let Some(kind) = param.output {
                        fields.push((
                            param.name.clone(),
                            kind.read(&stmt, &param.name, self.config().blob_as_stream)?,
                        ));
                    }
                }
                let mut rows = Vec::new();
                if let Some(name) = &procedure.cursor {
                    let mut cursor: RefCursor = stmt.bind_value(name.as_str())?;
                    for row in cursor.query()? {
                        rows.push(T::from_row(self.decode_row(row?)?)?);
                    }
                }
                Ok((Row::new(fields), rows))
            })
        }

        pub fn execute_function<T: Decode>(
            &self,
            name: &str,
            bindings: Values,
            kind: Output,
        ) -> Result<T> {
            let mut call = Procedure::new(name).returns(kind);
            for (key, value) in bindings {
                call = call.input(&key, value);
            }
            self.call(&call)?.get("result")
        }
        pub fn execute_procedure(&self, name: &str, bindings: Values) -> Result<()> {
            let mut call = Procedure::new(name);
            for (key, value) in bindings {
                call = call.input(&key, value);
            }
            self.call(&call).map(|_| ())
        }
        pub fn execute_procedure_with_cursor<T: FromRow>(
            &self,
            name: &str,
            bindings: Values,
        ) -> Result<Vec<T>> {
            let mut call = Procedure::new(name);
            for (key, value) in bindings {
                call = call.input(&key, value);
            }
            self.call_with_cursor(&call.cursor("cursor"))
                .map(|(_, rows)| rows)
        }
    }
}
