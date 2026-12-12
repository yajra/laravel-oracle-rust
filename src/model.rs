//! Give an application row type an Oracle table, key and optional named sequence.
use crate::{Connection, Error, FromRow, Query, Result, Value, Values, col};

/// Implement this and [`FromRow`] for an application-owned record.
/// An explicit sequence is optional. Identity columns and Oracle triggers supply keys by default.
pub trait Model: FromRow {
    const TABLE: &'static str;
    const KEY: &'static str = "id";
    const SEQUENCE: Option<&'static str> = None;

    fn query(db: &Connection) -> Query<'_, Connection> {
        db.table(Self::TABLE)
    }

    fn find(db: &Connection, id: impl Into<Value>) -> Result<Option<Self>> {
        Self::query(db).filter(col(Self::KEY).eq(id)).first()
    }

    fn sequence_name() -> String {
        Self::SEQUENCE
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}_{}_seq", Self::TABLE, Self::KEY))
    }

    fn next_value(db: &Connection) -> Result<i64> {
        db.sequence(&Self::sequence_name()).next_value()
    }

    /// Hydrate the inserted row, including database defaults. Roll back if decoding fails.
    fn create(db: &Connection, mut values: Values) -> Result<Self> {
        db.transaction(|db| {
            let explicit = values
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(Self::KEY))
                .map(|(_, value)| value.clone())
                .filter(|v| !matches!(v, Value::Null));
            let key = if let Some(id) = explicit {
                Self::query(db).insert(values)?;
                id
            } else {
                if Self::SEQUENCE.is_some() {
                    values.retain(|(name, _)| !name.eq_ignore_ascii_case(Self::KEY));
                    values.push((Self::KEY.into(), Self::next_value(db)?.into()));
                }
                Self::query(db).insert_returning(values, Self::KEY)?.into()
            };
            Self::find(db, key)?.ok_or_else(|| Error::Decode("inserted model was not found".into()))
        })
    }

    /// Update an existing key and return the reloaded row. A missing record returns None.
    /// A decode failure rolls back the write, including any changed LOBs.
    fn update(db: &Connection, id: impl Into<Value>, changes: Values) -> Result<Option<Self>> {
        let id = id.into();
        if matches!(id, Value::Null)
            || changes.iter().any(|(name, _)| {
                name.rsplit('.')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case(Self::KEY))
            })
        {
            return Err(Error::Invalid(
                "model updates require a non-null, unchanged primary key".into(),
            ));
        }
        if changes.is_empty() {
            return Self::find(db, id);
        }
        db.transaction(|db| {
            let changed = Self::query(db)
                .filter(col(Self::KEY).eq(id.clone()))
                .update(changes)?;
            match changed {
                0 => Ok(None),
                1 => Self::find(db, id)?
                    .map(Some)
                    .ok_or_else(|| Error::Decode("updated model was not found".into())),
                _ => Err(Error::Invalid("model key matches multiple rows".into())),
            }
        })
    }

    fn delete(db: &Connection, id: impl Into<Value>) -> Result<bool> {
        let id = id.into();
        if matches!(id, Value::Null) {
            return Err(Error::Invalid(
                "model deletes require a non-null primary key".into(),
            ));
        }
        db.transaction(
            |db| match Self::query(db).filter(col(Self::KEY).eq(id)).delete()? {
                0 => Ok(false),
                1 => Ok(true),
                _ => Err(Error::Invalid("model key matches multiple rows".into())),
            },
        )
    }
}

impl Query<'_, Connection> {
    /// Equivalent to OracleUserProvider::retrieveByCredentials. The guard verifies passwords.
    pub fn retrieve_by_credentials<T: FromRow>(&self, credentials: Values) -> Result<Option<T>> {
        let mut query = self.clone();
        let mut has_identity = false;
        for (key, value) in credentials {
            if !key.to_ascii_lowercase().contains("password") {
                query = query.filter(col(key).eq_ignore_case(value));
                has_identity = true;
            }
        }
        if !has_identity {
            return Ok(None);
        }
        query.first()
    }

    pub fn presence_count(&self, column: &str, value: impl Into<Value>) -> Result<u64> {
        let lookup = self.clone().filter(col(column).eq(value));
        self.db.case_insensitive(|| lookup.count())
    }

    pub fn presence_multi_count<T: Into<Value>>(
        &self,
        column: &str,
        values: impl IntoIterator<Item = T>,
    ) -> Result<u64> {
        let lookup = self
            .clone()
            .select([column])
            .filter(col(column).in_list(values))
            .filter(col(column).is_not_null())
            .distinct();
        self.db.case_insensitive(|| lookup.count())
    }
}

impl Connection {
    fn case_insensitive<T>(&self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        let previous = self.select::<(String,String)>(
            "select parameter, value from nls_session_parameters where parameter in ('NLS_SORT','NLS_COMP')", &[])?;
        self.use_case_insensitive_session()?;
        let result = operation();
        let vars = previous
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        self.set_session_vars(&vars)?;
        result
    }
}
