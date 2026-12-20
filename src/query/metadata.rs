//! OCI cannot fetch native JSON directly with rust-oracle 0.6. Describe simple table
//! projections once per session so we can request JSON_SERIALIZE before executing them.
use super::{Query, Result, Statement, expression::alias};
use crate::{Connection, FromRow, Row, Version};
use std::collections::HashMap;

struct Field {
    name: String,
    json: bool,
    visible: bool,
}

impl FromRow for Field {
    fn from_row(row: Row) -> Result<Self> {
        Ok(Self {
            name: row.at(0)?,
            json: row.at(1)?,
            visible: row.at(2)?,
        })
    }
}

#[derive(Default)]
pub(crate) struct JsonColumns(HashMap<String, Vec<Field>>);

impl JsonColumns {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    fn columns(&mut self, db: &Connection, table: &str) -> Result<&[Field]> {
        let cfg = db.config();
        let (owner, name) = cfg.qualified_name(table)?;
        let entry = self.0.entry(cfg.table_name(table)?);
        use std::collections::hash_map::Entry;
        Ok(match entry {
            Entry::Occupied(v) => v.into_mut(),
            Entry::Vacant(v) => {
                let columns = db.select::<Field>(
                    "select c.column_name, decode(c.data_type,'JSON',1,0), decode(c.hidden_column,'NO',1,0)
                       from all_tab_cols c
                      where c.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA'))
                        and c.table_name=upper(:2) and c.user_generated='YES'
                        and exists (select 1 from all_tab_cols j where j.owner=c.owner
                                    and j.table_name=c.table_name and j.data_type='JSON')
                      order by c.column_id",
                    &[owner.into(), name.into()],
                )?;
                v.insert(columns)
            }
        })
    }
}

impl Query<'_, Connection> {
    pub(crate) fn retrieval_sql(&self) -> Result<Statement> {
        let plan = &self.plan;
        if self.db.config().server_version < Version::V21c
            || (plan.columns.is_empty() && !plan.distances.is_empty())
            || !plan.simple_table()
            || !plan.json_columns.is_empty()
            || (!plan.columns.is_empty() && plan.columns.iter().all(|c| c.contains("->")))
        {
            return self.to_sql();
        }
        let (table, _) = super::expression::table_alias(&plan.table);
        let mut cache = self.db.json_columns.borrow_mut();
        let columns = cache.columns(self.db, table)?;
        if columns.is_empty() {
            return self.to_sql();
        }

        let mut query = self.clone();
        if query.plan.columns.is_empty() {
            query.plan.columns.push("*".into());
        }
        let mut projection = Vec::new();
        for selection in &query.plan.columns {
            let (name, _) = alias(selection);
            let col = name.rsplit('.').next().unwrap_or_default();
            if col == "*" {
                for field in columns.iter().filter(|c| c.visible) {
                    projection.push(field.name.clone());
                    if field.json {
                        query.plan.json_columns.push(field.name.clone());
                    }
                }
            } else {
                if !name.contains("->")
                    && columns
                        .iter()
                        .any(|c| c.json && c.name.eq_ignore_ascii_case(col))
                {
                    query.plan.json_columns.push(name.to_owned());
                }
                projection.push(selection.clone());
            }
        }
        query.plan.columns = projection;
        query.to_sql()
    }
}
