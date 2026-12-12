//! Oracle-specific parts of Laravel's query compiler.
use super::*;

impl Compiler<'_> {
    pub(super) fn oracle_like(
        &mut self,
        expr: &Expr,
        pattern: &Expr,
        escape: Escape,
        case: Case,
        negated: bool,
    ) -> Result<()> {
        for (index, operand) in [expr, pattern].into_iter().enumerate() {
            self.separator(index, if negated { " not like " } else { " like " });
            if case == Case::Insensitive {
                self.sql.push_str("lower(");
                self.expr(operand)?;
                self.sql.push(')');
            } else {
                self.expr(operand)?;
            }
        }
        if escape == Escape::Backslash {
            self.sql.push_str(" escape '\\'");
        }
        Ok(())
    }

    pub(super) fn oracle_function(&mut self, function: Function, expr: &Expr) -> Result<()> {
        match function {
            Function::Date => self.sql.push_str("trunc("),
            Function::Time => self.sql.push_str("to_char("),
            _ => {
                let _ = write!(self.sql, "extract({} from ", function.name());
            }
        }
        self.expr(expr)?;
        self.sql.push_str(match function {
            Function::Time => ", 'HH24:MI:SS')",
            _ => ")",
        });
        Ok(())
    }

    // SELECT ... UNION ALL ... FROM DUAL also works before Oracle 23ai, where
    // VALUES accepts a single row. Use the same source rows for MERGE.
    pub(super) fn oracle_rows(&mut self, names: &[&str], rows: &[Vec<&Expr>]) -> Result<()> {
        for (i, row) in rows.iter().enumerate() {
            self.separator(i, " union all ");
            self.sql.push_str("select ");
            for (j, expr) in row.iter().enumerate() {
                self.separator(j, ", ");
                self.expr(expr)?;
                self.sql.push_str(" as ");
                self.identifier(names[j]);
            }
            self.sql.push_str(" from dual");
        }
        Ok(())
    }

    pub(super) fn oracle_merge(
        &mut self,
        table: &Source,
        names: &[&str],
        rows: &[Vec<&Expr>],
        unique_by: &[Expr],
        updates: &Values,
    ) -> Result<()> {
        if unique_by.is_empty() || updates.0.is_empty() {
            return Err(crate::error::fail(
                "Oracle upsert needs keys and columns to update",
            ));
        }
        self.sql.push_str("merge into ");
        self.table("upsert", table, false)?;
        self.sql.push_str(" target using (");
        self.oracle_rows(names, rows)?;
        self.sql.push_str(") excluded on (");
        for (index, key) in unique_by.iter().enumerate() {
            let ExprKind::Column(column) = &key.0 else {
                return Err(crate::error::fail(
                    "Oracle upsert requires plain column names",
                ));
            };
            let key = assigned_name(column)?;
            self.separator(index, " and ");
            self.sql.push_str("target.");
            self.identifier(key);
            self.sql.push_str(" = excluded.");
            self.identifier(key);
        }
        self.sql.push_str(") when matched then update set ");
        self.assignments(updates)?;
        self.sql.push_str(" when not matched then insert (");
        for (index, column) in names.iter().enumerate() {
            self.separator(index, ", ");
            self.identifier(column);
        }
        self.sql.push_str(") values (");
        for (index, column) in names.iter().enumerate() {
            self.separator(index, ", ");
            self.sql.push_str("excluded.");
            self.identifier(column);
        }
        self.sql.push(')');
        Ok(())
    }
}
