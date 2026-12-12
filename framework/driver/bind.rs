//! Convert Laravel's typed bindings before handing a statement to OCI.
use super::{DatabaseError, Result, map_error};
use crate::db::{Value, temporal};
use jiff::{civil::DateTime, tz::Offset};
use oracle::{
    SqlValue,
    sql_type::{OracleType, Timestamp, ToSql},
};

pub(super) enum Bind {
    Null(OracleType),
    Integer(i64),
    Unsigned(u64),
    Float(f64),
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    DateTime(Timestamp),
}

impl ToSql for Bind {
    fn oratype(&self, _: &oracle::Connection) -> oracle::Result<OracleType> {
        Ok(match self {
            Self::Null(kind) => kind.clone(),
            Self::Integer(_) | Self::Unsigned(_) | Self::Decimal(_) => OracleType::Number(0, 0),
            Self::Float(_) => OracleType::BinaryDouble,
            Self::Bytes(_) => OracleType::BLOB,
            Self::Text(s) if s.len() > 4000 => OracleType::CLOB,
            Self::Text(s) => OracleType::Varchar2(s.len().max(1) as u32),
            Self::DateTime(_) => OracleType::Timestamp(9),
        })
    }

    fn to_sql(&self, value: &mut SqlValue<'_>) -> oracle::Result<()> {
        match self {
            Self::Null(_) => value.set_null(),
            Self::Integer(n) => n.to_sql(value),
            Self::Unsigned(n) => n.to_sql(value),
            Self::Float(n) => n.to_sql(value),
            Self::Decimal(s) | Self::Text(s) => s.to_sql(value),
            Self::Bytes(bytes) => bytes.to_sql(value),
            Self::DateTime(dt) => dt.to_sql(value),
        }
    }
}

fn datetime(dt: DateTime, precision: u8) -> Result<Bind> {
    Timestamp::new(
        i32::from(dt.year()),
        dt.month() as u32,
        dt.day() as u32,
        dt.hour() as u32,
        dt.minute() as u32,
        dt.second() as u32,
        temporal::truncated(dt.subsec_nanosecond() as u32, precision),
    )
    .map(Bind::DateTime)
    .map_err(map_error)
}

fn encode(value: &Value<'_>, precision: u8) -> Result<Bind> {
    use Bind::*;
    Ok(match value {
        Value::Boolean(Some(n)) => Integer(i64::from(*n)),
        Value::SmallInteger(Some(n)) => Integer(i64::from(*n)),
        Value::Integer(Some(n)) => Integer(i64::from(*n)),
        Value::BigInteger(Some(n)) => Integer(*n),
        Value::UnsignedInteger(Some(n)) => Unsigned(*n),
        Value::Real(Some(n)) => Float(f64::from(*n)),
        Value::Double(Some(n)) => Float(*n),
        Value::Decimal(Some(n)) => Decimal(n.to_string()),
        Value::Text(Some(text)) => Text(text.to_string()),
        Value::Binary(Some(bytes)) => Bytes(bytes.to_vec()),
        Value::Json(Some(json)) => Text(
            json.0
                .as_ref()
                .map_err(|e| DatabaseError::Encode(e.to_string()))?
                .to_json_string(),
        ),
        Value::Uuid(Some(id)) => Text(id.to_string()),
        Value::Ulid(Some(id)) => Text(id.to_string()),
        Value::Date(Some(d)) => datetime(d.at(0, 0, 0, 0), precision)?,
        Value::Time(Some(t)) => datetime(
            jiff::civil::Date::constant(1970, 1, 1).to_datetime(*t),
            precision,
        )?,
        Value::DateTime(Some(dt)) => datetime(*dt, precision)?,
        Value::Timestamp(Some(ts)) => datetime(Offset::UTC.to_datetime(*ts), precision)?,
        Value::Vector(_) => {
            return Err(DatabaseError::Encode(
                "Oracle vector binds are not supported".into(),
            ));
        }
        Value::Binary(None) => Null(OracleType::BLOB),
        Value::Date(None) | Value::Time(None) | Value::DateTime(None) | Value::Timestamp(None) => {
            Null(OracleType::Timestamp(9))
        }
        Value::Text(None) | Value::Json(None) | Value::Uuid(None) | Value::Ulid(None) => {
            Null(OracleType::Varchar2(1))
        }
        Value::Boolean(None)
        | Value::SmallInteger(None)
        | Value::Integer(None)
        | Value::BigInteger(None)
        | Value::UnsignedInteger(None)
        | Value::Real(None)
        | Value::Double(None)
        | Value::Decimal(None) => Null(OracleType::Number(0, 0)),
    })
}

pub(super) fn bindings(params: &[Value<'_>], precision: u8) -> Result<Vec<Bind>> {
    params
        .iter()
        .map(|value| encode(value, precision))
        .collect()
}

pub(super) fn refs(params: &[Bind]) -> Vec<&dyn ToSql> {
    params.iter().map(|v| v as &dyn ToSql).collect()
}
