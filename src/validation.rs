use crate::{Oracle, Value, col, query::Predicate};
use laravel::validation::{Field, RuleError, ValidationRule};

/// Wrap this with Laravel's `Rule::custom` for case-insensitive presence validation.
#[derive(Clone)]
pub struct PresenceRule {
    oracle: Oracle,
    table: String,
    column: String,
    unique: bool,
    filters: Vec<Predicate>,
}

impl Oracle {
    pub fn unique(&self, table: &str, column: &str) -> PresenceRule {
        PresenceRule {
            oracle: self.clone(),
            table: table.into(),
            column: column.into(),
            unique: true,
            filters: vec![],
        }
    }
    pub fn exists(&self, table: &str, column: &str) -> PresenceRule {
        PresenceRule {
            unique: false,
            ..self.unique(table, column)
        }
    }
}
impl PresenceRule {
    pub fn filter(mut self, predicate: Predicate) -> Self {
        self.filters.push(predicate);
        self
    }
    pub fn ignore(self, id: impl Into<Value>) -> Self {
        self.ignore_column("id", id)
    }
    pub fn ignore_column(self, column: &str, id: impl Into<Value>) -> Self {
        self.filter(col(column).ne(id))
    }
    pub async fn passes(&self, value: impl Into<Value>) -> laravel::Result<bool> {
        let value = value.into();
        let table = self.table.clone();
        let column = self.column.clone();
        let filters = self.filters.clone();
        let count = self
            .oracle
            .run(move |db| {
                let query = filters
                    .into_iter()
                    .fold(db.table(&table), |q, p| q.filter(p));
                query.presence_count(&column, value)
            })
            .await?;
        Ok(if self.unique { count == 0 } else { count > 0 })
    }
}

impl ValidationRule for PresenceRule {
    async fn validate(&self, field: &Field<'_>) -> std::result::Result<(), RuleError> {
        let Some(input) = field.value else {
            return Ok(());
        };
        let value = if let Some(s) = input.as_str() {
            Value::from(s)
        } else if let Some(n) = input.as_number().and_then(|n| n.as_i64()) {
            Value::Integer(n)
        } else if let Some(b) = input.as_bool() {
            Value::Bool(b)
        } else {
            return Err(field.reject("The :attribute field must be a scalar value."));
        };
        if self.passes(value).await? {
            Ok(())
        } else if self.unique {
            Err(field.reject("The :attribute has already been taken."))
        } else {
            Err(field.reject("The selected :attribute is invalid."))
        }
    }
}
