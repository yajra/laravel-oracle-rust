//! Copy values on the OCI worker so no row or LOB locator outlives its session.
use super::{DatabaseError, Result, map_error};
use crate::{db::Value, numeric::Decimal};
use jiff::{
    Timestamp,
    civil::{Date, DateTime, Time},
    tz::Offset,
};
use oracle::sql_type::{Blob, Clob, Nclob, OracleType, Timestamp as NativeTime};
use std::{fmt, io::Read, sync::Arc};
use uuid::Uuid;

pub(crate) struct OracleRow {
    columns: Arc<[String]>,
    values: Vec<Value<'static>>,
}

impl fmt::Debug for OracleRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OracleRow")
            .field("columns", &self.columns)
            .finish_non_exhaustive()
    }
}

fn lob(mut reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn text(reader: impl Read) -> Result<String> {
    String::from_utf8(lob(reader)?).map_err(decode_error)
}

fn decode_error(error: impl fmt::Display) -> DatabaseError {
    DatabaseError::Protocol(format!("could not decode Oracle column: {error}"))
}

fn datetime(time: NativeTime) -> Result<DateTime> {
    let dt = DateTime::new(
        time.year() as i16,
        time.month() as i8,
        time.day() as i8,
        time.hour() as i8,
        time.minute() as i8,
        time.second() as i8,
        time.nanosecond() as i32,
    )
    .map_err(decode_error)?;
    let zone = Offset::from_seconds(time.tz_offset()).map_err(decode_error)?;
    Ok(Offset::UTC.to_datetime(zone.to_timestamp(dt).map_err(decode_error)?))
}

fn read(row: &oracle::Row, i: usize, kind: &OracleType) -> Result<Value<'static>> {
    Ok(match kind {
        OracleType::CLOB => Value::Text(
            row.get::<_, Option<Clob>>(i)
                .map_err(map_error)?
                .map(text)
                .transpose()?
                .map(Into::into),
        ),
        OracleType::NCLOB => Value::Text(
            row.get::<_, Option<Nclob>>(i)
                .map_err(map_error)?
                .map(text)
                .transpose()?
                .map(Into::into),
        ),
        OracleType::BLOB => Value::Binary(
            row.get::<_, Option<Blob>>(i)
                .map_err(map_error)?
                .map(lob)
                .transpose()?
                .map(Into::into),
        ),
        OracleType::Raw(_) | OracleType::LongRaw => Value::Binary(
            row.get::<_, Option<Vec<u8>>>(i)
                .map_err(map_error)?
                .map(Into::into),
        ),
        OracleType::Date
        | OracleType::Timestamp(_)
        | OracleType::TimestampTZ(_)
        | OracleType::TimestampLTZ(_) => Value::DateTime(
            row.get::<_, Option<NativeTime>>(i)
                .map_err(map_error)?
                .map(datetime)
                .transpose()?,
        ),
        OracleType::Number(_, _) | OracleType::Float(_) => {
            let number = row.get::<_, Option<String>>(i).map_err(map_error)?;
            Value::Decimal(
                number
                    .map(|s| s.parse::<Decimal>().map(std::borrow::Cow::Owned))
                    .transpose()
                    .map_err(decode_error)?,
            )
        }
        OracleType::BinaryDouble | OracleType::BinaryFloat => {
            Value::Double(row.get(i).map_err(map_error)?)
        }
        OracleType::Boolean => Value::Boolean(row.get(i).map_err(map_error)?),
        _ => Value::Text(
            row.get::<_, Option<String>>(i)
                .map_err(map_error)?
                .map(Into::into),
        ),
    })
}

impl OracleRow {
    pub(super) fn read(row: oracle::Row, columns: &Arc<[String]>) -> Result<Self> {
        let values = row
            .column_info()
            .iter()
            .enumerate()
            .map(|(i, info)| read(&row, i, info.oracle_type()))
            .collect::<Result<_>>()?;
        Ok(Self {
            columns: Arc::clone(columns),
            values,
        })
    }

    pub(super) fn id(value: i64) -> Self {
        Self {
            columns: Arc::from(["id".to_owned()]),
            values: vec![Value::BigInteger(Some(value))],
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.values.len()
    }

    pub(crate) fn column_names(&self) -> Vec<&str> {
        self.columns.iter().map(String::as_str).collect()
    }

    pub(crate) fn column_index(&self, name: &str) -> Result<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
            .ok_or_else(|| DatabaseError::ColumnNotFound(name.to_owned()))
    }

