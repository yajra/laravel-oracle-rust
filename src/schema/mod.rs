//! Oracle migration SQL, metadata, sequences and triggers.
mod column;
#[cfg(feature = "oci")]
mod inspection;
#[cfg(feature = "oci")]
mod live;
#[cfg(feature = "oci")]
mod maintenance;
mod spatial;
#[cfg(feature = "oci")]
pub use inspection::{ColumnInfo, ForeignKeyInfo, Generation, IndexInfo};
#[cfg(feature = "oci")]
mod state;
#[cfg(feature = "oci")]
mod text;
use crate::{Error, OracleConfig, Result, Version, config::literal, query::ident};
pub use column::{Column, Identity, Type};
#[cfg(feature = "oci")]
pub use live::{Schema, Sequence};

#[derive(Clone, Copy, Debug)]
pub enum OnDelete {
    Cascade,
    SetNull,
    Restrict,
    NoAction,
}

#[derive(Debug, Clone)]
enum Kind {
    Index,
    Unique,
    Primary,
    Foreign(String, Vec<String>),
    FullText,
    Spatial,
    Vector,
}

#[derive(Debug, Clone)]
pub struct Key {
    columns: Vec<String>,
    name: Option<String>,
    kind: Kind,
    on_delete: Option<OnDelete>,
    deferrable: Option<bool>,
    initially_immediate: Option<bool>,
    not_valid: bool,
    online: bool,
}

impl Key {
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = Some(name.into());
        self
    }
    pub fn on_delete(&mut self, action: OnDelete) -> &mut Self {
        self.on_delete = Some(action);
        self
    }
    pub fn deferrable(&mut self, value: bool) -> &mut Self {
        self.deferrable = Some(value);
        self
    }
    pub fn initially_immediate(&mut self, value: bool) -> &mut Self {
        self.initially_immediate = Some(value);
        self
    }
    pub fn not_valid(&mut self) -> &mut Self {
        self.not_valid = true;
        self
    }
    pub fn online(&mut self) -> &mut Self {
        self.online = true;
        self
    }
    fn modifiers(&self) -> String {
        let mut sql = String::new();
        if let Some(deferred) = self.deferrable {
            sql.push_str(if deferred {
                " deferrable"
            } else {
                " not deferrable"
            });
        }
        if let Some(immediate) = self.initially_immediate {
            sql.push_str(if immediate {
                " initially immediate"
            } else {
                " initially deferred"
            });
        }
        if self.not_valid {
            sql.push_str(" enable novalidate");
        }
        sql
    }
}

#[derive(Default, Debug, Clone)]
pub struct Blueprint {
    name: String,
    columns: Vec<Column>,
    keys: Vec<Key>,
    temporary: bool,
    comment: Option<String>,
}

