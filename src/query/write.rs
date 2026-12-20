use super::{Column, Compiler, Error, OracleConfig, Query, Result, Statement, ident};
use crate::{Value, Values, Version, value::CLOB_THRESHOLD};
use std::collections::BTreeSet;

/// A joined update can copy a column or set a bound value.
#[derive(Clone, Debug)]
pub enum Assignment {
    Column(Column),
    Value(Value),
}
impl From<Column> for Assignment {
    fn from(value: Column) -> Self {
        Self::Column(value)
    }
}
impl<T: Into<Value>> From<T> for Assignment {
    fn from(value: T) -> Self {
        Self::Value(value.into())
    }
}

// Oracle SET targets must be unqualified. Keep dots inside JSON paths intact.
fn target(key: &str) -> &str {
    let base = key.split("->").next().unwrap_or_default();
    base.rfind('.').map_or(key, |dot| &key[dot + 1..])
}

fn columns(row: &Values) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    row.iter()
        .map(|(key, _)| {
            let column = target(key).split("->").next().unwrap_or_default();
            if column.is_empty() || column.contains('\0') {
                return Err(Error::Invalid("expected a column name".into()));
            }
            let id = ident(column);
            if !seen.insert(id.clone()) {
                return Err(Error::Invalid(format!(
                    "only one assignment per column is allowed for {column}"
                )));
            }
            Ok(id)
        })
        .collect()
}

fn batch_columns(rows: &[Values]) -> Result<Vec<String>> {
    let first = rows
        .first()
        .filter(|r| !r.is_empty())
        .ok_or_else(|| Error::Invalid("expected a non-empty batch".into()))?;
    if first
        .iter()
        .any(|(k, _)| k.contains("->") || k.contains('.'))
    {
        return Err(Error::Invalid(
            "use unqualified column names for inserts".into(),
        ));
    }
    if !rows
        .iter()
        .skip(1)
        .all(|row| row.iter().map(|(k, _)| k).eq(first.iter().map(|(k, _)| k)))
    {
        return Err(Error::Invalid(
            "all rows must have the same ordered columns".into(),
        ));
    }
    columns(first)
}

