use crate::{Error, Result};
use std::{fmt, path::PathBuf, str::FromStr};

/// Feature levels are selected by DB_SERVER_VERSION, as in Laravel OCI8.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    #[default]
    V11g,
    V12c,
    V12cR2,
    V19c,
    V21c,
    V23ai,
}

impl FromStr for Version {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim().to_ascii_lowercase();
        let major = s
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|n| n.parse::<u16>().ok());
        match major {
            Some(11) => Ok(Self::V11g),
            Some(12)
                if s.starts_with("12.2") || s.starts_with("12cr2") || s.starts_with("12c02") =>
            {
                Ok(Self::V12cR2)
            }
            Some(12) => Ok(Self::V12c),
            Some(13..=18) => Ok(Self::V12cR2),
            Some(19..=20) => Ok(Self::V19c),
            Some(21..=22) => Ok(Self::V21c),
            Some(23..) => Ok(Self::V23ai),
            _ => Err(Error::Config(
                "DB_SERVER_VERSION must be 11g or newer".into(),
            )),
        }
    }
}

pub(crate) fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Unquoted identifiers for PL/SQL names and ALTER SESSION parameters.
pub(crate) fn simple_name(name: &str) -> Result<&str> {
    if name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_$#".contains(c))
    {
        Ok(name)
    } else {
        Err(Error::Invalid("expected a simple Oracle identifier".into()))
    }
}

pub(crate) fn session_sql(vars: &[(String, String)]) -> Result<Option<String>> {
    if vars.is_empty() {
        return Ok(None);
    }
    let mut assignments = Vec::new();
    for (key, value) in vars {
        let option = simple_name(key)?.to_ascii_uppercase();
        let quoted = match option.as_str() {
            "CURRENT_SCHEMA" | "EDITION" => simple_name(value)?.to_owned(),
            _ => literal(value),
        };
        assignments.push(format!("{option}  = {quoted}"));
    }
    Ok(Some(format!("ALTER SESSION SET {}", assignments.join(" "))))
}

pub const DATE_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS";

/// Oracle connection and session settings. Explicit TNS takes precedence over host and service.
#[derive(Clone)]
pub struct OracleConfig {
    pub tns: String,
    pub host: String,
    pub port: u16,
    pub protocol: String,
    pub database: String,
    pub service_name: String,
    pub username: String,
    pub password: String,
    pub external_auth: bool,
    /// Fetch BLOBs as seekable streams instead of byte vectors.
    pub blob_as_stream: bool,
    /// Directory containing Oracle Client libraries, used on the first OCI initialization.
    pub client_lib_dir: Option<PathBuf>,
    pub charset: String,
    pub prefix: String,
    pub prefix_schema: String,
    pub schema: Option<String>,
    pub edition: Option<String>,
    pub server_version: Version,
    pub load_balance: String,
    pub connect_timeout: String,
    pub retry_count: String,
    pub retry_delay: String,
    pub transport_connect_timeout: String,
    pub expire_time: String,
    pub max_name_len: usize,
    pub skip_session_vars: bool,
    pub session_vars: Vec<(String, String)>,
    pub session: Vec<(String, String)>,
    /// Extra OCI error numbers to classify as a lost connection. Writes are never replayed.
    pub reconnect_errors: Vec<i32>,
}

impl fmt::Debug for OracleConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OracleConfig")
            .field("server_version", &self.server_version)
            .field("max_name_len", &self.max_name_len)
            .finish_non_exhaustive()
    }
}

impl Default for OracleConfig {
    fn default() -> Self {
        Self {
            tns: String::new(),
            host: String::new(),
            port: 1521,
            protocol: "TCP".into(),
            database: String::new(),
            service_name: String::new(),
            username: String::new(),
            password: String::new(),
            external_auth: false,
            blob_as_stream: false,
            client_lib_dir: None,
            charset: "AL32UTF8".into(),
            prefix: String::new(),
            prefix_schema: String::new(),
            schema: None,
            edition: Some("ora$base".into()),
            server_version: Version::V11g,
            load_balance: "yes".into(),
            connect_timeout: String::new(),
            retry_count: "3".into(),
            retry_delay: "1".into(),
            transport_connect_timeout: "60".into(),
            expire_time: "0".into(),
            max_name_len: 30,
            skip_session_vars: false,
            session_vars: Vec::new(),
            session: Vec::new(),
            reconnect_errors: Vec::new(),
        }
    }
}

impl OracleConfig {
    pub fn is_lost_connection(&self, error: &Error) -> bool {
        error.is_lost_connection()
            || error
                .code()
                .is_some_and(|code| self.reconnect_errors.contains(&code))
    }

