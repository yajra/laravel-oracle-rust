//! Typed, ordered dictionary results. Keep native and portable type names separate.
use super::{Schema, live::owner_name};
use crate::{Error, FromRow, Result, Row, Version};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Generation {
    #[serde(rename = "type")]
    pub kind: String,
    pub expression: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ColumnInfo {
    pub name: String,
    pub type_name: String,
    #[serde(rename = "type")]
    pub data_type: String,
    pub collation: Option<String>,
    pub nullable: bool,
    pub default: Option<String>,
    pub auto_increment: bool,
    pub comment: Option<String>,
    pub generation: Option<Generation>,
    pub length: u64,
    pub precision: u32,
    pub scale: i32,
    pub invisible: bool,
}

impl FromRow for ColumnInfo {
    fn from_row(row: Row) -> Result<Self> {
        let type_name: String = row.get("type_name")?;
        let precision = row.get::<Option<u32>>("precision")?.unwrap_or_default();
        let scale = row.get::<Option<i32>>("scale")?.unwrap_or_default();
        let data_type = match (type_name.as_str(), precision, scale) {
            ("number", 19, 0) => "bigint",
            ("number", 10, 0) => "int",
            ("number", 5, 0) => "smallint",
            ("number", 1, 0) => "boolean",
            ("number", _, 1..) => "decimal",
            ("number", _, _) => "number",
            (other, _, _) => other,
        }
        .to_owned();
        let mut default = row.get::<Option<String>>("default")?;
        let generation = if row.get::<bool>("virtual")? {
            default.take().map(|expression| Generation {
                kind: "virtual".into(),
                expression,
            })
        } else {
            None
        };
        Ok(Self {
            name: row.get("name")?,
            type_name,
            data_type,
            collation: row.get("collation")?,
            nullable: row.get("nullable")?,
            default,
            auto_increment: row.get("auto_increment")?,
            comment: row.get("comment")?,
            generation,
            length: row.get("length")?,
            precision,
            scale,
            invisible: row.get("invisible")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(rename = "type")]
    pub index_type: String,
    pub unique: bool,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForeignKeyInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub foreign_schema: String,
    pub foreign_table: String,
    pub foreign_columns: Vec<String>,
    pub on_delete: String,
    pub enabled: bool,
}

impl Schema<'_> {
    pub fn columns(&self, table: &str) -> Result<Vec<ColumnInfo>> {
        let version = self.0.config().server_version;
        let (auto, visible) = if version >= Version::V12c {
            (
                "decode(t.identity_column,'YES',1,0)",
                "(t.hidden_column='NO' or t.user_generated='YES')",
            )
        } else {
            ("0", "t.hidden_column='NO'")
        };
        let collation = if version >= Version::V12cR2 {
            "lower(t.collation)"
        } else {
            "null"
        };
        let sql = format!(
            r#"select lower(t.column_name) as "name", lower(nvl(t.data_type_mod,t.data_type)) as "type_name",
              case when t.data_type in ('VARCHAR','VARCHAR2','NVARCHAR2','CHAR','NCHAR') then t.char_length else t.data_length end as "length",
              t.data_precision as "precision", t.data_scale as "scale", decode(t.nullable,'Y',1,0) as "nullable",
              {collation} as "collation", {auto} as "auto_increment", t.data_default as "default", c.comments as "comment",
              decode(t.virtual_column,'YES',1,0) as "virtual", decode(t.hidden_column,'YES',1,0) as "invisible"
            from all_tab_cols t left join all_col_comments c on c.owner=t.owner and c.table_name=t.table_name and c.column_name=t.column_name
            where t.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and t.table_name=upper(:2) and {visible}
            order by t.column_id, t.internal_column_id"#
        );
        self.0.select(&sql, &owner_name(self.0, table)?)
    }

    pub fn column_listing(&self, table: &str) -> Result<Vec<String>> {
        Ok(self.columns(table)?.into_iter().map(|c| c.name).collect())
    }
    pub fn column(&self, table: &str, name: &str) -> Result<ColumnInfo> {
        self.columns(table)?
            .into_iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| Error::Invalid(format!("unknown column {name} on {table}")))
    }
    pub fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        Ok(self
            .column_listing(table)?
            .iter()
            .any(|c| c.eq_ignore_ascii_case(column)))
    }

    pub fn indexes(&self, table: &str) -> Result<Vec<IndexInfo>> {
        // COLUMN_EXPRESSION is LONG. Read it directly, then group ordered columns in Rust
        // so function arguments containing commas remain a single expression.
        // A grantee can see a primary constraint with a null INDEX_OWNER. Match the
        // table as well as the index name before falling back to its owner.
        let rows = self.0.select::<Row>(
            "select lower(i.index_name), lower(i.index_type), decode(i.uniqueness,'UNIQUE',1,0),
                decode(k.constraint_type,'P',1,0), c.column_name, e.column_expression
             from all_indexes i join all_ind_columns c on c.index_owner=i.owner and c.index_name=i.index_name
             left join all_constraints k on k.owner=i.table_owner and k.table_name=i.table_name
                  and coalesce(k.index_owner,k.owner)=i.owner and k.index_name=i.index_name and k.constraint_type='P'
             left join all_ind_expressions e on e.index_owner=c.index_owner and e.index_name=c.index_name and e.column_position=c.column_position
             where i.table_owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and i.table_name=upper(:2)
             order by i.index_name, c.column_position", &owner_name(self.0,table)?)?;
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for row in rows {
            let name: String = row.at(0)?;
            if indexes.last().is_none_or(|i| i.name != name) {
                indexes.push(IndexInfo {
                    name,
                    index_type: row.at(1)?,
                    unique: row.at(2)?,
                    primary: row.at(3)?,
                    columns: vec![],
                });
            }
            let column = row.at::<Option<String>>(5)?.unwrap_or(row.at(4)?);
            indexes
                .last_mut()
                .unwrap()
                .columns
                .push(column.trim().to_lowercase());
        }
        Ok(indexes)
    }
    pub fn has_index(&self, table: &str, name: &str) -> Result<bool> {
        Ok(self
            .indexes(table)?
            .iter()
            .any(|index| index.name.eq_ignore_ascii_case(name)))
    }

    pub fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKeyInfo>> {
        let rows = self.0.select::<Row>("select lower(k.constraint_name), lower(k.r_owner), lower(r.table_name),
             lower(c.column_name), lower(r.column_name), k.delete_rule, decode(k.status,'ENABLED',1,0)
             from all_constraints k join all_cons_columns c on c.owner=k.owner and c.constraint_name=k.constraint_name
             join all_cons_columns r on r.owner=k.r_owner and r.constraint_name=k.r_constraint_name and r.position=c.position
             where k.constraint_type='R' and k.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and k.table_name=upper(:2)
             order by k.constraint_name,c.position",&owner_name(self.0,table)?)?;
        let mut keys: Vec<ForeignKeyInfo> = vec![];
        for row in rows {
            let name: String = row.at(0)?;
            if keys.last().is_none_or(|k| k.name != name) {
                keys.push(ForeignKeyInfo {
                    name,
                    foreign_schema: row.at(1)?,
                    foreign_table: row.at(2)?,
                    columns: vec![],
                    foreign_columns: vec![],
                    on_delete: row.at(5)?,
                    enabled: row.at(6)?,
                });
            }
            let key = keys.last_mut().unwrap();
            key.columns.push(row.at(3)?);
            key.foreign_columns.push(row.at(4)?);
        }
        Ok(keys)
    }
}