impl Blueprint {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
    pub fn temporary(&mut self) {
        self.temporary = true;
    }
    pub fn comment(&mut self, text: &str) {
        self.comment = Some(text.into());
    }
    pub fn column(&mut self, name: &str, kind: Type) -> &mut Column {
        self.columns.push(Column::new(name, kind));
        self.columns.last_mut().unwrap()
    }
    pub fn id(&mut self) -> &mut Column {
        self.column("id", Type::Id)
    }
    pub fn string(&mut self, name: &str, size: u16) -> &mut Column {
        self.column(name, Type::String(size))
    }
    pub fn integer(&mut self, name: &str) -> &mut Column {
        self.column(name, Type::Integer)
    }
    pub fn text(&mut self, name: &str) -> &mut Column {
        self.column(name, Type::Text)
    }
    pub fn binary(&mut self, name: &str) -> &mut Column {
        self.column(name, Type::Binary)
    }
    pub fn json(&mut self, name: &str) -> &mut Column {
        self.column(name, Type::Json)
    }
    pub fn geometry(&mut self, name: &str, srid: u32) -> &mut Column {
        self.column(name, Type::Geometry(srid))
    }
    pub fn geography(&mut self, name: &str) -> &mut Column {
        self.geometry(name, 4326)
    }
    pub fn vector(&mut self, name: &str, dimensions: Option<u16>) -> &mut Column {
        self.column(name, Type::Vector(dimensions))
    }
    pub fn timestamps(&mut self) {
        self.column("created_at", Type::Timestamp(Some(0)))
            .nullable();
        self.column("updated_at", Type::Timestamp(Some(0)))
            .nullable();
    }
    fn key(&mut self, kind: Kind, columns: &[&str]) -> &mut Key {
        self.keys.push(Key {
            columns: columns.iter().map(|s| s.to_string()).collect(),
            name: None,
            kind,
            on_delete: None,
            deferrable: None,
            initially_immediate: None,
            not_valid: false,
            online: false,
        });
        self.keys.last_mut().unwrap()
    }
    pub fn primary(&mut self, cols: &[&str]) -> &mut Key {
        self.key(Kind::Primary, cols)
    }
    pub fn index(&mut self, cols: &[&str]) -> &mut Key {
        self.key(Kind::Index, cols)
    }
    pub fn unique(&mut self, cols: &[&str]) -> &mut Key {
        self.key(Kind::Unique, cols)
    }
    pub fn full_text(&mut self, cols: &[&str]) -> &mut Key {
        self.key(Kind::FullText, cols)
    }
    pub fn spatial_index(&mut self, column: &str) -> &mut Key {
        self.key(Kind::Spatial, &[column])
    }
    pub fn vector_index(&mut self, column: &str) -> &mut Key {
        self.key(Kind::Vector, &[column])
    }
    pub fn foreign(&mut self, cols: &[&str], table: &str, refs: &[&str]) -> &mut Key {
        self.key(
            Kind::Foreign(table.into(), refs.iter().map(|s| s.to_string()).collect()),
            cols,
        )
    }

    pub fn to_sql(&self, config: &OracleConfig) -> Result<Vec<String>> {
        self.statements(config, false)
    }

    /// Compile additions to an existing table, including keys and comments.
    pub fn alter_sql(&self, config: &OracleConfig) -> Result<Vec<String>> {
        self.statements(config, true)
    }