    /// The configured date format. A later session override affects the open session only.
    pub fn date_format(&self) -> &str {
        self.session_vars
            .iter()
            .chain(&self.session)
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("NLS_DATE_FORMAT"))
            .map_or(DATE_FORMAT, |(_, value)| value.as_str())
    }

    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Read the host application's environment, including values loaded from its .env file.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let mut cfg = Self::default();
        macro_rules! read {
            ($($field:ident => $key:literal),* $(,)?) => {
                $(if let Some(value) = get($key) { cfg.$field = value; })*
            };
        }
        read!(
            tns => "DB_TNS", host => "DB_HOST", database => "DB_DATABASE",
            service_name => "DB_SERVICE_NAME", username => "DB_USERNAME", password => "DB_PASSWORD",
            charset => "DB_CHARSET", prefix => "DB_PREFIX", prefix_schema => "DB_SCHEMA_PREFIX",
            load_balance => "DB_LOAD_BALANCE", connect_timeout => "DB_CONNECT_TIMEOUT",
            retry_count => "DB_RETRY_COUNT", retry_delay => "DB_RETRY_DELAY",
            transport_connect_timeout => "DB_TRANSPORT_CONNECT_TIMEOUT", expire_time => "DB_EXPIRE_TIME",
        );
        cfg.client_lib_dir = get("OCI_LIB_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
        if let Some(value) = get("DB_EDITION") {
            cfg.edition = (!value.is_empty()).then_some(value);
        }
        if let Some(value) = get("DB_BLOB_AS_STREAM") {
            cfg.blob_as_stream = match value.trim().to_ascii_lowercase().as_str() {
                "1" | "true" => true,
                "0" | "false" | "" => false,
                _ => return Err(Error::Config("DB_BLOB_AS_STREAM must be a boolean".into())),
            };
        }
        if let Some(value) = get("DB_SERVER_VERSION") {
            cfg.server_version = value.parse()?;
        }
        if let Some(value) = get("DB_PORT") {
            cfg.port = value
                .parse()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| Error::Config("invalid DB_PORT".into()))?;
        }
        if let Some(value) = get("ORA_MAX_NAME_LEN") {
            cfg.max_name_len = value
                .parse()
                .ok()
                .filter(|n| (1..=128).contains(n))
                .ok_or_else(|| Error::Config("ORA_MAX_NAME_LEN must be 1 to 128".into()))?;
        }
        Ok(cfg)
    }

    /// Generate the connect descriptor. Oracle accepts explicit TNS aliases and Easy Connect strings too.
    pub fn descriptor(&self) -> Result<String> {
        if !self.tns.trim().is_empty() {
            return Ok(self.tns.clone());
        }
        let safe = |part: &str| !part.trim().is_empty() && !part.contains(['(', ')', '=', '\0']);
        let (key, service, setting) = if !self.service_name.trim().is_empty() {
            (
                "SERVICE_NAME",
                self.service_name.as_str(),
                "DB_SERVICE_NAME",
            )
        } else if !self.database.trim().is_empty() {
            ("SID", self.database.as_str(), "DB_DATABASE")
        } else {
            return Err(Error::Config(
                "set DB_HOST with DB_SERVICE_NAME or DB_DATABASE (SID), or set DB_TNS".into(),
            ));
        };
        if !safe(service) {
            return Err(Error::Config(format!("invalid {setting}")));
        }
        if !safe(&self.protocol) {
            return Err(Error::Config("invalid Oracle Net protocol".into()));
        }
        if !safe(&self.load_balance) {
            return Err(Error::Config("invalid DB_LOAD_BALANCE".into()));
        }
        if self.port == 0 {
            return Err(Error::Config("invalid DB_PORT".into()));
        }
        let mut addresses = String::new();
        for host in self.host.split(',').map(str::trim) {
            if !safe(host) {
                return Err(Error::Config("expected DB_HOST or DB_TNS".into()));
            }
            addresses.push_str(&format!(
                "(ADDRESS = (PROTOCOL = {})(HOST = {host})(PORT = {}))",
                self.protocol, self.port
            ));
        }
        let mut opts = String::new();
        for (name, value, min) in [
            ("CONNECT_TIMEOUT", &self.connect_timeout, Version::V11g),
            ("RETRY_COUNT", &self.retry_count, Version::V12c),
            ("RETRY_DELAY", &self.retry_delay, Version::V12c),
            (
                "TRANSPORT_CONNECT_TIMEOUT",
                &self.transport_connect_timeout,
                Version::V12c,
            ),
            ("EXPIRE_TIME", &self.expire_time, Version::V19c),
        ] {
            let value = value.trim();
            if self.server_version >= min && !matches!(value, "" | "0") {
                if !safe(value) {
                    return Err(Error::Config(format!("invalid {name}")));
                }
                opts.push_str(&format!(" ({name} = {value})"));
            }
        }
        let service = format!("({key} = {service})");
        if self.host.contains(',') {
            Ok(format!(
                "(DESCRIPTION = {addresses} (LOAD_BALANCE = {}) (FAILOVER = on){opts} (CONNECT_DATA = (SERVER = DEDICATED) {service}))",
                self.load_balance
            ))
        } else {
            Ok(format!(
                "(DESCRIPTION = {addresses}{opts} (CONNECT_DATA ={service}))"
            ))
        }
    }

    /// Apply defaults, sessionVars, schema, session overrides and finally edition.
    pub fn session_sql(&self) -> Result<Option<String>> {
        if self.skip_session_vars {
            return Ok(None);
        }
        let mut vars: Vec<(String, String)> = [
            ("NLS_TIME_FORMAT", "HH24:MI:SS"),
            ("NLS_DATE_FORMAT", DATE_FORMAT),
            ("NLS_TIMESTAMP_FORMAT", DATE_FORMAT),
            ("NLS_TIMESTAMP_TZ_FORMAT", "YYYY-MM-DD HH24:MI:SS TZH:TZM"),
            ("NLS_NUMERIC_CHARACTERS", ".,"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let mut set = |key: &str, value: &str| {
            if let Some((_, old)) = vars.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
                *old = value.to_owned();
            } else {
                vars.push((key.to_owned(), value.to_owned()));
            }
        };
        for (k, v) in &self.session_vars {
            set(k, v);
        }
        if let Some(schema) = &self.schema {
            set("CURRENT_SCHEMA", schema);
        }
        for (k, v) in &self.session {
            set(k, v);
        }
        if let Some(edition) = &self.edition {
            set("EDITION", edition);
        }
        session_sql(&vars)
    }
}
