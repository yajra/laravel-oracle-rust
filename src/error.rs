use std::fmt;

/// An invalid query or configuration is rejected before reaching Oracle.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Config(String),
    Invalid(String),
    Unsupported(&'static str),
    Decode(String),
    Utility(String),
    Database { code: i32, message: String },
}

impl Error {
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Database { code, .. } => Some(*code),
            _ => None,
        }
    }

    pub fn is_unique_constraint(&self) -> bool {
        self.code() == Some(1)
    }

    pub fn is_lost_connection(&self) -> bool {
        matches!(
            self.code(),
            Some(3113 | 3114 | 3135 | 12170 | 12537 | 27146 | 25408 | 56600)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "Oracle configuration error: {msg}"),
            Self::Invalid(msg) => write!(f, "Invalid Oracle query: {msg}"),
            Self::Unsupported(msg) => f.write_str(msg),
            Self::Decode(msg) => write!(f, "Oracle row conversion failed: {msg}"),
            Self::Utility(msg) => write!(f, "Oracle utility failed: {msg}"),
            Self::Database { message, .. } => f.write_str(message),
        }
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
