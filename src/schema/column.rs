use crate::{Error, OracleConfig, Result, Version, config::literal, query::ident};

/// Oracle storage types used by migrations. Raw and virtual expressions must be trusted SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Id,
    Integer,
    BigInteger,
    MediumInteger,
    SmallInteger,
    TinyInteger,
    Year,
    Float(u8),
    Decimal(u8, u8),
    Boolean,
    Char(u16),
    String(u16),
    Nvarchar2(u16),
    Text,
    Binary,
    Date,
    DateTime,
    Time,
    Timestamp(Option<u8>),
    TimestampTz(Option<u8>),
    Uuid,
    Ulid,
    IpAddress,
    MacAddress,
    Json,
    /// SRID zero denotes an unreferenced Cartesian coordinate system.
    Geometry(u32),
    /// None accepts vectors of different dimensions.
    Vector(Option<u16>),
    Enum(Vec<String>),
    Raw(String),
}

impl Type {
    fn sql(&self, version: Version) -> Result<String> {
        let data_type = match self {
            Self::Id | Self::BigInteger => "number(19,0)",
            Self::Integer | Self::Year => "number(10,0)",
            Self::TinyInteger => "number(3,0)",
            Self::SmallInteger => "number(5,0)",
            Self::MediumInteger => "number(7,0)",
            Self::Decimal(precision, scale) if (1..=38).contains(precision) => {
                return Ok(format!("number({precision}, {scale})"));
            }
            Self::Float(p) if (1..=126).contains(p) => return Ok(format!("float({p})")),
            Self::Boolean => "char(1)",
            Self::Char(n) if *n > 0 => return Ok(format!("char({n})")),
            Self::String(n) if *n > 0 => return Ok(format!("varchar2({n})")),
            Self::Nvarchar2(n) if *n > 0 => return Ok(format!("nvarchar2({n})")),
            Self::Text => "clob",
            Self::Binary => "blob",
            Self::Geometry(_) => "mdsys.sdo_geometry",
            Self::Vector(_) if version < Version::V23ai => {
                return Err(Error::Unsupported(
                    "Vector columns require Oracle 23ai or newer.",
                ));
            }
            Self::Vector(None) => "vector",
            Self::Vector(Some(n)) if *n > 0 => return Ok(format!("vector({n})")),
            Self::Date | Self::DateTime | Self::Time => "date",
            Self::Timestamp(p) | Self::TimestampTz(p) if p.is_none_or(|p| p <= 9) => {
                let precision = p.map(|n| format!("({n})")).unwrap_or_default();
                let tz = if matches!(self, Self::TimestampTz(_)) {
                    " with time zone"
                } else {
                    ""
                };
                return Ok(format!("timestamp{precision}{tz}"));
            }
            Self::Uuid => "char(36)",
            Self::Ulid => "char(26)",
            Self::IpAddress => "varchar(45)",
            Self::MacAddress => "varchar(17)",
            Self::Json if version >= Version::V21c => "json",
            Self::Json => "clob",
            Self::Enum(items) if !items.is_empty() => "varchar2(255)",
            Self::Raw(sql) if !sql.is_empty() => sql,
            _ => {
                return Err(Error::Invalid(
                    "invalid Oracle column size, precision or definition".into(),
                ));
            }
        };
        Ok(data_type.into())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Identity {
    Always,
    ByDefault,
    OnNull,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub kind: Type,
    pub(super) start: Option<i64>,
    pub(super) step: Option<i64>,
    pub(super) increment: bool,
    pub(super) nocache: bool,
    pub(super) comment: Option<String>,
    nullable: bool,
    default: Option<String>,
    virtual_as: Option<String>,
    collation: Option<String>,
    pub(super) invisible: Option<bool>,
    identity: Option<Identity>,
}

impl Column {
    pub fn new(name: &str, kind: Type) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            start: None,
            step: None,
            increment: false,
            nocache: false,
            comment: None,
            nullable: false,
            default: None,
            virtual_as: None,
            collation: None,
            invisible: None,
            identity: None,
        }
    }
    pub fn nullable(&mut self) -> &mut Self {
        self.nullable = true;
        self
    }
    pub fn nocache(&mut self) -> &mut Self {
        self.nocache = true;
        self
    }
    pub fn starting_value(&mut self, n: i64) -> &mut Self {
        self.start = Some(n);
        self
    }
    /// Set the increment for an identity column or its legacy sequence.
    pub fn increment_by(&mut self, step: i64) -> &mut Self {
        self.step = Some(step);
        self
    }
    pub fn generated_as(&mut self, identity: Identity) -> &mut Self {
        self.identity = Some(identity);
        self
    }
    pub fn auto_increment(&mut self) -> &mut Self {
        self.increment = true;
        self
    }
    pub fn default_value(&mut self, value: impl ToString) -> &mut Self {
        self.default = Some(literal(&value.to_string()));
        self
    }
    pub fn use_current(&mut self) -> &mut Self {
        self.default = Some(
            match self.kind {
                Type::Year => "EXTRACT(YEAR FROM CURRENT_DATE)",
                Type::Date | Type::Time => "CURRENT_DATE",
                _ => "CURRENT_TIMESTAMP",
            }
            .into(),
        );
        self
    }
    /// Supply a SQL expression from migration code.
    pub fn virtual_as(&mut self, expression: &str) -> &mut Self {
        self.virtual_as = Some(expression.into());
        self
    }
    pub fn comment(&mut self, comment: &str) -> &mut Self {
        self.comment = Some(comment.into());
        self
    }
    pub fn collate(&mut self, collation: &str) -> &mut Self {
        self.collation = Some(collation.into());
        self
    }
    pub fn invisible(&mut self) -> &mut Self {
        self.invisible = Some(true);
        self
    }
    /// Restore an invisible column to wildcard projections when changing it.
    pub fn visible(&mut self) -> &mut Self {
        self.invisible = Some(false);
        self
    }
    fn identity_mode(&self, version: Version) -> Option<Identity> {
        self.identity.or_else(|| {
            (self.kind == Type::Id && version >= Version::V12c).then_some(Identity::OnNull)
        })
    }
    pub(super) fn needs_sequence(&self, version: Version) -> bool {
        self.identity_mode(version).is_none() && (self.increment || self.kind == Type::Id)
    }
    pub(super) fn sql(&self, config: &OracleConfig, changing: Option<bool>) -> Result<String> {
        let version = config.server_version;
        let name = ident(&self.name);
        let mut sql = format!("{name} {}", self.kind.sql(version)?);
        if let Some(collation) = &self.collation {
            if version < Version::V12cR2 {
                return Err(Error::Unsupported(
                    "Column collation requires Oracle 12cR2 or newer.",
                ));
            }
            sql.push_str(&format!(" collate {}", ident(collation)));
        }
        if version < Version::V12c
            && (self.invisible == Some(true) || (changing.is_some() && self.invisible.is_some()))
        {
            return Err(Error::Unsupported(
                "Invisible columns require Oracle 12c or newer.",
            ));
        }
        if self.invisible == Some(true) && changing.is_none() {
            sql.push_str(" invisible");
        }
        if let Some(expr) = &self.virtual_as {
            if changing.is_some() {
                return Err(Error::Unsupported(
                    "This database driver does not support modifying generated columns.",
                ));
            }
            sql.push_str(&format!(" generated always as ({expr}) virtual"));
        }
        let identity = self.identity_mode(version);
        if self.step == Some(0)
            || (self.step.is_some() && identity.is_none() && !self.needs_sequence(version))
        {
            return Err(Error::Invalid(
                "increment_by requires an auto-increment column and a nonzero step".into(),
            ));
        }
        if let Some(mode) = identity {
            if version < Version::V12c {
                return Err(Error::Unsupported(
                    "Identity columns require Oracle 12c or newer.",
                ));
            }
            let mode = match mode {
                Identity::Always => "always",
                Identity::ByDefault => "by default",
                Identity::OnNull => "by default on null",
            };
            sql.push_str(&format!(" generated {mode} as identity"));
            let mut options = Vec::new();
            if let Some(step) = self.step {
                options.push(format!("increment by {step}"));
            }
            if let Some(start) = self.start {
                options.push(format!("start with {start}"));
            }
            if self.nocache {
                options.push("nocache".into());
            }
            if !options.is_empty() {
                sql.push_str(&format!(" ({})", options.join(" ")));
            }
        } else {
            if let Some(default) = &self.default {
                sql.push_str(&format!(" default {default}"));
            }
            if changing != Some(self.nullable) {
                sql.push_str(if self.nullable { " null" } else { " not null" });
            }
        }
        if let Type::Enum(items) = &self.kind {
            let items = items
                .iter()
                .map(|item| literal(item))
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" check ({name} in ({items}))"));
        }
        if self.kind == Type::Json && (Version::V12c..Version::V21c).contains(&version) {
            sql.push_str(&format!(" check ({name} is json)"));
        }
        Ok(sql)
    }
}
