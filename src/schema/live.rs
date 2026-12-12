use super::{Blueprint, Column, SequenceOptions, trigger_sql};
use crate::{Connection, Error, Result, Row, Value, Version, query::ident};

pub struct Schema<'db>(&'db Connection);
pub struct Sequence<'db> {
    db: &'db Connection,
    name: String,
}

impl Connection {
    pub fn schema(&self) -> Schema<'_> {
        Schema(self)
    }
    pub fn sequence(&self, name: &str) -> Sequence<'_> {
        Sequence {
            db: self,
            name: name.into(),
        }
    }
}

fn ignore_missing(result: Result<u64>, code: i32) -> Result<()> {
    match result {
        Err(e) if e.code() == Some(code) => Ok(()),
        result => result.map(|_| ()),
    }
}
fn owner_name(db: &Connection, name: &str) -> Result<[Value; 2]> {
    let (owner, table) = db.config().qualified_name(name)?;
    Ok([owner.into(), table.into()])
}

impl Sequence<'_> {
    fn quoted(&self) -> Result<String> {
        self.db.config().table_name(&self.name)
    }
    pub fn create(&self, options: SequenceOptions) -> Result<()> {
        self.db
            .execute(&options.create_sql(&self.quoted()?)?, &[])?;
        Ok(())
    }
    pub fn exists(&self) -> Result<bool> {
        let sql = "select count(*) from all_sequences where sequence_owner = coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and sequence_name=upper(:2)";
        Ok(self
            .db
            .select::<u64>(sql, &owner_name(self.db, &self.name)?)?[0]
            > 0)
    }
    pub fn drop_if_exists(&self) -> Result<()> {
        ignore_missing(
            self.db
                .execute(&format!("drop sequence {}", self.quoted()?), &[]),
            2289,
        )
    }
    pub fn next_value(&self) -> Result<i64> {
        Ok(self
            .db
            .raw
            .query_row_as(&format!("select {}.nextval from dual", self.quoted()?), &[])?)
    }
    pub fn current_value(&self) -> Result<i64> {
        match self
            .db
            .raw
            .query_row_as(&format!("select {}.currval from dual", self.quoted()?), &[])
        {
            Err(e) if matches!(e.oci_code(), Some(2289 | 8002)) => Ok(0),
            result => result.map_err(Into::into),
        }
    }
}

