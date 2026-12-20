//! Schema-wide migration operations. Oracle commits DDL even inside a transaction.
use super::Schema;
use crate::{Error, Result};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

// Dictionary names can be quoted, case-sensitive identifiers created outside the builder.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

type Constraint = (String, String, bool);

impl Schema<'_> {
    fn check_owner(&self) -> Result<()> {
        let config = self.0.config();
        let (owner, current): (String, String) = self.0.native().query_row_as(
            "select user, sys_context('USERENV','CURRENT_SCHEMA') from dual",
            &[],
        )?;
        if owner != current
            || matches!(owner.as_str(), "SYS" | "SYSTEM")
            || !config.prefix.is_empty()
            || (!config.prefix_schema.is_empty()
                && !config.prefix_schema.eq_ignore_ascii_case(&owner))
        {
            return Err(Error::Invalid(
                "schema-wide operations require the login's own unprefixed application schema"
                    .into(),
            ));
        }
        if self.0.transaction_level() != 0 {
            return Err(Error::Invalid(
                "run schema-wide DDL outside a transaction".into(),
            ));
        }
        Ok(())
    }

    fn constraints(&self, enabled: bool) -> Result<Vec<Constraint>> {
        self.check_owner()?;
        self.0.select(
            "select table_name, constraint_name, decode(validated,'VALIDATED',1,0)
             from user_constraints where constraint_type='R' and status=:1
             order by table_name, constraint_name",
            &[if enabled { "ENABLED" } else { "DISABLED" }.into()],
        )
    }
    fn set_constraint(&self, (table, name, _): &Constraint, action: &str) -> Result<()> {
        self.0.execute(
            &format!(
                "alter table {} {action} constraint {}",
                quoted(table),
                quoted(name)
            ),
            &[],
        )?;
        Ok(())
    }
    pub fn disable_foreign_key_constraints(&self) -> Result<()> {
        for key in self.constraints(true)? {
            self.set_constraint(&key, "disable")?;
        }
        Ok(())
    }
    pub fn enable_foreign_key_constraints(&self) -> Result<()> {
        for key in self.constraints(false)? {
            self.set_constraint(&key, "enable")?;
        }
        Ok(())
    }

    /// Restore only the constraints disabled here, including their validation mode.
    /// Writes and these DDL statements commit independently. Remove any orphan rows before returning.
    pub fn without_foreign_key_constraints<T>(
        &self,
        work: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let keys = self.constraints(true)?;
        let mut changed = vec![];
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            for key in &keys {
                self.set_constraint(key, "disable")?;
                changed.push(key);
            }
            work()
        }));
        let mut restored = Ok(());
        for key in changed.into_iter().rev() {
            let action = if key.2 {
                "enable validate"
            } else {
                "enable novalidate"
            };
            // Keep trying to restore every key even when one fails validation.
            let result = self.set_constraint(key, action);
            restored = restored.and(result);
        }
        match outcome {
            Ok(result) => restored.and(result),
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Permanently purge all application tables, their constraints, and user sequences.
    pub fn drop_all_tables(&self) -> Result<()> {
        self.check_owner()?;
        let tables = self.0.select::<String>(
            "select table_name from user_tables where secondary='N' and nested='NO'
              and dropped='NO' and (iot_type is null or iot_type='IOT')",
            &[],
        )?;
        for table in tables {
            let prefs = self.text_preferences(&table)?;
            self.0.execute(
                &format!("drop table {} cascade constraints purge", quoted(&table)),
                &[],
            )?;
            self.cleanup_spatial_name(None, &table, &[])?;
            self.release_preferences(prefs)?;
        }
        for name in self.0.select::<String>(
            "select sequence_name from user_sequences where substr(sequence_name,1,7) <> 'ISEQ$$_'",
            &[],
        )? {
            self.0
                .execute(&format!("drop sequence {}", quoted(&name)), &[])?;
        }
        Ok(())
    }
    pub fn drop_all_views(&self) -> Result<()> {
        self.check_owner()?;
        for name in self
            .0
            .select::<String>("select view_name from user_views", &[])?
        {
            self.0.execute(
                &format!("drop view {} cascade constraints", quoted(&name)),
                &[],
            )?;
        }
        Ok(())
    }
    pub fn drop_all_types(&self) -> Result<()> {
        self.check_owner()?;
        for name in self.0.select::<String>(
            "select object_name from user_objects where object_type='TYPE' and generated='N'",
            &[],
        )? {
            self.0
                .execute(&format!("drop type {} force", quoted(&name)), &[])?;
        }
        Ok(())
    }
}