impl<D: AsRef<OracleConfig>> Query<'_, D> {
    fn insert_target(&self) -> Result<String> {
        self.plan.ensure_writable()?;
        if self.plan.joined() || self.plan.limited() || !self.plan.filters.is_empty() {
            return Err(Error::Invalid("inserts require an unfiltered table".into()));
        }
        self.db.as_ref().table_name(&self.plan.table)
    }

    pub fn insert_sql(&self, rows: &[Values]) -> Result<Statement> {
        let table = self.insert_target()?;
        let names = batch_columns(rows)?.join(", ");
        let mut c = Compiler::new(self.db.as_ref());
        let data = if rows.len() == 1 {
            let placeholders = rows[0]
                .iter()
                .map(|(_, v)| c.bind(v))
                .collect::<Vec<_>>()
                .join(", ");
            format!("values ({placeholders})")
        } else {
            c.batch(rows, false)
        };
        Ok(c.finish(format!("insert into {table} ({names}) {data}")))
    }

    /// The last placeholder is an OUT parameter and is not part of the input bindings.
    pub fn insert_get_id_sql(&self, row: &Values, key: &str) -> Result<Statement> {
        let key = ident(if key.is_empty() { "id" } else { key });
        let mut stmt = if row.is_empty() {
            Statement {
                sql: format!(
                    "insert into {} ({key}) values(DEFAULT)",
                    self.insert_target()?
                ),
                bindings: vec![],
            }
        } else {
            self.insert_sql(std::slice::from_ref(row))?
        };
        stmt.sql.push_str(&format!(
            " returning {key} into :{}",
            stmt.bindings.len() + 1
        ));
        Ok(stmt)
    }

    pub fn insert_using_sql(&self, names: &[&str], source: Self) -> Result<Statement> {
        if names.is_empty() {
            return Err(Error::Invalid("missing insert columns".into()));
        }
        let columns = names
            .iter()
            .map(|s| ident(s))
            .collect::<Vec<_>>()
            .join(", ");
        let mut c = Compiler::new(self.db.as_ref());
        let sql = format!(
            "insert into {} ({columns}) {}",
            self.insert_target()?,
            c.select(&source.plan)?
        );
        Ok(c.finish(sql))
    }

    pub fn insert_or_ignore_sql(&self, rows: &[Values]) -> Result<Statement> {
        let names = rows
            .first()
            .map(|row| row.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>())
            .unwrap_or_default();
        let keys = if self.plan.table.eq_ignore_ascii_case("cache") {
            &["key"][..]
        } else {
            &names[..]
        };
        self.upsert_sql(rows, keys, &[])
    }

    pub fn upsert_sql(
        &self,
        rows: &[Values],
        unique_by: &[&str],
        update: &[&str],
    ) -> Result<Statement> {
        let table = self.insert_target()?;
        let names = batch_columns(rows)?;
        let keys = unique_by.iter().map(|k| ident(k)).collect::<Vec<_>>();
        let updates = update
            .iter()
            .map(|k| ident(k))
            .filter(|k| !keys.contains(k))
            .collect::<Vec<_>>();
        if keys.is_empty() || keys.iter().chain(&updates).any(|key| !names.contains(key)) {
            return Err(Error::Invalid(
                "MERGE requires a key and columns present in the batch".into(),
            ));
        }
        let mut c = Compiler::new(self.db.as_ref());
        let data = c.batch(rows, true);
        let source = ident("laravel_source");
        let target = ident("laravel_target");
        let on = keys
            .iter()
            .map(|key| format!("{source}.{key} = {target}.{key}"))
            .collect::<Vec<_>>()
            .join(" and ");
        let mut sql = format!("merge into {table} {target} using ({data}) {source} on ({on}) ");
        if !updates.is_empty() {
            let sets = updates
                .iter()
                .map(|key| format!("{key} = {source}.{key}"))
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!("when matched then update set {sets} "));
        }
        let values = names
            .iter()
            .map(|name| format!("{source}.{name}"))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(
            "when not matched then insert ({}) values ({values})",
            names.join(", ")
        ));
        Ok(c.finish(sql))
    }

    pub fn update_sql(&self, row: &Values) -> Result<Statement> {
        self.adjust_sql(&[], row, false)
    }

    pub fn increment_each_sql(&self, amounts: &[(&str, i64)], extra: &Values) -> Result<Statement> {
        self.adjust_sql(amounts, extra, false)
    }

    pub fn decrement_each_sql(&self, amounts: &[(&str, i64)], extra: &Values) -> Result<Statement> {
        self.adjust_sql(amounts, extra, true)
    }

    fn adjust_sql(
        &self,
        amounts: &[(&str, i64)],
        row: &Values,
        subtract: bool,
    ) -> Result<Statement> {
        self.plan.ensure_writable()?;
        if row.is_empty() && amounts.is_empty() {
            return Err(Error::Invalid("empty update".into()));
        }
        let mut c = Compiler::new(self.db.as_ref());
        let mut sets = Vec::new();
        let names = columns(row)?;
        let mut seen: BTreeSet<_> = names.iter().cloned().collect();
        for &(key, amount) in amounts {
            let key = target(key);
            let name = ident(key);
            if key.is_empty() || key.contains("->") || !seen.insert(name.clone()) {
                return Err(Error::Invalid(
                    "invalid or duplicate increment column".into(),
                ));
            }
            let sign = if subtract { "-" } else { "+" };
            sets.push(format!("{name} = {name} {sign} {}", c.bind(&amount.into())));
        }
        for ((key, value), name) in row.iter().zip(names) {
            let key = target(key);
            if key.contains("->") {
                if c.config.server_version < Version::V19c {
                    return Err(Error::Unsupported(
                        "JSON path updates require Oracle 19c or newer.",
                    ));
                }
                let (field, path) = c.field_path(key, false)?;
                let (bind, format) = match value {
                    Value::Bool(v) => (c.bind(&Value::Text(v.to_string())), " FORMAT JSON"),
                    Value::Null => (c.bind(&Value::Text("null".into())), " FORMAT JSON"),
                    Value::Integer(i) => (c.bind(&Value::Text(i.to_string())), " FORMAT JSON"),
                    Value::Float(f) if f.is_finite() => {
                        (c.bind(&Value::Text(f.to_string())), " FORMAT JSON")
                    }
                    Value::Float(_) => {
                        return Err(Error::Invalid("expected a finite JSON number".into()));
                    }
                    Value::Json(_) => (c.bind(value), " FORMAT JSON"),
                    _ => (c.bind(value), ""),
                };
                sets.push(format!(
                    "{field} = json_transform({field}, SET {path} = {bind}{format})"
                ));
            } else {
                sets.push(format!("{name} = {}", c.bind(value)));
            }
        }
        self.finish_update(c, sets.join(", "))
    }

    pub fn increment_sql(&self, column: &str, amount: i64) -> Result<Statement> {
        self.increment_each_sql(&[(column, amount)], &vec![])
    }

    /// MERGE by ROWID so join predicates and source-column expressions have the same scope.
    pub fn update_from_sql(&self, values: &[(&str, Assignment)]) -> Result<Statement> {
        self.plan.ensure_writable()?;
        if values.is_empty() {
            return Err(Error::Invalid("empty update".into()));
        }
        let mut c = Compiler::new(self.db.as_ref());
        let table = c.config.aliased_table(&self.plan.table)?;
        let reference = ident(&format!(
            "{}{}",
            c.config.prefix,
            self.plan.target_reference()
        ));
        let mut seen = BTreeSet::new();
        let mut sets = Vec::new();
        let mut fields = vec![format!("{reference}.rowid as laravel_rowid")];
        for (index, (key, value)) in values.iter().enumerate() {
            let key = target(key);
            let name = ident(key);
            if key.is_empty() || key.contains("->") || !seen.insert(name.clone()) {
                return Err(Error::Invalid("invalid or duplicate update column".into()));
            }
            let expr = match value {
                Assignment::Column(column) => c.column(&column.0)?,
                Assignment::Value(value) => c.bind(value),
            };
            if self.plan.joined() {
                fields.push(format!("{expr} as laravel_value_{index}"));
                sets.push(format!("{name} = laravel_source.laravel_value_{index}"));
            } else {
                sets.push(format!("{name} = {expr}"));
            }
        }
        let sets = sets.join(", ");
        if !self.plan.joined() {
            return self.finish_update(c, sets);
        }
        if self.plan.limited() {
            return Err(Error::Invalid("cannot limit a joined MERGE".into()));
        }
        let source = c.select_projected(&self.plan, Some(&fields.join(", ")))?;
        Ok(c.finish(format!("merge into {table} using ({source}) laravel_source on (laravel_source.laravel_rowid = {reference}.rowid) when matched then update set {sets}")))
    }

    fn write_conditions(&self, c: &mut Compiler<'_>) -> Result<String> {
        if self.plan.joined() || self.plan.limited() {
            let mut sub = self.plan.clone();
            // An outer view interprets ROWID as its own pseudocolumn unless we alias it.
            sub.columns = vec![format!("{}.rowid as laravel_rowid", sub.target_reference())];
            sub.json_columns.clear();
            Ok(format!(" where rowid in ({})", c.select(&sub)?))
        } else {
            c.conditions(&self.plan.filters, "where")
        }
    }
    fn finish_update(&self, mut c: Compiler<'_>, sets: String) -> Result<Statement> {
        let table = c.config.aliased_table(&self.plan.table)?;
        let conditions = self.write_conditions(&mut c)?;
        Ok(c.finish(format!("update {table} set {sets}{conditions}")))
    }

    pub fn delete_sql(&self) -> Result<Statement> {
        self.plan.ensure_writable()?;
        let mut c = Compiler::new(self.db.as_ref());
        let table = c.config.aliased_table(&self.plan.table)?;
        let conditions = self.write_conditions(&mut c)?;
        Ok(c.finish(format!("delete from {table}{conditions}")))
    }

    pub fn truncate_sql(&self, cascade: bool) -> Result<Statement> {
        let suffix = if cascade && self.db.as_ref().server_version >= Version::V12c {
            " cascade"
        } else {
            ""
        };
        Ok(Statement {
            sql: format!("truncate table {}{suffix}", self.insert_target()?),
            bindings: vec![],
        })
    }
}

