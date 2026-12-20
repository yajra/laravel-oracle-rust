//! rust-oracle 0.6 cannot decode native JSON or VECTOR columns. Describe simple
//! tables once per session and ask Oracle to serialize those columns as CLOBs.
use super::{Query, Result, Statement, expression::alias, select::NativeType};
use crate::{Connection, FromRow, Row, Version};
use std::collections::HashMap;

struct Field {
    name: String,
    serialize: Option<NativeType>,
    visible: bool,
}

impl FromRow for Field {
    fn from_row(row: Row) -> Result<Self> {
        Ok(Self {
            name: row.at(0)?,
            serialize: match row.at::<String>(1)?.as_str() {
                "JSON" => Some(NativeType::Json),
                "VECTOR" => Some(NativeType::Vector),
                _ => None,
            },
            visible: row.at(2)?,
        })
    }
}

#[derive(Default)]
pub(crate) struct ColumnCache(HashMap<String, Vec<Field>>);

impl ColumnCache {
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
                    "select c.column_name, c.data_type, decode(c.hidden_column,'NO',1,0)
                       from all_tab_cols c
                      where c.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA'))
                        and c.table_name=upper(:2) and c.user_generated='YES'
                        and exists (select 1 from all_tab_cols j where j.owner=c.owner
                                    and j.table_name=c.table_name and j.data_type in ('JSON','VECTOR'))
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
            || (!plan.columns.is_empty()
                && plan
                    .columns
                    .iter()
                    .all(|c| c.contains("->") || plan.serialize.contains_key(alias(c).0)))
        {
            return self.to_sql();
        }
        let (table, _) = super::expression::table_alias(&plan.table);
        let mut cache = self.db.column_cache.borrow_mut();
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
                    if let Some(kind) = field.serialize {
                        query.plan.serialize.insert(field.name.clone(), kind);
                    }
                }
            } else {
                if !name.contains("->")
                    && let Some(kind) = columns
                        .iter()
                        .find(|c| c.name.eq_ignore_ascii_case(col))
                        .and_then(|c| c.serialize)
                {
                    query.plan.serialize.entry(name.to_owned()).or_insert(kind);
                }
                projection.push(selection.clone());
            }
        }
        query.plan.columns = projection;
        query.to_sql()
    }
}
