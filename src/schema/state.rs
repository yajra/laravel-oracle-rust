//! Schema-only exports using Oracle's original exp and imp tools, as in OracleSchemaState.
use crate::{Error, OracleConfig, Result, config::simple_name};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

impl OracleConfig {
    /// Export the connected owner's schema without row data. The destination must be new.
    pub fn dump_schema(&self, path: impl AsRef<Path>) -> Result<()> {
        let owner = simple_name(&self.username)?;
        self.export(path.as_ref(), format!("OWNER={owner}"))
    }

    /// Export specific tables, using logical names with the configured table prefix.
    pub fn dump_tables(&self, path: impl AsRef<Path>, tables: &[&str]) -> Result<()> {
        if tables.is_empty() {
            return Err(Error::Invalid("specify at least one table".into()));
        }
        let mut names = vec![];
        for table in tables {
            let name = format!("{}{table}", self.prefix);
            names.push(simple_name(&name)?.to_uppercase());
        }
        self.export(path.as_ref(), format!("TABLES={}", names.join(",")))
    }

    fn export(&self, path: &Path, scope: String) -> Result<()> {
        let mut cmd = self.utility("exp", path)?;
        cmd.arg(scope).arg("ROWS=N");
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path)
            .map_err(|e| Error::Utility(format!("cannot create export file: {e}")))?;
        let result = self.run_utility("exp", cmd);
        if result.is_err() {
            // Only the file we just created can be removed on failure.
            let _ = fs::remove_file(path);
        }
        result
    }

    /// Import a trusted export file into the same owner. Oracle DDL commits implicitly.
    pub fn load_schema(&self, path: impl AsRef<Path>) -> Result<()> {
        let owner = simple_name(&self.username)?;
        let mut cmd = self.utility("imp", path.as_ref())?;
        cmd.arg(format!("FROMUSER={owner}"))
            .arg(format!("TOUSER={owner}"));
        self.run_utility("imp", cmd)
    }

    fn utility(&self, name: &'static str, path: &Path) -> Result<Command> {
        let owner = simple_name(&self.username)?;
        let host = self.host.split(',').next().unwrap_or_default().trim();
        let valid = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "_-.$#".contains(ch))
        };
        if self.external_auth
            || self.password.is_empty()
            || self.password.contains(['\n', '\r', '\0'])
            || !valid(host)
            || !valid(&self.service_name)
            || self.port == 0
        {
            return Err(Error::Config(
                "exp and imp require a host, port, service name and password authentication".into(),
            ));
        }
        let file = path
            .to_str()
            .filter(|s| {
                !s.is_empty()
                    && !s.contains(['\n', '\r', '\0', '"', ','])
                    && path.extension().is_some()
            })
            .ok_or_else(|| {
                Error::Invalid(
                    "use a UTF-8 file name with an extension and no quotes or commas".into(),
                )
            })?;
        let exe = std::env::var_os("OCI_LIB_DIR")
            .map(PathBuf::from)
            .map(|dir| dir.join(name))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from(name));
        let mut cmd = Command::new(exe);
        cmd.arg(format!(
            "{owner}@{host}:{}/{}",
            self.port, self.service_name
        ))
        .arg(format!(r#"FILE="{file}""#))
        .env_remove("DB_PASSWORD")
        .env_remove("ORACLE_PASSWORD")
        .env("NLS_LANG", "AMERICAN_AMERICA.AL32UTF8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        Ok(cmd)
    }

    fn run_utility(&self, name: &str, mut cmd: Command) -> Result<()> {
        let io_error = |e| Error::Utility(format!("{name}: {e}"));
        let mut child = cmd.spawn().map_err(io_error)?;
        // Password prompts read from stdin. Keep passwords out of process arguments and logs.
        let sent = writeln!(
            child.stdin.take().expect("piped stdin"),
            "{}",
            self.password
        );
        let output = child.wait_with_output().map_err(io_error)?;
        let mut messages = Vec::new();
        for bytes in [&output.stdout, &output.stderr] {
            for line in String::from_utf8_lossy(bytes).lines() {
                if ["ORA-", "EXP-", "IMP-"]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
                {
                    messages.push(line.replace(&self.password, "[redacted]"));
                }
            }
        }
        // Some releases report missing tables as EXP-00011 while exiting successfully.
        if !messages.is_empty() {
            return Err(Error::Utility(messages.join("\n")));
        }
        if !output.status.success() {
            return Err(Error::Utility(format!(
                "{name} exited with {}",
                output.status
            )));
        }
        sent.map_err(io_error)
    }
}