    fn statements(&self, config: &OracleConfig, alter: bool) -> Result<Vec<String>> {
        let table = config.table_name(&self.name)?;
        if alter && self.temporary {
            return Err(Error::Invalid(
                "temporary can only be set at creation".into(),
            ));
        }
        if !alter && self.columns.is_empty() {
            return Err(Error::Invalid("a table needs at least one column".into()));
        }
        let mut definitions = vec![];
        let mut after = vec![];
        let mut primary = None;
        let mut legacy = None;
        let mut keys = self.keys.clone();
        let mut seen = std::collections::BTreeSet::new();
        for column in &self.columns {
            if column.name.is_empty()
                || column.name.contains('\0')
                || !seen.insert(ident(&column.name))
            {
                return Err(Error::Invalid("invalid or duplicate column name".into()));
            }
            definitions.push(column.sql(config, None)?);
            if let Type::Geometry(srid) = column.kind
                && !keys.iter().any(|key| {
                    matches!(key.kind, Kind::Spatial)
                        && key.columns[0].eq_ignore_ascii_case(&column.name)
                })
            {
                after.push(spatial::register(
                    config,
                    &self.name,
                    &column.name,
                    Some(srid),
                    None,
                )?);
            }
            if let Some(comment) = &column.comment {
                after.push(format!(
                    "comment on column {table}.{} is {}",
                    ident(&column.name),
                    literal(comment)
                ));
            }
            if column.kind == Type::Id || column.increment {
                let mut key = Blueprint::default();
                keys.push(key.primary(&[&column.name]).clone());
            }
            if column.needs_sequence(config.server_version) && legacy.replace(column).is_some() {
                return Err(Error::Invalid(
                    "only one auto-increment column is supported".into(),
                ));
            }
        }
        for key in keys {
            if key.columns.is_empty() {
                return Err(Error::Invalid("a key needs at least one column".into()));
            }
            let suffix = match &key.kind {
                Kind::Primary => "pk",
                Kind::Foreign(..) => "fk",
                Kind::Unique => "uk",
                Kind::Index => "index",
                Kind::FullText => "fulltext",
                Kind::Spatial => "spatialindex",
                Kind::Vector => "vectorindex",
            };
            let raw_name = match &key.name {
                Some(n) => n.to_owned(),
                None => config.index_name(&self.name, &key.columns, suffix)?,
            };
            let name = ident(&raw_name);
            let cols = column_list(&key.columns);
            let modifiers = key.modifiers();
            match &key.kind {
                Kind::Primary => {
                    if primary.is_some() {
                        return Err(Error::Invalid("more than one primary key".into()));
                    }
                    primary = Some(format!(
                        "constraint {name} primary key ( {cols} ){modifiers}"
                    ));
                }
                Kind::Unique => {
                    let online = if key.online {
                        let unique = if key.deferrable == Some(true) {
                            ""
                        } else {
                            "unique "
                        };
                        format!(
                            " using index (create {unique}index {name} on {table} ( {cols} ) online)"
                        )
                    } else {
                        String::new()
                    };
                    after.push(format!("alter table {table} add constraint {name} unique ( {cols} ){modifiers}{online}"));
                }
                Kind::Index => {
                    let online = if key.online { " online" } else { "" };
                    after.push(format!("create index {name} on {table} ( {cols} ){online}"));
                }
                Kind::Foreign(other, refs) => {
                    if refs.len() != key.columns.len() {
                        return Err(Error::Invalid("foreign key column count mismatch".into()));
                    }
                    let target = config.table_name(other)?;
                    let refs = column_list(refs);
                    let delete = match key.on_delete {
                        None | Some(OnDelete::Restrict | OnDelete::NoAction) => "",
                        Some(OnDelete::Cascade) => " on delete cascade",
                        Some(OnDelete::SetNull) => " on delete set null",
                    };
                    definitions.push(format!("constraint {name} foreign key ( {cols} ) references {target} ( {refs} ){delete}{modifiers}"));
                }
                Kind::Spatial => {
                    let column = &key.columns[0];
                    let srid = self.columns.iter().find_map(|c| match c.kind {
                        Type::Geometry(srid) if c.name.eq_ignore_ascii_case(column) => Some(srid),
                        _ => None,
                    });
                    let index_type = if config.server_version >= Version::V12cR2 {
                        "mdsys.spatial_index_v2"
                    } else {
                        "mdsys.spatial_index"
                    };
                    let ddl = format!(
                        "create index {name} on {table} ({cols}) indextype is {index_type}"
                    );
                    after.push(spatial::register(
                        config,
                        &self.name,
                        column,
                        srid,
                        Some(&ddl),
                    )?);
                }
                Kind::Vector => {
                    if config.server_version < Version::V23ai {
                        return Err(Error::Unsupported(
                            "Vector indexes require Oracle 23ai or newer.",
                        ));
                    }
                    after.push(format!("create vector index {name} on {table} ( {cols} ) organization neighbor partitions distance cosine"));
                }
                Kind::FullText => {
                    let multi = key.columns.len() > 1;
                    let mut options = String::new();
                    if multi {
                        let preference = preference_name(&raw_name)?;
                        after.push(format!("begin ctx_ddl.create_preference({0}, 'MULTI_COLUMN_DATASTORE'); ctx_ddl.set_attribute({0}, 'COLUMNS', {1}); end;", literal(&preference),literal(&cols)));
                        options = format!("datastore {preference} ");
                    }
                    for (i, column) in key.columns.iter().enumerate() {
                        let idx = if multi {
                            ident(&format!("{raw_name}_{i}"))
                        } else {
                            name.clone()
                        };
                        after.push(format!("create index {idx} on {table} ({}) indextype is ctxsys.context parameters ('{options}sync(on commit)')",ident(column)));
                    }
                }
            }
        }
        definitions.extend(primary);
        let (kind, tail) = if self.temporary {
            ("global temporary ", " on commit preserve rows")
        } else {
            ("", "")
        };
        let mut statements = vec![];
        if !definitions.is_empty() {
            let definitions = definitions.join(", ");
            statements.push(if alter {
                format!("alter table {table} add ( {definitions} )")
            } else {
                format!("create {kind}table {table} ( {definitions} ){tail}")
            });
        }
        statements.extend(after);
        if let Some(comment) = &self.comment {
            statements.push(format!("comment on table {table} is {}", literal(comment)));
        }
        if let Some(column) = legacy {
            let seq = config.auto_name(&self.name, &column.name, "seq")?;
            let trigger = config.auto_name(&self.name, &column.name, "trg")?;
            statements.push(
                SequenceOptions {
                    start: column.start.unwrap_or(1),
                    increment: column.step.unwrap_or(1),
                    nocache: column.nocache,
                    ..Default::default()
                }
                .create_sql(&seq)?,
            );
            statements.push(trigger_sql(&table, &column.name, &trigger, &seq));
        }
        Ok(statements)
    }
}

