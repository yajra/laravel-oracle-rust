use crate::{Error, Result};

/// Values sent to Oracle. Fetched NUMBERs use text to preserve their precision.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    #[cfg(feature = "oci")]
    Blob(crate::BlobStream),
    /// A serialized JSON value for JSON_TRANSFORM (FORMAT JSON).
    Json(String),
    /// Force CLOB binding even for short input.
    Clob(String),
}

// Promote strings before exceeding Oracle's standard VARCHAR2 SQL bind size.
pub(crate) const CLOB_THRESHOLD: usize = 4_000;

macro_rules! integer_values {
    ($($t:ty),*) => {$(
        impl From<$t> for Value {
            fn from(n: $t) -> Self { Self::Integer(i64::from(n)) }
        }
    )*}
}
integer_values!(i8, i16, i32, i64, u8, u16, u32);

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}
impl From<f64> for Value {
    fn from(n: f64) -> Self {
        Self::Float(n)
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}
impl From<&String> for Value {
    fn from(s: &String) -> Self {
        Self::Text(s.clone())
    }
}
impl From<Vec<u8>> for Value {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}
impl From<&[u8]> for Value {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec())
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

/// An ordered list of named values. Use the `values!` macro for heterogeneous rows.
pub type Values = Vec<(String, Value)>;

#[macro_export]
macro_rules! values {
    ($($name:expr => $value:expr),* $(,)?) => {
        vec![$(($name.to_string(), $crate::Value::from($value))),*]
    }
}

/// A row in select order. Column labels are lowercase, including Oracle's uppercase aliases.
#[derive(Debug, Clone, PartialEq)]
pub struct Row(Values);

impl Row {
    pub fn new(mut fields: Values) -> Self {
        for (name, _) in &mut fields {
            *name = name.to_lowercase();
        }
        Self(fields)
    }

    pub fn fields(&self) -> &[(String, Value)] {
        &self.0
    }

    pub fn get<T: Decode>(&self, name: &str) -> Result<T> {
        let name = name.to_lowercase();
        let (_, value) = self
            .0
            .iter()
            .rev()
            .find(|(key, _)| key == &name)
            .ok_or_else(|| Error::Decode(format!("missing column {name}")))?;
        T::decode(value)
    }

    pub fn at<T: Decode>(&self, index: usize) -> Result<T> {
        let (_, value) = self
            .0
            .get(index)
            .ok_or_else(|| Error::Decode(format!("missing column at index {index}")))?;
        T::decode(value)
    }

    #[cfg(feature = "oci")]
    pub(crate) fn strip_pagination(&mut self, name: &str) {
        if let Some(index) = self.0.iter().position(|(key, _)| key == name) {
            self.0.remove(index);
        }
    }
}

/// Implement for application-specific column types.
pub trait Decode: Sized {
    fn decode(value: &Value) -> Result<Self>;
}

impl Decode for Value {
    fn decode(value: &Value) -> Result<Self> {
        Ok(value.clone())
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(value: &Value) -> Result<Self> {
        if matches!(value, Value::Null) {
            Ok(None)
        } else {
            T::decode(value).map(Some)
        }
    }
}

impl Decode for String {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Text(v) | Value::Clob(v) | Value::Json(v) => Ok(v.clone()),
            Value::Integer(n) => Ok(n.to_string()),
            Value::Bool(b) => Ok(u8::from(*b).to_string()),
            Value::Float(n) => Ok(n.to_string()),
            _ => Err(Error::Decode("expected non-null text".into())),
        }
    }
}
impl Decode for Vec<u8> {
    fn decode(value: &Value) -> Result<Self> {
        if let Value::Bytes(bytes) = value {
            return Ok(bytes.clone());
        }
        Err(Error::Decode("expected non-null binary data".into()))
    }
}
impl Decode for bool {
    fn decode(value: &Value) -> Result<Self> {
        match String::decode(value)?.as_str() {
            "1" | "true" => Ok(true),
            "0" | "false" => Ok(false),
            _ => Err(Error::Decode("expected a boolean".into())),
        }
    }
}

macro_rules! decode_numbers {
    ($($t:ty),*) => {$(
        impl Decode for $t {
            fn decode(value: &Value) -> Result<Self> {
                String::decode(value)?.parse().map_err(|_| Error::Decode(concat!("expected ",stringify!($t)).into()))
            }
        }
    )*}
}
decode_numbers!(u8, u16, u32, u64, usize, i8, i16, i32, i64, i128, f32, f64);

/// Application models can map columns by name with `row.get("id")?`.
pub trait FromRow: Sized {
    fn from_row(row: Row) -> Result<Self>;
}

impl FromRow for Row {
    fn from_row(row: Row) -> Result<Self> {
        Ok(row)
    }
}
impl<T: Decode> FromRow for T {
    fn from_row(row: Row) -> Result<Self> {
        row.at(0)
    }
}
impl<A: Decode, B: Decode> FromRow for (A, B) {
    fn from_row(row: Row) -> Result<Self> {
        Ok((row.at(0)?, row.at(1)?))
    }
}
impl<A: Decode, B: Decode, C: Decode> FromRow for (A, B, C) {
    fn from_row(row: Row) -> Result<Self> {
        Ok((row.at(0)?, row.at(1)?, row.at(2)?))
    }
}

impl serde::Serialize for Value {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_none(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Integer(n) => serializer.serialize_i64(*n),
            Self::Float(n) => serializer.serialize_f64(*n),
            Self::Bytes(bytes) => serializer.serialize_bytes(bytes),
            #[cfg(feature = "oci")]
            Self::Blob(_) => serializer.serialize_str("[LOB]"),
            Self::Text(s) | Self::Clob(s) | Self::Json(s) => serializer.serialize_str(s),
        }
    }
}
impl serde::Serialize for Row {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(k, v)| (k, v)))
    }
}
