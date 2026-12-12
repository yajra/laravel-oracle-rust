//! Inspect Oracle Text indexes before dropping their tables. An index keeps a copy
//! of the datastore settings, while the named preference outlives the index.
use super::{Schema, live::owner_name};
use crate::{Error, Result, config::simple_name, query::ident};
use std::collections::BTreeSet;

struct ContextIndex {
    name: String,
    column: String,
    parameters: Option<String>,
}

impl ContextIndex {
    fn preference(&self) -> Option<String> {
        let (base, suffix) = self.name.rsplit_once('_')?;
        suffix.parse::<u32>().ok()?;
        let expected = format!("{base}_PREFERENCE");
        let mut params = self.parameters.as_deref()?.split_whitespace();
        if params.next()?.eq_ignore_ascii_case("datastore")
            && params.next()?.eq_ignore_ascii_case(&expected)
            && simple_name(&expected).is_ok()
        {
            Some(expected)
        } else {
            None
        }
    }
}

impl Schema<'_> {
    pub fn has_oracle_text(&self) -> Result<bool> {
        let n: u64 = self.0.native().query_row_as(
            "select count(*) from all_users where username='CTXSYS'",
            &[],
        )?;
        Ok(n > 0)
    }

    fn text_indexes(&self, table: &str) -> Result<Vec<ContextIndex>> {
        let rows = self.0.select::<(String, String, Option<String>)>(
            "select i.index_name, c.column_name, i.parameters
               from user_indexes i join user_ind_columns c on c.index_name=i.index_name
              where i.table_owner=coalesce(upper(:1),sys_context('USERENV','CURRENT_SCHEMA'))
                and i.table_name=upper(:2) and i.ityp_owner='CTXSYS' and i.ityp_name='CONTEXT'",
            &owner_name(self.0, table)?,
        )?;
        Ok(rows
            .into_iter()
            .map(|(name, column, parameters)| ContextIndex {
                name,
                column,
                parameters,
            })
            .collect())
    }

    pub(super) fn text_preferences(&self, table: &str) -> Result<BTreeSet<String>> {
        Ok(self
            .text_indexes(table)?
            .iter()
            .filter_map(ContextIndex::preference)
            .collect())
    }

    pub(super) fn release_preferences(&self, prefs: BTreeSet<String>) -> Result<()> {
        for pref in prefs {
            let in_use: u64 = self.0.native().query_row_as(
                "select count(*) from user_indexes where ityp_owner='CTXSYS' and ityp_name='CONTEXT'
                 and instr(' ' || upper(parameters) || ' ', ' DATASTORE ' || :1 || ' ') > 0", &[&pref])?;
            if in_use == 0 {
                self.0.execute(
                    "begin for p in (select pre_name from ctx_user_preferences
                      where pre_name = :1 and pre_object = 'MULTI_COLUMN_DATASTORE') loop
                      ctx_ddl.drop_preference(p.pre_name); end loop; end;",
                    &[pref.into()],
                )?;
            }
        }
        Ok(())
    }

    /// Drop the requested Oracle Text indexes only on the specified table.
    pub fn drop_full_text(&self, table: &str, columns: &[&str]) -> Result<()> {
        if columns.is_empty() {
            return Err(Error::Invalid(
                "specify one or more full-text columns".into(),
            ));
        }
        let mut prefs = BTreeSet::new();
        for index in self.text_indexes(table)? {
            if columns
                .iter()
                .any(|name| index.column.eq_ignore_ascii_case(name))
            {
                if let Some(pref) = index.preference() {
                    prefs.insert(pref);
                }
                self.0
                    .execute(&format!("drop index {}", ident(&index.name)), &[])?;
            }
        }
        self.release_preferences(prefs)
    }
}