impl Compiler<'_> {
    fn batch(&mut self, rows: &[Values], aliases: bool) -> String {
        // Even NULL binds have a type. Align the UNION ALL expressions with the
        // non-null values in their column or Oracle raises ORA-01790.
        #[derive(Clone, Copy)]
        enum Kind {
            Number,
            Clob,
            Blob,
        }
        let kinds = (0..rows[0].len())
            .map(|i| {
                rows.iter().find_map(|row| match &row[i].1 {
                    Value::Integer(_) | Value::Float(_) | Value::Bool(_) => Some(Kind::Number),
                    Value::Bytes(_) => Some(Kind::Blob),
                    #[cfg(feature = "oci")]
                    Value::Blob(_) => Some(Kind::Blob),
                    Value::Clob(_) => Some(Kind::Clob),
                    Value::Text(s) | Value::Json(s) if s.len() >= CLOB_THRESHOLD => {
                        Some(Kind::Clob)
                    }
                    _ => None,
                })
            })
            .collect::<Vec<_>>();
        rows.iter()
            .map(|row| {
                let params = row
                    .iter()
                    .zip(&kinds)
                    .map(|((name, v), kind)| {
                        let bind = self.bind(v);
                        let placeholder = match (kind, v) {
                            (Some(Kind::Number), Value::Null) => format!("cast({bind} as number)"),
                            (Some(Kind::Blob), Value::Null) => format!("to_blob(hextoraw({bind}))"),
                            (Some(Kind::Clob), Value::Null) => format!("to_clob({bind})"),
                            (Some(Kind::Clob), Value::Text(s) | Value::Json(s))
                                if s.len() < CLOB_THRESHOLD =>
                            {
                                format!("to_clob({bind})")
                            }
                            _ => bind,
                        };
                        if aliases {
                            format!("{placeholder} as {}", ident(name))
                        } else {
                            placeholder
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("select {params} from dual")
            })
            .collect::<Vec<_>>()
            .join(" union all ")
    }
}
