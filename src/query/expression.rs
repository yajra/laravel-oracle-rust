use super::{Compiler, Query, Select};
use crate::{Error, Result, Value, Version, config::literal};
use std::ops::{BitAnd, BitOr, Not};

/// An identifier (including qualified names, aliases and JSON paths).
#[derive(Clone, Debug)]
pub struct Column(pub(super) String);

pub fn col(name: impl Into<String>) -> Column {
    Column(name.into())
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
impl Op {
    pub(super) fn sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "<>",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DatePart {
    Date,
    Time,
    Year,
    Month,
    Day,
}

#[derive(Clone, Copy, Debug)]
pub enum RegexMode {
    Default,
    Sensitive,
    Insensitive,
}

#[derive(Clone, Debug)]
enum Condition {
    Compare(Op, Value),
    CompareColumn(Op, Column),
    CaseInsensitive(Value),
    Null(bool),
    NullSafe(Value),
    Between(Value, Value),
    In(Vec<Value>, bool),
    Like(String, bool, bool),
    Regex(String, RegexMode, bool),
    Date(DatePart, Op, Value),
    Text(String),
    VectorDistance(Vec<f64>, f64),
    JsonKey,
    JsonLength(Op, Value),
    JsonContains(Vec<Value>),
    InQuery(Box<Select>),
    BetweenQuery(Box<Select>, Value, Value),
    Exists(Box<Select>),
    Group(Box<Predicate>, bool, Box<Predicate>),
    Not(Box<Predicate>),
}

/// Combine predicates with `&`, `|`, and `!`. Each compound predicate is grouped.
#[derive(Clone, Debug)]
pub struct Predicate {
    name: String,
    condition: Condition,
}

impl Predicate {
    /// Only identifiers can introduce dependencies. Bound values may also contain dots.
    pub(super) fn visit_columns(&self, visit: &mut dyn FnMut(&str)) {
        match &self.condition {
            Condition::Group(left, _, right) => {
                left.visit_columns(visit);
                right.visit_columns(visit);
            }
            Condition::Not(inner) => inner.visit_columns(visit),
            Condition::CompareColumn(_, other) => {
                visit(&self.name);
                visit(&other.0);
            }
            Condition::Exists(q) | Condition::BetweenQuery(q, ..) => q.visit_outer_columns(visit),
            Condition::InQuery(q) => {
                visit(&self.name);
                q.visit_outer_columns(visit);
            }
            Condition::In(values, _) if values.is_empty() => {}
            _ => visit(&self.name),
        }
    }
}

impl BitAnd for Predicate {
    type Output = Self;
    fn bitand(self, other: Self) -> Self {
        col("").predicate(Condition::Group(Box::new(self), false, Box::new(other)))
    }
}
impl BitOr for Predicate {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        col("").predicate(Condition::Group(Box::new(self), true, Box::new(other)))
    }
}
impl Not for Predicate {
    type Output = Self;
    fn not(self) -> Self {
        col("").predicate(Condition::Not(Box::new(self)))
    }
}

pub fn exists<D>(query: Query<'_, D>) -> Predicate {
    col("").predicate(Condition::Exists(Box::new(query.plan)))
}

/// Compare a scalar subquery to inclusive bounds, keeping its bindings first.
pub fn between_query<D>(
    query: Query<'_, D>,
    low: impl Into<Value>,
    high: impl Into<Value>,
) -> Predicate {
    col("").predicate(Condition::BetweenQuery(
        Box::new(query.plan),
        low.into(),
        high.into(),
    ))
}

impl Column {
    fn predicate(self, condition: Condition) -> Predicate {
        Predicate {
            name: self.0,
            condition,
        }
    }
    pub fn compare(self, op: Op, value: impl Into<Value>) -> Predicate {
        match (op, value.into()) {
            (Op::Eq, Value::Null) => self.is_null(),
            (Op::Ne, Value::Null) => self.is_not_null(),
            (op, val) => self.predicate(Condition::Compare(op, val)),
        }
    }
    pub fn eq(self, value: impl Into<Value>) -> Predicate {
        self.compare(Op::Eq, value)
    }
    pub fn ne(self, value: impl Into<Value>) -> Predicate {
        self.compare(Op::Ne, value)
    }
    pub fn gt(self, value: impl Into<Value>) -> Predicate {
        self.compare(Op::Gt, value)
    }
    pub fn ge(self, value: impl Into<Value>) -> Predicate {
        self.compare(Op::Ge, value)
    }
    pub fn lt(self, value: impl Into<Value>) -> Predicate {
        self.compare(Op::Lt, value)
    }
    pub fn le(self, value: impl Into<Value>) -> Predicate {
        self.compare(Op::Le, value)
    }
    pub fn compare_column(self, op: Op, other: Column) -> Predicate {
        self.predicate(Condition::CompareColumn(op, other))
    }
    /// Case-insensitive equality, without LIKE wildcards.
    pub fn eq_ignore_case(self, value: impl Into<Value>) -> Predicate {
        self.predicate(Condition::CaseInsensitive(value.into()))
    }
    pub fn eq_column(self, other: Column) -> Predicate {
        self.compare_column(Op::Eq, other)
    }
    pub fn null_safe_eq(self, value: impl Into<Value>) -> Predicate {
        self.predicate(Condition::NullSafe(value.into()))
    }
    pub fn is_null(self) -> Predicate {
        self.predicate(Condition::Null(false))
    }
    pub fn is_not_null(self) -> Predicate {
        self.predicate(Condition::Null(true))
    }
    pub fn between(self, low: impl Into<Value>, high: impl Into<Value>) -> Predicate {
        self.predicate(Condition::Between(low.into(), high.into()))
    }
    pub fn in_list<T: Into<Value>>(self, values: impl IntoIterator<Item = T>) -> Predicate {
        self.predicate(Condition::In(
            values.into_iter().map(Into::into).collect(),
            false,
        ))
    }
    pub fn not_in_list<T: Into<Value>>(self, values: impl IntoIterator<Item = T>) -> Predicate {
        self.predicate(Condition::In(
            values.into_iter().map(Into::into).collect(),
            true,
        ))
    }
    pub fn in_query<D>(self, query: Query<'_, D>) -> Predicate {
        self.predicate(Condition::InQuery(Box::new(query.plan)))
    }
    pub fn like(self, pattern: impl Into<String>) -> Predicate {
        self.predicate(Condition::Like(pattern.into(), false, false))
    }
    pub fn not_like(self, pattern: impl Into<String>) -> Predicate {
        self.predicate(Condition::Like(pattern.into(), false, true))
    }
    pub fn like_sensitive(self, pattern: impl Into<String>) -> Predicate {
        self.predicate(Condition::Like(pattern.into(), true, false))
    }
    pub fn regex(self, pattern: impl Into<String>, mode: RegexMode) -> Predicate {
        self.predicate(Condition::Regex(pattern.into(), mode, false))
    }
    pub fn not_regex(self, pattern: impl Into<String>, mode: RegexMode) -> Predicate {
        self.predicate(Condition::Regex(pattern.into(), mode, true))
    }
    pub fn date_part(self, part: DatePart, op: Op, value: impl Into<Value>) -> Predicate {
        self.predicate(Condition::Date(part, op, value.into()))
    }
    pub fn full_text(self, search: impl Into<String>) -> Predicate {
        self.predicate(Condition::Text(search.into()))
    }
    /// Compare cosine distance with an inclusive upper bound.
    pub fn vector_distance_less_than(self, vector: &[f64], distance: f64) -> Predicate {
        self.predicate(Condition::VectorDistance(vector.to_vec(), distance))
    }
    pub fn json_contains_key(self) -> Predicate {
        self.predicate(Condition::JsonKey)
    }
    pub fn json_length(self, op: Op, length: u32) -> Predicate {
        self.predicate(Condition::JsonLength(op, length.into()))
    }
    pub fn json_contains<T: Into<Value>>(self, values: impl IntoIterator<Item = T>) -> Predicate {
        self.predicate(Condition::JsonContains(
            values.into_iter().map(Into::into).collect(),
        ))
    }
    pub fn asc(self) -> Order {
        Order::By(self, false)
    }
    pub fn desc(self) -> Order {
        Order::By(self, true)
    }
}

#[derive(Clone, Debug)]
pub enum Order {
    By(Column, bool),
    VectorDistance(Column, Vec<f64>),
    Random,
}
impl From<&str> for Order {
    fn from(value: &str) -> Self {
        col(value).asc()
    }
}
impl From<Column> for Order {
    fn from(value: Column) -> Self {
        value.asc()
    }
}

pub(crate) fn ident(name: &str) -> String {
    format!("\"{}\"", name.to_uppercase().replace('"', "\"\""))
}

pub(super) fn alias(name: &str) -> (&str, Option<&str>) {
    if let Some(i) = name.to_ascii_lowercase().rfind(" as ") {
        (&name[..i], Some(name[i + 4..].trim()))
    } else {
        (name, None)
    }
}

/// A table accepts either "table alias" or "table AS alias".
pub(super) fn table_alias(name: &str) -> (&str, Option<&str>) {
    let name = name.trim_start();
    if let (table, Some(label)) = alias(name) {
        return (table.trim_end(), Some(label));
    }
    let Some((table, rest)) = name.split_once(char::is_whitespace) else {
        return (name, None);
    };
    let rest = rest.trim_start();
    let alias = match rest.split_once(char::is_whitespace) {
        Some((keyword, alias)) if keyword.eq_ignore_ascii_case("as") => alias,
        _ => rest,
    };
    (table, Some(alias.trim()))
}

/// Escape JSON field names as path strings, then quote the entire path as an SQL literal.
fn path(parts: &[&str], array: bool) -> Result<String> {
    let mut path = String::from("$");
    for part in parts {
        let (key, mut rest) = part.split_at(part.find('[').unwrap_or(part.len()));
        if part.is_empty() || part.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid JSON path".into()));
        }
        if !key.is_empty() {
            path.push_str(".\"");
            path.push_str(&key.replace('\\', "\\\\").replace('"', "\\\""));
            path.push('"');
        }
        while !rest.is_empty() {
            let Some((index, next)) = rest.strip_prefix('[').and_then(|v| v.split_once(']')) else {
                return Err(Error::Invalid("invalid JSON array index".into()));
            };
            if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Invalid("invalid JSON array index".into()));
            }
            path.push_str(&format!("[{index}]"));
            rest = next;
        }
    }
    if array {
        path.push_str("[*]");
    }
    Ok(literal(&path))
}

