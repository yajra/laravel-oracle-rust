//! Register on the DDL session, whose CURRENT_SCHEMA may differ from the login.
use crate::{OracleConfig, Result, config::literal};

pub(super) fn register(
    config: &OracleConfig,
    table: &str,
    column: &str,
    new_srid: Option<u32>,
    index: Option<&str>,
) -> Result<String> {
    let (owner, table) = config.qualified_name(table)?;
    let owner = owner.map_or_else(
        || "sys_context('USERENV','CURRENT_SCHEMA')".to_owned(),
        |owner| literal(&owner.to_uppercase()),
    );
    let table = literal(&table.to_uppercase());
    let column = literal(&column.to_uppercase());
    let filter = format!("table_name = {table} and column_name = {column}");
    let (srid, probe) = match new_srid {
        Some(n) if n > 0 => (
            n.to_string(),
            format!(
                "select count(*) into geodetic from mdsys.cs_srs where srid = {n} and wktext like 'GEOGCS%';"
            ),
        ),
        _ => ("null".into(), String::new()),
    };
    // A later index must retain the original SRID, tolerance and any custom bounds.
    let (delete, guard) = if new_srid.is_some() {
        (
            format!("delete from mdsys.user_sdo_geom_metadata where {filter};"),
            String::new(),
        )
    } else {
        (
            String::new(),
            format!("where not exists (select 1 from mdsys.user_sdo_geom_metadata where {filter})"),
        )
    };
    let (create, foreign) = match index {
        Some(ddl) => (
            format!("execute immediate {};", literal(ddl)),
            "raise_application_error(-20001, 'Create spatial indexes as the table owner');",
        ),
        None => (String::new(), "null;"),
    };
    Ok(format!("declare geodetic number := 0;
        begin
          if {owner} = user then
            {probe}
            {delete}
            insert into mdsys.user_sdo_geom_metadata (table_name, column_name, diminfo, srid)
            select {table}, {column},
              case when geodetic > 0
                then mdsys.sdo_dim_array(mdsys.sdo_dim_element('LONG', -180, 180, 0.05), mdsys.sdo_dim_element('LAT', -90, 90, 0.05))
                else mdsys.sdo_dim_array(mdsys.sdo_dim_element('X', -1000000000, 1000000000, 0.005), mdsys.sdo_dim_element('Y', -1000000000, 1000000000, 0.005))
              end, {srid} from dual {guard};
            {create}
          else
            {foreign}
          end if;
        end;"))
}

#[cfg(feature = "oci")]
impl super::Schema<'_> {
    pub(super) fn cleanup_spatial(&self, table: &str, columns: &[&str]) -> Result<()> {
        let (owner, table) = self.0.config().qualified_name(table)?;
        self.cleanup_spatial_name(owner, &table.to_uppercase(), columns)
    }

    // Only after successful DDL. A different CURRENT_SCHEMA does not confer
    // ownership of that schema's metadata, even if the table can be dropped.
    pub(super) fn cleanup_spatial_name(
        &self,
        owner: Option<String>,
        table: &str,
        columns: &[&str],
    ) -> Result<()> {
        let mut sql = String::from("delete from mdsys.user_sdo_geom_metadata
            where user = coalesce(upper(:1), sys_context('USERENV','CURRENT_SCHEMA')) and table_name = :2");
        let mut binds = vec![owner.into(), table.into()];
        if !columns.is_empty() {
            let names = columns
                .iter()
                .map(|column| {
                    binds.push(column.to_uppercase().into());
                    format!(":{}", binds.len())
                })
                .collect::<Vec<_>>();
            sql.push_str(&format!(" and column_name in ({})", names.join(", ")));
        }
        match self.0.execute(&sql, &binds) {
            // Spatial is an optional component.
            Err(error) if error.code() == Some(942) => Ok(()),
            result => result.map(|_| ()),
        }
    }
}