    pub(crate) fn check_position(&self, index: usize) -> Result<usize> {
        if index < self.len() {
            Ok(index)
        } else {
            Err(DatabaseError::ColumnNotFound(index.to_string()))
        }
    }

    pub(crate) fn is_null(&self, i: usize) -> Result<bool> {
        Ok(self.values[self.check_position(i)?].is_null())
    }

    pub(crate) fn value(&self, i: usize) -> crate::Result<Value<'static>> {
        Ok(self.values[self.check_position(i)?].clone())
    }

    pub(crate) fn decode_string(&self, i: usize) -> crate::Result<String> {
        match &self.values[i] {
            Value::Text(Some(s)) => Ok(s.to_string()),
            Value::Decimal(Some(n)) => Ok(n.to_string()),
            Value::BigInteger(Some(n)) => Ok(n.to_string()),
            Value::Double(Some(n)) => Ok(n.to_string()),
            Value::Boolean(Some(b)) => Ok(b.to_string()),
            _ => Err(crate::error::fail("expected Oracle text or a number")),
        }
    }

    pub(crate) fn decode_bytes(&self, i: usize) -> crate::Result<Vec<u8>> {
        match &self.values[i] {
            Value::Binary(Some(bytes)) => Ok(bytes.to_vec()),
            _ => Err(crate::error::fail("expected an Oracle BLOB or RAW column")),
        }
    }

    pub(crate) fn decode_bool(&self, i: usize) -> crate::Result<bool> {
        match &self.values[i] {
            Value::Boolean(Some(b)) => Ok(*b),
            _ => match self.decode_i64(i)? {
                0 => Ok(false),
                1 => Ok(true),
                _ => Err(crate::error::fail("expected Oracle boolean 0 or 1")),
            },
        }
    }

    pub(crate) fn decode_i64(&self, i: usize) -> crate::Result<i64> {
        let n = self.decode_decimal(i)?;
        if n.is_integer()
            && let Some(v) = n.to_i64()
        {
            return Ok(v);
        }
        Err(crate::error::fail(
            "expected a whole Oracle NUMBER that fits in an i64",
        ))
    }

    pub(crate) fn decode_u64(&self, i: usize) -> crate::Result<u64> {
        Ok(self.decode_string(i)?.parse()?)
    }

    pub(crate) fn decode_f32(&self, i: usize) -> crate::Result<f32> {
        Ok(self.decode_string(i)?.parse()?)
    }

    pub(crate) fn decode_f64(&self, i: usize) -> crate::Result<f64> {
        Ok(self.decode_string(i)?.parse()?)
    }

    pub(crate) fn decode_decimal(&self, i: usize) -> crate::Result<Decimal> {
        match &self.values[i] {
            Value::Decimal(Some(n)) => Ok(n.as_ref().clone()),
            _ => Ok(self.decode_string(i)?.parse()?),
        }
    }

    pub(crate) fn decode_uuid(&self, i: usize) -> crate::Result<Uuid> {
        Ok(self.decode_string(i)?.parse()?)
    }

    pub(crate) fn decode_json<T: serde::de::DeserializeOwned>(&self, i: usize) -> crate::Result<T> {
        Ok(serde_json::from_str(&self.decode_string(i)?)?)
    }

    pub(crate) fn decode_datetime(&self, i: usize) -> crate::Result<DateTime> {
        match self.values[i] {
            Value::DateTime(Some(dt)) => Ok(dt),
            _ => Ok(self.decode_string(i)?.parse()?),
        }
    }

    pub(crate) fn decode_date(&self, i: usize) -> crate::Result<Date> {
        Ok(self.decode_datetime(i)?.date())
    }

    pub(crate) fn decode_time(&self, i: usize) -> crate::Result<Time> {
        Ok(self.decode_datetime(i)?.time())
    }

    pub(crate) fn decode_timestamp(&self, i: usize) -> crate::Result<Timestamp> {
        Ok(Offset::UTC.to_timestamp(self.decode_datetime(i)?)?)
    }
}