impl Compiler<'_> {
    // JSON_VALUE and our JSON_TABLE projection return booleans as VARCHAR2 text.
    // OCI normally binds a Rust bool as NUMBER, which would force ORA-01722.
    fn bind_scalar(&mut self, value: &Value, json: bool) -> String {
        if json && let Value::Bool(b) = value {
            return self.bind(&Value::Text(b.to_string()));
        }
        self.bind(value)
    }

    fn bind_list(&mut self, values: &[Value], json: bool) -> String {
        values
            .iter()
            .map(|v| self.bind_scalar(v, json))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(super) fn field_path(&self, name: &str, array: bool) -> Result<(String, String)> {
        if self.config.server_version < Version::V12c {
            return Err(Error::Unsupported(
                "JSON query operations require Oracle 12c or newer.",
            ));
        }
        let mut split = name.split("->");
        let field = self.column(split.next().unwrap_or_default())?;
        Ok((field, path(&split.collect::<Vec<_>>(), array)?))
    }

    pub(super) fn column(&self, name: &str) -> Result<String> {
        if name.contains("->") {
            let (field, path) = self.field_path(name, false)?;
            return Ok(format!("json_value({field}, {path})"));
        }
        let mut parts = name.split('.').collect::<Vec<_>>();
        if parts.iter().any(|s| s.is_empty() || s.contains('\0')) {
            return Err(Error::Invalid("expected a column name".into()));
        }
        let last = parts.pop().unwrap();
        let mut sql = String::new();
        if !parts.is_empty() {
            sql = self.config.table_name(&parts.join("."))?;
            sql.push('.');
        }
        if last == "*" {
            sql.push('*');
        } else {
            sql.push_str(&ident(last));
        }
        Ok(sql)
    }

    pub(super) fn vector_distance(&mut self, field: &str, vector: &[f64]) -> Result<String> {
        if self.config.server_version < Version::V23ai {
            return Err(Error::Unsupported(
                "Vector distance requires Oracle 23ai or newer.",
            ));
        }
        if vector.is_empty() || vector.iter().any(|n| !n.is_finite()) {
            return Err(Error::Invalid(
                "expected a nonempty vector of finite numbers".into(),
            ));
        }
        // Finite Rust decimal numbers form a JSON array. Bind the entire vector once.
        let numbers = vector
            .iter()
            .map(f64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let bind = self.bind(&Value::Text(format!("[{numbers}]")));
        Ok(format!(
            "vector_distance({field}, to_vector({bind}), cosine)"
        ))
    }

    pub(super) fn predicate(&mut self, p: &Predicate) -> Result<String> {
        use Condition::*;
        match &p.condition {
            Group(a, or, b) => {
                let op = if *or { "or" } else { "and" };
                return Ok(format!(
                    "({} {op} {})",
                    self.predicate(a)?,
                    self.predicate(b)?
                ));
            }
            Not(a) => return Ok(format!("not ({})", self.predicate(a)?)),
            Exists(q) => return Ok(format!("exists ({})", self.select(q)?)),
            BetweenQuery(q, a, b) => {
                return Ok(format!(
                    "({}) between {} and {}",
                    self.select(q)?,
                    self.bind(a),
                    self.bind(b)
                ));
            }
            JsonKey => {
                let (field, path) = self.field_path(&p.name, false)?;
                return Ok(format!("json_exists({field}, {path})"));
            }
            JsonLength(op, v) => {
                let (field, path) = self.field_path(&p.name, true)?;
                return Ok(format!(
                    "(SELECT COUNT(*) FROM JSON_TABLE({field}, {path} COLUMNS (val PATH '$')) ) {} {}",
                    op.sql(),
                    self.bind(v)
                ));
            }
            JsonContains(values) => {
                let (field, path) = self.field_path(&p.name, true)?;
                if values.is_empty() {
                    return Err(Error::Invalid(
                        "expected at least one JSON search value".into(),
                    ));
                }
                let sql = format!(
                    "EXISTS (SELECT 1 FROM JSON_TABLE({field}, {path} COLUMNS (value VARCHAR2(4000) PATH '$')) jt WHERE jt.value"
                );
                let binds = self.bind_list(values, true);
                return Ok(if values.len() == 1 {
                    format!("{sql}={binds})")
                } else {
                    format!(
                        "{sql} IN ({binds}) HAVING COUNT(DISTINCT jt.value) = {})",
                        values.len()
                    )
                });
            }
            _ => {}
        }
        let c = self.column(&p.name)?;
        let json = p.name.contains("->");
        Ok(match &p.condition {
            Compare(op, v) => format!("{c} {} {}", op.sql(), self.bind_scalar(v, json)),
            CaseInsensitive(value) => {
                format!("upper({c}) = upper({})", self.bind_scalar(value, json))
            }
            CompareColumn(op, other) => format!("{c} {} {}", op.sql(), self.column(&other.0)?),
            Null(neg) => format!("{c} is {}null", not(*neg)),
            NullSafe(v) => format!("DECODE({c}, {}, 1, 0) = 1", self.bind_scalar(v, json)),
            Between(a, b) => format!(
                "{c} between {} and {}",
                self.bind_scalar(a, json),
                self.bind_scalar(b, json)
            ),
            In(vs, neg) => {
                if vs.is_empty() {
                    return Ok(if *neg { "1 = 1" } else { "0 = 1" }.into());
                }
                let mut chunks = vs
                    .chunks(1000)
                    .map(|chunk| format!("{c} {}in ({})", not(*neg), self.bind_list(chunk, json)))
                    .collect::<Vec<_>>();
                if chunks.len() == 1 {
                    chunks.pop().unwrap()
                } else {
                    format!("({})", chunks.join(if *neg { " and " } else { " or " }))
                }
            }
            InQuery(q) => format!("{c} in ({})", self.select(q)?),
            Like(pattern, sensitive, neg) => {
                let b = self.bind(&Value::from(pattern));
                let op = not(*neg);
                if *sensitive {
                    format!("{c} {op}like {b}")
                } else if self.config.server_version >= Version::V12cR2 {
                    format!("{c} {op}like {b} COLLATE BINARY_CI")
                } else {
                    format!("upper({c}) {op}like upper({b})")
                }
            }
            Regex(pattern, mode, neg) => {
                let flag = match mode {
                    RegexMode::Default => "",
                    RegexMode::Sensitive => ", 'c'",
                    RegexMode::Insensitive => ", 'i'",
                };
                format!(
                    "{}REGEXP_LIKE({c}, {}{flag})",
                    not(*neg),
                    self.bind(&Value::from(pattern))
                )
            }
            Date(part, op, v) => {
                let bind = self.bind(v);
                let op = op.sql();
                match part {
                    DatePart::Date => format!("trunc({c}) {op} to_date({bind}, 'YYYY-MM-DD')"),
                    DatePart::Time => {
                        let seconds = matches!(v, Value::Text(t) if t.len()>=8 && t.as_bytes()[..8].iter().enumerate().all(|(i,b)| if i==2 || i==5 {*b==b':'} else {b.is_ascii_digit()}));
                        let format = if seconds { "HH24:MI:SS" } else { "HH24:MI" };
                        format!("TO_CHAR({c}, '{format}') {op} {bind}")
                    }
                    _ => format!(
                        "extract ({} from {c}) {op} {bind}",
                        format!("{part:?}").to_ascii_lowercase()
                    ),
                }
            }
            VectorDistance(vector, distance) => {
                if !distance.is_finite() {
                    return Err(Error::Invalid("expected a finite distance".into()));
                }
                format!(
                    "{} <= {}",
                    self.vector_distance(&c, vector)?,
                    self.bind(&Value::Float(*distance))
                )
            }
            Text(term) => {
                self.label += 1;
                format!(
                    "CONTAINS({c}, {}, {}) > 0",
                    self.bind(&Value::from(term)),
                    self.label
                )
            }
            _ => unreachable!("composite predicates handled above"),
        })
    }

    pub(super) fn conditions(&mut self, list: &[Predicate], keyword: &str) -> Result<String> {
        if list.is_empty() {
            return Ok(String::new());
        }
        let clauses = list
            .iter()
            .map(|p| self.predicate(p))
            .collect::<Result<Vec<_>>>()?;
        Ok(format!(" {keyword} {}", clauses.join(" and ")))
    }
}

fn not(negated: bool) -> &'static str {
    if negated { "not " } else { "" }
}