// Oracle Text limits preference names to 30 bytes even with long identifiers enabled.
// Hash the dictionary spelling so discovery after a restart yields the same name.
fn preference_name(index: &str) -> Result<String> {
    crate::config::simple_name(index)?;
    Ok(if index.len() + "_preference".len() <= 30 {
        format!("{index}_preference")
    } else {
        let hash = crc32fast::hash(index.to_ascii_uppercase().as_bytes());
        format!("{}_{hash:08x}_preference", &index[..10])
    })
}

fn column_list(columns: &[String]) -> String {
    columns
        .iter()
        .map(|s| ident(s))
        .collect::<Vec<_>>()
        .join(", ")
}

fn trigger_sql(table: &str, column: &str, trigger: &str, sequence: &str) -> String {
    let col = ident(column);
    format!(
        "create trigger {trigger} before insert on {table} for each row begin if :new.{col} is null then select {sequence}.nextval into :new.{col} from dual; end if; end;"
    )
}

#[derive(Clone, Copy, Debug)]
pub struct SequenceOptions {
    pub start: i64,
    pub min: i64,
    pub max: Option<i64>,
    pub increment: i64,
    pub nocache: bool,
}
impl Default for SequenceOptions {
    fn default() -> Self {
        Self {
            start: 1,
            min: 1,
            max: None,
            increment: 1,
            nocache: false,
        }
    }
}
impl SequenceOptions {
    fn create_sql(self, name: &str) -> Result<String> {
        if self.start < self.min || self.increment == 0 || self.max.is_some_and(|n| self.start > n)
        {
            return Err(Error::Invalid(
                "invalid sequence bounds or increment".into(),
            ));
        }
        let max = self
            .max
            .map(|n| format!(" maxvalue {n}"))
            .unwrap_or_default();
        let cache = if self.nocache { " nocache" } else { "" };
        Ok(format!(
            "create sequence {name} minvalue {}{max} start with {} increment by {}{cache}",
            self.min, self.start, self.increment
        ))
    }
}

impl OracleConfig {
    pub fn index_name(&self, table: &str, columns: &[String], suffix: &str) -> Result<String> {
        let name = format!("{}{}_{}_{}", self.prefix, table, columns.join("_"), suffix)
            .replace(['-', '.', ' '], "_")
            .to_lowercase();
        let mut parts = name.split('_').map(String::from).collect::<Vec<_>>();
        while parts.join("_").len() > self.max_name_len {
            let mut changed = false;
            for part in &mut parts {
                if part.chars().count() > 2 {
                    part.pop();
                    changed = true;
                }
            }
            if !changed {
                return Err(Error::Invalid(
                    "cannot shorten index name. Supply a shorter explicit name".into(),
                ));
            }
        }
        Ok(parts.join("_"))
    }
    pub(super) fn auto_name(&self, table: &str, column: &str, suffix: &str) -> Result<String> {
        let (owner, table) = self.qualified_name(table)?;
        let raw_name = format!("{table}_{column}_{suffix}");
        let mut len = self.max_name_len.min(raw_name.len());
        while !raw_name.is_char_boundary(len) {
            len -= 1;
        }
        if len == 0 {
            return Err(Error::Invalid("invalid name length".into()));
        }
        Ok(format!(
            "{}{}",
            owner.map(|o| format!("{}.", ident(&o))).unwrap_or_default(),
            ident(&raw_name[..len])
        ))
    }
    pub fn drop_if_exists_sql(&self, table: &str) -> Result<String> {
        let name = self.table_name(table)?;
        if self.server_version >= Version::V23ai {
            Ok(format!("drop table if exists {name}"))
        } else {
            let sql = literal(&format!("drop table {name}"));
            Ok(format!(
                "begin execute immediate {sql}; exception when others then if sqlcode not in (-942, -972) then raise; end if; end;"
            ))
        }
    }
}