impl Schema<'_> {
    /// DDL is not transactional in Oracle. Validate every statement before creating the table.
    pub fn create(&self, table: &str, build: impl FnOnce(&mut Blueprint)) -> Result<()> {
        let mut blueprint = Blueprint::new(table);
        build(&mut blueprint);
        for sql in blueprint.to_sql(self.0.config())? {
            self.0.execute(&sql, &[])?;
        }
        Ok(())
    }
    fn alter(&self, table: &str, clause: &str) -> Result<()> {
        let name = self.0.config().table_name(table)?;
        self.0
            .execute(&format!("alter table {name} {clause}"), &[])?;
        Ok(())
    }
    pub fn add(&self, table: &str, column: &Column) -> Result<()> {
        self.alter(
            table,
            &format!("add ( {} )", column.sql(self.0.config(), None)?),
        )
    }
    pub fn change(&self, table: &str, column: &Column) -> Result<()> {
        let current = self
            .columns(table)?
            .into_iter()
            .find(|r| {
                r.get::<String>("name")
                    .is_ok_and(|n| n.eq_ignore_ascii_case(&column.name))
            })
            .ok_or_else(|| Error::Invalid("cannot change an unknown column".into()))?;
        self.alter(
            table,
            &format!(
                "modify ( {} )",
                column.sql(self.0.config(), Some(current.get("nullable")?))?
            ),
        )
    }
    pub fn rename_column(&self, table: &str, from: &str, to: &str) -> Result<()> {
        self.alter(
            table,
            &format!("rename column {} to {}", ident(from), ident(to)),
        )
    }
    pub fn rename(&self, table: &str, to: &str) -> Result<()> {
        self.alter(
            table,
            &format!(
                "rename to {}",
                ident(&format!("{}{to}", self.0.config().prefix))
            ),
        )
    }
    pub fn drop_columns(&self, table: &str, columns: &[&str]) -> Result<()> {
        if columns.is_empty() {
            return Err(Error::Invalid("no columns to drop".into()));
        }
        let cols = columns
            .iter()
            .map(|c| ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        self.alter(table, &format!("drop ( {cols} )"))
    }
    pub fn drop_constraint(&self, table: &str, name: &str) -> Result<()> {
        self.alter(table, &format!("drop constraint {}", ident(name)))
    }
    pub fn rename_index(&self, from: &str, to: &str) -> Result<()> {
        self.0.execute(
            &format!("alter index {} rename to {}", ident(from), ident(to)),
            &[],
        )?;
        Ok(())
    }
    pub fn drop_index(&self, name: &str) -> Result<()> {
        self.0
            .execute(&format!("drop index {}", ident(name)), &[])?;
        Ok(())
    }
    pub fn create_trigger(
        &self,
        table: &str,
        column: &str,
        trigger: &str,
        sequence: &str,
    ) -> Result<()> {
        let cfg = self.0.config();
        self.0.execute(
            &trigger_sql(
                &cfg.table_name(table)?,
                column,
                &cfg.table_name(trigger)?,
                &cfg.table_name(sequence)?,
            ),
            &[],
        )?;
        Ok(())
    }
    pub fn drop_trigger(&self, name: &str) -> Result<()> {
        ignore_missing(
            self.0.execute(
                &format!("drop trigger {}", self.0.config().table_name(name)?),
                &[],
            ),
            4080,
        )
    }
    pub fn drop_table(&self, table: &str) -> Result<()> {
        self.drop_inner(table, false)
    }
    pub fn drop_if_exists(&self, table: &str) -> Result<()> {
        self.drop_inner(table, true)
    }

    fn drop_inner(&self, table: &str, if_exists: bool) -> Result<()> {
        let config = self.0.config();
        let sql = if if_exists {
            config.drop_if_exists_sql(table)?
        } else {
            format!("drop table {}", config.table_name(table)?)
        };
        // Restrict cleanup to the matching generated trigger's sequence. A similarly named
        // standalone sequence is not evidence that this table owns it.
        let linked = self.0.select::<(String,String,String)>(
            "select c.column_name, t.trigger_name, d.referenced_name
             from all_constraints k join all_cons_columns c on c.owner=k.owner and c.constraint_name=k.constraint_name
             join all_triggers t on t.table_owner=k.owner and t.table_name=k.table_name
             join all_dependencies d on d.owner=t.owner and d.name=t.trigger_name and d.type='TRIGGER'
             where k.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and k.table_name=upper(:2)
               and k.constraint_type='P' and c.position=1 and d.referenced_type='SEQUENCE' and d.referenced_owner=k.owner",
             &owner_name(self.0,table)?)?;
        self.0.execute(&sql, &[])?;
        for (column, trigger, sequence) in linked {
            let seq = config.auto_name(table, &column, "seq")?;
            let trg = config.auto_name(table, &column, "trg")?;
            if seq.ends_with(&ident(&sequence)) && trg.ends_with(&ident(&trigger)) {
                ignore_missing(self.0.execute(&format!("drop sequence {seq}"), &[]), 2289)?;
            }
        }
        Ok(())
    }

    pub fn schemas(&self) -> Result<Vec<Row>> {
        self.0.select("select lower(username) as \"name\", decode(username,user,1,0) as \"default\" from all_users order by username",&[])
    }
    pub fn tables(&self, owner: Option<&str>) -> Result<Vec<Row>> {
        self.0.select("select lower(t.owner) as \"schema\", lower(t.table_name) as \"name\", c.comments as \"comment\" from all_tables t
          left join all_tab_comments c on c.owner=t.owner and c.table_name=t.table_name and c.table_type='TABLE'
          where t.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and t.nested='NO' and t.secondary='N' order by t.table_name",
          &[owner.into()])
    }
    pub fn views(&self, owner: Option<&str>) -> Result<Vec<Row>> {
        self.0.select("select lower(owner) as \"schema\", lower(view_name) as \"name\", text as \"definition\" from all_views
          where owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) order by view_name",&[owner.into()])
    }
    pub fn types(&self, owner: Option<&str>) -> Result<Vec<Row>> {
        self.0.select("select lower(owner) as \"schema\", lower(type_name) as \"name\", typecode as \"type\" from all_types
          where owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) order by type_name",&[owner.into()])
    }
    pub fn has_table(&self, table: &str) -> Result<bool> {
        Ok(self.0.select::<u64>("select count(*) from all_tables where owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and table_name=upper(:2)",&owner_name(self.0,table)?)?[0]>0)
    }
    pub fn has_view(&self, view: &str) -> Result<bool> {
        Ok(self.0.select::<u64>("select count(*) from all_views where owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and view_name=upper(:2)",&owner_name(self.0,view)?)?[0]>0)
    }
    pub fn columns(&self, table: &str) -> Result<Vec<Row>> {
        let (auto, visible) = if self.0.config().server_version >= Version::V12c {
            (
                "decode(t.identity_column,'YES',1,0)",
                "(t.hidden_column='NO' or t.user_generated='YES')",
            )
        } else {
            ("0", "t.hidden_column='NO'")
        };
        let sql = format!("select lower(t.column_name) as \"name\", lower(t.data_type) as \"type_name\",
              t.data_length as \"length\", t.data_precision as \"precision\", t.data_scale as \"scale\", decode(t.nullable,'Y',1,0) as \"nullable\",
              {auto} as \"auto_increment\", t.data_default as \"default\", c.comments as \"comment\", t.virtual_column as \"virtual\"
            from all_tab_cols t left join all_col_comments c on c.owner=t.owner and c.table_name=t.table_name and c.column_name=t.column_name
            where t.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and t.table_name=upper(:2) and {visible} order by t.internal_column_id");
        self.0.select(&sql, &owner_name(self.0, table)?)
    }
    pub fn column_listing(&self, table: &str) -> Result<Vec<String>> {
        self.columns(table)?
            .into_iter()
            .map(|r| r.get("name"))
            .collect()
    }
    pub fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        Ok(self
            .column_listing(table)?
            .iter()
            .any(|c| c.eq_ignore_ascii_case(column)))
    }
    pub fn indexes(&self, table: &str) -> Result<Vec<Row>> {
        self.0.select("select lower(i.index_name) as \"name\", lower(i.index_type) as \"type\", decode(i.uniqueness,'UNIQUE',1,0) as \"unique\",
             max(decode(k.constraint_type,'P',1,0)) as \"primary\",
             listagg(lower(c.column_name), ',') within group (order by c.column_position) as \"columns\"
             from all_indexes i join all_ind_columns c on c.index_owner=i.owner and c.index_name=i.index_name
             left join all_constraints k on k.index_owner=i.owner and k.index_name=i.index_name and k.constraint_type='P'
             where i.table_owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and i.table_name=upper(:2)
             group by i.index_name,i.index_type,i.uniqueness order by i.index_name",&owner_name(self.0,table)?)
    }
    pub fn foreign_keys(&self, table: &str) -> Result<Vec<Row>> {
        self.0.select("select lower(k.constraint_name) as \"name\", lower(k.r_owner) as \"foreign_schema\", lower(r.table_name) as \"foreign_table\",
             listagg(lower(c.column_name), ',') within group (order by c.position) as \"columns\",
             listagg(lower(r.column_name), ',') within group (order by c.position) as \"foreign_columns\",
             lower(k.delete_rule) as \"on_delete\", k.status as \"status\"
             from all_constraints k join all_cons_columns c on c.owner=k.owner and c.constraint_name=k.constraint_name
             join all_cons_columns r on r.owner=k.r_owner and r.constraint_name=k.r_constraint_name and r.position=c.position
             where k.constraint_type='R' and k.owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA')) and k.table_name=upper(:2)
             group by k.constraint_name,k.r_owner,r.table_name,k.delete_rule,k.status order by k.constraint_name",&owner_name(self.0,table)?)
    }
}
